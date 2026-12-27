//! Operation dispatch from the JSON envelope to `nodestone-core`.

use serde_json::{json, Value};

use nodestone_core::{
    CancelHandle, Client, Error, ErrorCode, ErrorPhase, FileRequest, Progress, ProgressScope,
    SeedVersionOptions, UploadLimits, UploadPolicy,
};

use crate::wire::{self, ProgressEmitter};

pub(crate) fn progress_scope_for_op(op: &str) -> Option<ProgressScope> {
    match op {
        "download_files" | "fetch_files" => Some(ProgressScope::Batch),
        "service_seed" => Some(ProgressScope::Seed),
        _ => None,
    }
}

pub(crate) fn item_nsfids_for_op(op: &str, args: &Value) -> Vec<String> {
    let entries = match op {
        "download_files" => args.get("requests").and_then(Value::as_array),
        "fetch_files" => args.get("urls").and_then(Value::as_array),
        _ => None,
    };
    let Some(entries) = entries else {
        return Vec::new();
    };
    entries
        .iter()
        .map(|entry| {
            if let Some(input) = entry.as_str() {
                input.to_owned()
            } else {
                entry
                    .get("nsfid_or_url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            }
        })
        .collect()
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
            let torrents = client.list_torrents_with_cancel(cancel)?;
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
            let outcome = client.download_files_with_ids(
                &requests,
                Some(&mut callback),
                Some(cancel.clone()),
                &parsed.version_metadata_ids,
            )?;
            wire::batch_outcome_json(outcome)
        }
        "fetch_files" => {
            let parsed: wire::FetchFilesArgs = wire::parse_args(op, args)?;
            let mut callback = |progress: Progress| emitter.emit(progress);
            let outcome = client.fetch_files_with_ids(
                &parsed.urls,
                Some(&mut callback),
                Some(cancel.clone()),
                &parsed.version_metadata_ids,
            )?;
            wire::batch_outcome_json(outcome)
        }
        "get_file" => {
            let parsed: wire::GetFileArgs = wire::parse_args(op, args)?;
            let local_path = match parsed.target_path.as_deref() {
                Some(target) => {
                    client.get_file_with_target_and_cancel(&parsed.nsfid_or_url, target, cancel)?
                }
                None => client.get_file_with_cancel(&parsed.nsfid_or_url, cancel)?,
            };
            Ok(json!({ "local_path": local_path }))
        }
        "get_files" => {
            let parsed: wire::GetFilesArgs = wire::parse_args(op, args)?;
            let outcome = client.get_files_with_cancel(&parsed.inputs, cancel)?;
            wire::batch_outcome_json(outcome)
        }
        "get_torrent" => {
            let parsed: wire::GetTorrentArgs = wire::parse_args(op, args)?;
            let delivery = match parsed.target_path.as_deref() {
                Some(target) => client.get_torrent_with_target_and_cancel(
                    &parsed.torrenthash,
                    target,
                    cancel,
                )?,
                None => client.get_torrent_with_cancel(&parsed.torrenthash, cancel)?,
            };
            Ok(json!({ "delivery": wire::delivery_json(&delivery) }))
        }
        "get_torrent_for_url" => {
            let parsed: wire::GetTorrentForUrlArgs = wire::parse_args(op, args)?;
            let delivery = client.get_torrent_for_url_with_cancel(&parsed.orig_url, cancel)?;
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
            let hash = client.seed_torrent_with_save_path(
                &parsed.path,
                parsed.save_path.as_deref(),
                parsed.content_path.as_deref(),
            )?;
            Ok(json!({ "torrenthash": hash }))
        }
        "plan_seed" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            let plan = client.plan_seed(&parsed.torrenthash)?;
            let plan = serde_json::to_value(&plan).map_err(wire::internal_serialize)?;
            Ok(json!({ "plan": plan }))
        }
        "seed_downloaded" => {
            let parsed: wire::TorrentHashArgs = wire::parse_args(op, args)?;
            let hash = client.seed_downloaded(&parsed.torrenthash)?;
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
            let parsed: wire::ServiceSeedArgs = wire::parse_args(op, args)?;
            let run_for_ms = parsed.run_for_ms.unwrap_or(1000);
            let mut callback = |progress: Progress| emitter.emit(progress);
            let status = client.service_seed_for(
                &parsed.torrenthash,
                run_for_ms,
                Some(&mut callback),
                Some(cancel.clone()),
            )?;
            let status = serde_json::to_value(&status).map_err(wire::internal_serialize)?;
            Ok(json!({ "status": status }))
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
        "set_download_rate_limit" => {
            let parsed: wire::DownloadRateLimitArgs = wire::parse_args(op, args)?;
            client.set_download_rate_limit(parsed.rate_limit)?;
            Ok(json!({}))
        }
        "set_download_threads" => {
            let parsed: wire::DownloadThreadsArgs = wire::parse_args(op, args)?;
            client.set_download_threads(parsed.threads)?;
            Ok(json!({}))
        }
        "set_peers_enabled" => {
            let parsed: wire::SwitchArgs = wire::parse_args(op, args)?;
            client.set_peers_enabled(parsed.enabled)?;
            Ok(json!({}))
        }
        "set_web_seeds_enabled" => {
            let parsed: wire::SwitchArgs = wire::parse_args(op, args)?;
            client.set_web_seeds_enabled(parsed.enabled)?;
            Ok(json!({}))
        }
        "set_trackers_enabled" => {
            let parsed: wire::SwitchArgs = wire::parse_args(op, args)?;
            client.set_trackers_enabled(parsed.enabled)?;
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
        "providers" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            let count = client.provider_count();
            let mut providers = Vec::with_capacity(count);
            for index in 0..count {
                providers.push(wire::provider_json(&client.provider_at(index)?)?);
            }
            Ok(json!({ "providers": providers }))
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
        "remaining_daily_upload" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "bytes": client.remaining_daily_upload() }))
        }
        "upload_limits" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            let limits = client.upload_limits()?;
            Ok(json!({
                "upload_limits": {
                    "rate_limit": limits.rate_limit,
                    "daily_limit": limits.daily_limit,
                }
            }))
        }
        "cache_size" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "bytes": client.cache_size()? }))
        }
        "prune" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            client.prune()?;
            Ok(json!({}))
        }
        "diagnostics" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "diagnostics": client.diagnostics_snapshot() }))
        }
        "shutdown" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            client.shutdown();
            Ok(json!({}))
        }
        "options_json" => {
            let _: wire::EmptyArgs = wire::parse_args(op, args)?;
            Ok(json!({ "options": wire::options_to_json(&client.options()) }))
        }
        "set_options" => {
            let options = wire::apply_options_patch(args, client.options())?;
            client.set_options(options)?;
            Ok(json!({}))
        }
        other => {
            let label: String = other.chars().take(64).collect();
            Err(wire::parse_err(format!("unknown operation '{label}'")))
        }
    }
}
