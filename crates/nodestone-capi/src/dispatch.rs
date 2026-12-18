//! Operation dispatch from the JSON envelope to `nodestone-core`.

use serde_json::{json, Value};

use nodestone_core::{
    BatchItem, CancelHandle, Client, Error, ErrorCode, ErrorPhase, FileFailure, FileRequest,
    Progress, ProgressScope, SeedVersionOptions, UploadLimits, UploadPolicy,
};

use crate::wire::{self, ProgressEmitter};

pub(crate) fn progress_scope_for_op(op: &str) -> Option<ProgressScope> {
    match op {
        "download_files" | "fetch_files" | "get_files" => Some(ProgressScope::Batch),
        "service_seed" => Some(ProgressScope::Seed),
        _ => None,
    }
}

fn error_from_failure(failure: FileFailure) -> Error {
    let code = ErrorCode::from_i32(failure.code).unwrap_or(ErrorCode::InternalError);
    let mut error =
        Error::new(code, failure.message).with_phase(wire::phase_from_name(&failure.phase));
    if !failure.nsfid_or_url.is_empty() {
        error = error.with_nsfid(failure.nsfid_or_url);
    }
    error
}

pub(crate) fn dispatch(
    client: &Client,
    op: &str,
    args: Value,
    emitter: &mut ProgressEmitter,
    cancel: &CancelHandle,
) -> Result<Value, Error> {
    if cancel.is_cancelled() {
        return Err(
            Error::new(ErrorCode::Cancelled, "operation cancelled").with_phase(ErrorPhase::Unknown)
        );
    }

    match op {
        "refresh_manifest" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            let revision = client.refresh_manifest_with_cancel(cancel)?;
            Ok(json!({ "revision": revision }))
        }
        "list_torrents" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            let torrents = client.list_torrents()?;
            let torrents = serde_json::to_value(&torrents).map_err(wire::internal_serialize)?;
            Ok(json!({ "torrents": torrents }))
        }
        "download_files" => {
            let parsed: wire::DownloadFilesArgs = wire::parse_args(op, args)?;
            let requests: Vec<FileRequest> = parsed
                .requests
                .into_iter()
                .map(|request| FileRequest {
                    nsfid_or_url: request.nsfid_or_url,
                    target_path: request.target_path,
                })
                .collect();
            let mut callback = |progress: Progress| emitter.emit(progress);
            let outcome =
                client.download_files(&requests, Some(&mut callback), Some(cancel.clone()))?;
            wire::batch_outcome_json(outcome)
        }
        "fetch_files" => {
            let parsed: wire::FetchFilesArgs = wire::parse_args(op, args)?;
            let mut callback = |progress: Progress| emitter.emit(progress);
            let outcome =
                client.fetch_files(&parsed.urls, Some(&mut callback), Some(cancel.clone()))?;
            wire::batch_outcome_json(outcome)
        }
        "get_file" => {
            let parsed: wire::GetFileArgs = wire::parse_args(op, args)?;
            let request = FileRequest {
                nsfid_or_url: parsed.nsfid_or_url,
                target_path: None,
            };
            let outcome = client.download_files(&[request], None, Some(cancel.clone()))?;
            match outcome.results.into_iter().next() {
                Some(BatchItem::File(file)) => Ok(json!({ "local_path": file.local_path })),
                Some(BatchItem::Failure(failure)) => Err(error_from_failure(failure)),
                None => Err(
                    Error::new(ErrorCode::InternalError, "download returned no result")
                        .with_phase(ErrorPhase::Unknown),
                ),
            }
        }
        "get_files" => {
            let parsed: wire::GetFilesArgs = wire::parse_args(op, args)?;
            let mut callback = |progress: Progress| emitter.emit(progress);
            let outcome =
                client.fetch_files(&parsed.inputs, Some(&mut callback), Some(cancel.clone()))?;
            wire::batch_outcome_json(outcome)
        }
        "get_torrent" => {
            let parsed: wire::GetTorrentArgs = wire::parse_args(op, args)?;
            let delivery = match parsed
                .target_path
                .as_deref()
                .filter(|target| !target.trim().is_empty())
            {
                Some(target) => client.get_torrent_with_target(&parsed.torrenthash, target)?,
                None => client.get_torrent(&parsed.torrenthash)?,
            };
            Ok(json!({ "delivery": wire::delivery_json(&delivery) }))
        }
        "get_torrent_for_url" => {
            let parsed: wire::GetTorrentForUrlArgs = wire::parse_args(op, args)?;
            let delivery = client.get_torrent_for_url(&parsed.orig_url)?;
            Ok(json!({ "delivery": wire::delivery_json(&delivery) }))
        }
        "seed_status" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            let statuses = client.seed_status()?;
            let statuses = serde_json::to_value(&statuses).map_err(wire::internal_serialize)?;
            Ok(json!({ "seeds": statuses }))
        }
        "seed_torrent" => {
            let parsed: wire::SeedTorrentArgs = wire::parse_args(op, args)?;
            let hash = client.seed_torrent(&parsed.path, parsed.content_path.as_deref())?;
            Ok(json!({ "torrenthash": hash }))
        }
        "seed_version" => {
            let parsed: wire::SeedVersionArgs = wire::parse_args(op, args)?;
            let options = SeedVersionOptions {
                version_json: parsed.version_json,
                seed_dir: parsed.seed_dir.unwrap_or_default(),
                assets_dir: parsed.assets_dir.unwrap_or_default(),
                libraries_dir: parsed.libraries_dir.unwrap_or_default(),
                fetch_missing_metadata: parsed.fetch_missing_metadata.unwrap_or(true),
            };
            let result = client.seed_version(&options, Some(cancel.clone()))?;
            Ok(json!({
                "version_id": result.version_id,
                "torrents_added": result.torrents_added,
                "files_seeded": result.files_seeded,
                "files_missing": result.files_missing,
                "files_unknown": result.files_unknown,
                "torrent_hashes": result.torrent_hashes,
                "missing": result.missing,
                "unknown": result.unknown,
            }))
        }
        "service_seed" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            let mut callback = |progress: Progress| emitter.emit(progress);
            client.service_seed(
                &parsed.torrenthash,
                Some(&mut callback),
                Some(cancel.clone()),
            )?;
            Ok(json!({}))
        }
        "seed_state" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            let state = client.seed_state(&parsed.torrenthash)?;
            Ok(json!({ "state": state.as_str() }))
        }
        "pause_seed" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            client.pause_seed(&parsed.torrenthash)?;
            Ok(json!({}))
        }
        "resume_seed" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            client.resume_seed(&parsed.torrenthash)?;
            Ok(json!({}))
        }
        "stop_seed" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            client.stop_seed(&parsed.torrenthash)?;
            Ok(json!({}))
        }
        "set_upload_limits" => {
            let parsed: wire::SetUploadLimitsArgs = wire::parse_args(op, args)?;
            client.set_upload_limits(UploadLimits {
                rate_limit: parsed.rate_limit,
                daily_limit: parsed.daily_limit,
            })?;
            Ok(json!({}))
        }
        "upload_policy" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            let policy: UploadPolicy = client.upload_policy();
            let policy = serde_json::to_value(policy).map_err(wire::internal_serialize)?;
            Ok(json!({ "upload_policy": policy }))
        }
        "set_upload_policy" => {
            let policy: UploadPolicy = wire::parse_args(op, args)?;
            client.set_upload_policy(policy)?;
            Ok(json!({}))
        }
        "network_cost" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "network_cost": client.network_cost() }))
        }
        "set_network_cost" => {
            let parsed: wire::NetworkCostArgs = wire::parse_args(op, args)?;
            client.set_network_cost(parsed.network_cost)?;
            Ok(json!({}))
        }
        "add_provider" => {
            let parsed: wire::ProviderWire = wire::parse_args(op, args)?;
            client.add_provider(&parsed.into_provider())?;
            Ok(json!({}))
        }
        "provider_count" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "count": client.provider_count() }))
        }
        "provider_at" => {
            let parsed: wire::ProviderAtArgs = wire::parse_args(op, args)?;
            let provider = client.provider_at(parsed.index)?;
            Ok(json!({ "provider": wire::provider_json(&provider)? }))
        }
        "provider_revision" => {
            let parsed: wire::ProviderRevisionArgs = wire::parse_args(op, args)?;
            let revision = client.provider_revision(&parsed.namespace)?;
            Ok(json!({ "revision": revision }))
        }
        "local_revision" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "revision": client.local_revision() }))
        }
        "uploaded_today" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "bytes": client.uploaded_today() }))
        }
        "cache_size" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "bytes": client.cache_size()? }))
        }
        "set_options" => Err(wire::unsupported(
            "operation 'set_options' is not supported by nodestone-core 0.5.0-pre.1",
        )),
        other => {
            let label: String = other.chars().take(64).collect();
            Err(wire::parse_err(format!("unknown operation '{label}'")))
        }
    }
}
