//! Signed manifest retrieval, verification and cache restoration.
//!
//! A provider is accepted only after its detached minisign signature verifies
//! with a configured key and a document with the expected namespace and
//! revision floor. Parsing happens strictly after verification.

use sha2::{Digest, Sha256};

use crate::cancel::CancelHandle;
use crate::config::Provider;
use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::http::HttpClient;
use crate::protocol::manifest::{
    parse_manifest, parse_nsci_document, signature_url, unverified_revision, DeliveryKind,
    DirectFileEntry, Manifest,
};
use crate::protocol::nsci::{digest_from_reference, parse_verified_nsci};
use crate::protocol::sign::{
    decode_minisign_public_key, parse_minisign_signature, verify_minisign_v012,
};
use crate::store::Store;
use crate::util::to_hex;

const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;
const MAX_URLS: usize = 4;

/// Mutable state for one configured provider.
#[derive(Debug, Clone)]
pub struct ProviderState {
    pub provider: Provider,
    pub manifest: Option<Manifest>,
    pub revision: i64,
    pub fetched_at: i64,
    pub last_error: Option<String>,
}

impl ProviderState {
    pub fn new(provider: Provider) -> Self {
        ProviderState {
            provider,
            manifest: None,
            revision: -1,
            fetched_at: 0,
            last_error: None,
        }
    }

    pub fn has_manifest(&self) -> bool {
        self.manifest.is_some()
    }
}

fn meta_key(namespace: &str, suffix: &str) -> String {
    format!("manifest.{namespace}.{suffix}")
}

/// The manifest endpoint below a provider base URL.
pub fn manifest_url(base: &str, namespace: &str) -> String {
    format!(
        "{}/v012/{}/latest.json",
        base.trim_end_matches('/'),
        namespace
    )
}

fn source_error(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::SourceUnreachable, message).with_phase(ErrorPhase::Http)
}

fn verify_manifest(
    body: &[u8],
    signature_text: &str,
    provider: &Provider,
) -> std::result::Result<(), (ErrorCode, String)> {
    let signature = parse_minisign_signature(signature_text).map_err(|error| {
        (
            ErrorCode::SignatureFailure,
            format!("malformed signature: {}", error.message),
        )
    })?;

    let mut key_matched = false;
    let mut detail = String::new();
    for key_text in &provider.keys {
        let Some((key_id, public_key)) = decode_minisign_public_key(key_text) else {
            continue;
        };
        if key_id != signature.key_id {
            continue;
        }
        key_matched = true;
        if verify_minisign_v012(
            body,
            &signature,
            &public_key,
            provider.allow_legacy_signatures,
            &provider.namespace,
        )
        .is_ok()
        {
            return Ok(());
        }
        if let Err(reason) = verify_minisign_v012(
            body,
            &signature,
            &public_key,
            provider.allow_legacy_signatures,
            &provider.namespace,
        ) {
            if detail.is_empty() {
                detail = reason;
            }
        }
    }

    if !key_matched {
        return Err((
            ErrorCode::SignatureFailure,
            "no configured public key matches the signature keynum".to_string(),
        ));
    }
    if !signature.trusted_comment.is_empty()
        && !signature.trusted_comment.contains(&provider.namespace)
    {
        return Err((
            ErrorCode::ManifestRejected,
            format!(
                "trusted comment does not mention namespace '{}'",
                provider.namespace
            ),
        ));
    }
    Err((
        ErrorCode::SignatureFailure,
        if detail.is_empty() {
            "manifest signature did not verify".to_string()
        } else {
            format!("manifest signature did not verify: {detail}")
        },
    ))
}

/// Resolves an entry-index document into `manifest.raw_kv`.
pub fn install_nsci(
    http: &HttpClient,
    store: &Store,
    manifest: &mut Manifest,
    max_manifest_bytes: u64,
    allow_network: bool,
    cancel: &CancelHandle,
) -> Result<()> {
    if !manifest.v012 {
        return Ok(());
    }
    let digest = digest_from_reference(&manifest.nsci)?.to_string();
    let Some(entry) = manifest.direct_files.get(&digest) else {
        return Err(Error::new(
            ErrorCode::ManifestRejected,
            format!("the manifest's entry index {digest} is not published in assets.direct_file"),
        )
        .with_nsfid(manifest.source_url.clone()));
    };

    let mut verified: Option<Vec<u8>> = None;
    if let Some(cached) = store.nsci_document(&digest)? {
        if to_hex(&Sha256::digest(&cached)) == digest {
            verified = Some(cached);
        }
    }

    if verified.is_none() {
        verified = match entry.delivery.kind {
            DeliveryKind::Integrated => Some(entry.delivery.payload.clone()),
            DeliveryKind::Url => {
                if !allow_network {
                    return Err(source_error(format!(
                        "entry index {digest} is not cached and network access is disabled"
                    )));
                }
                let mut got = None;
                let mut last = String::new();
                let mut last_error = None;
                for url in entry.delivery.urls.iter().take(MAX_URLS) {
                    match http.get(url, max_manifest_bytes, cancel) {
                        Ok(bytes) => {
                            got = Some(bytes);
                            break;
                        }
                        Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                        Err(error) => {
                            last = error.message.clone();
                            last_error = Some(error);
                        }
                    }
                }
                match got {
                    Some(bytes) => Some(bytes),
                    None => {
                        // Preserve the final HTTP error so a 404/410 entry
                        // index can be retried after refreshing the manifest.
                        if let Some(error) = last_error {
                            return Err(error);
                        }
                        return Err(source_error(format!(
                            "no entry-index source delivered {digest}: {last}"
                        )));
                    }
                }
            }
            DeliveryKind::Magnetic => {
                return Err(Error::new(
                    ErrorCode::ManifestRejected,
                    "the entry index must not be delivered by magnet",
                )
                .with_url(manifest.source_url.clone()));
            }
        };
    }

    let bytes = verified.expect("resolved entry-index bytes");
    let actual = to_hex(&Sha256::digest(&bytes));
    if actual != digest {
        return Err(Error::new(
            ErrorCode::IntegrityFailure,
            format!("entry index hashes to {actual}, but the manifest published {digest}"),
        )
        .with_phase(ErrorPhase::Verify)
        .with_url(manifest.source_url.clone()));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        Error::new(
            ErrorCode::ManifestRejected,
            "the entry-index document is not valid UTF-8",
        )
        .with_phase(ErrorPhase::Parse)
    })?;
    // Parse once without digest, then bind the verified digest through the
    // shared helper. Parsing twice would also be valid; this keeps one path.
    let document = parse_nsci_document(text)?;
    let bound = parse_verified_nsci(&bytes, &digest)?;
    debug_assert_eq!(document.raw_kv, bound.raw_kv);
    store.cache_nsci_document(&digest, &bytes)?;
    manifest.raw_kv = bound.raw_kv;
    Ok(())
}

/// Best-effort cached manifest restore for one provider.
pub fn load_cached(store: &Store, http: &HttpClient, state: &mut ProviderState) {
    let namespace = &state.provider.namespace;
    match store
        .get_meta(&meta_key(namespace, "revision"))
        .ok()
        .flatten()
    {
        Some(value) => state.revision = value.parse::<i64>().unwrap_or(-1),
        None => {
            // Older stores kept only the revision and namespace under global
            // keys. Carrying the floor over prevents a downgrade after an
            // upgrade even when the cached body is gone.
            if let Ok(Some(legacy)) = store.get_meta("namespace") {
                if legacy == *namespace {
                    state.revision = store.get_revision().unwrap_or(-1);
                }
            }
        }
    }
    state.fetched_at = store
        .get_meta(&meta_key(namespace, "fetched_at"))
        .ok()
        .flatten()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let Some(text) = store.get_meta(&meta_key(namespace, "json")).ok().flatten() else {
        return;
    };
    if text.trim().is_empty() {
        return;
    }
    let mut manifest = match parse_manifest(&text) {
        Ok(manifest) => manifest,
        Err(error) => {
            state.last_error = Some(error.message);
            let _ = store.set_meta(&meta_key(namespace, "json"), "");
            return;
        }
    };
    if manifest.namespace_id != state.provider.namespace {
        let _ = store.set_meta(&meta_key(namespace, "json"), "");
        return;
    }
    if let Some(source) = store
        .get_meta(&meta_key(namespace, "source_url"))
        .ok()
        .flatten()
    {
        manifest.source_url = source;
    }
    if manifest.v012 {
        let suffix = format!("/v012/{namespace}/latest.json");
        let provider_root = manifest
            .source_url
            .strip_suffix(&suffix)
            .map(str::to_string)
            .or_else(|| state.provider.urls.first().cloned())
            .unwrap_or_default();
        manifest.expand_delivery_urls(&provider_root);
        let cancel = CancelHandle::new();
        match install_nsci(http, store, &mut manifest, MANIFEST_LIMIT, false, &cancel) {
            Ok(()) => {}
            Err(error) if error.code == ErrorCode::SourceUnreachable => {}
            Err(error) => {
                state.last_error = Some(error.message);
            }
        }
    }
    state.revision = state.revision.max(manifest.revision);
    state.manifest = Some(manifest);
}

/// Persists a verified manifest and its provenance. Failures are returned for
/// logging; they do not invalidate the in-memory manifest.
pub fn persist(store: &Store, state: &ProviderState, body: &str) -> Result<()> {
    let namespace = &state.provider.namespace;
    store.set_meta(&meta_key(namespace, "json"), body)?;
    if let Some(manifest) = &state.manifest {
        store.set_meta(&meta_key(namespace, "source_url"), &manifest.source_url)?;
        store.set_meta(
            &meta_key(namespace, "revision"),
            &state.revision.to_string(),
        )?;
        store.set_meta(
            &meta_key(namespace, "fetched_at"),
            &state.fetched_at.to_string(),
        )?;
    }
    Ok(())
}

/// Fetches and verifies one provider. Returns the verified document and raw
/// bytes; the caller applies cache and state updates only after success.
pub fn fetch_provider(
    http: &HttpClient,
    store: &Store,
    provider: &Provider,
    local_revision: i64,
    max_manifest_bytes: u64,
    max_sources_to_try: usize,
    cancel: &CancelHandle,
) -> Result<(Manifest, Vec<u8>)> {
    let mut retried_entry_index = false;
    loop {
        match fetch_provider_once(
            http,
            store,
            provider,
            local_revision,
            max_manifest_bytes,
            max_sources_to_try,
            cancel,
        ) {
            Err(error)
                if !retried_entry_index
                    && error.code == ErrorCode::SourceUnreachable
                    && (error.message.starts_with("HTTP 404 ")
                        || error.message.starts_with("HTTP 410 ")) =>
            {
                // An entry-index object can lag the manifest that names it.
                // Retry the whole provider fetch once; refresh_manifest holds
                // the refresh gate, so concurrent readers share this attempt.
                retried_entry_index = true;
                continue;
            }
            result => return result,
        }
    }
}

fn fetch_provider_once(
    http: &HttpClient,
    store: &Store,
    provider: &Provider,
    local_revision: i64,
    max_manifest_bytes: u64,
    max_sources_to_try: usize,
    cancel: &CancelHandle,
) -> Result<(Manifest, Vec<u8>)> {
    let mut last_code = ErrorCode::NoUsableSource;
    let mut last_message = String::from("no manifest source is configured");
    let mut saw_rollback = false;

    for base in provider.urls.iter().take(max_sources_to_try) {
        if cancel.is_cancelled() {
            return Err(Error::new(ErrorCode::Cancelled, "download cancelled"));
        }
        let url = manifest_url(base, &provider.namespace);
        let body = match http.get(&url, max_manifest_bytes, cancel) {
            Ok(body) => body,
            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
            Err(error) => {
                last_code = ErrorCode::SourceUnreachable;
                last_message = format!("manifest source unreachable: {} ({})", url, error.message);
                continue;
            }
        };
        let text = match std::str::from_utf8(&body) {
            Ok(text) => text,
            Err(_) => {
                last_code = ErrorCode::ManifestRejected;
                last_message = "manifest is not UTF-8".to_string();
                continue;
            }
        };
        let revision = match unverified_revision(text) {
            Ok(revision) => revision,
            Err(error) => {
                last_code = error.code;
                last_message = error.message;
                continue;
            }
        };
        let signature_endpoint = signature_url(&url, revision);
        let signature_text = match http.get(&signature_endpoint, max_manifest_bytes, cancel) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(_) => {
                    last_code = ErrorCode::SignatureFailure;
                    last_message = format!("manifest signature is not UTF-8: {signature_endpoint}");
                    continue;
                }
            },
            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
            Err(error) => {
                last_code = ErrorCode::SignatureFailure;
                last_message = format!(
                    "manifest signature unavailable at {signature_endpoint}: {}",
                    error.message
                );
                continue;
            }
        };

        if let Err((code, message)) = verify_manifest(&body, &signature_text, provider) {
            last_code = code;
            last_message = message;
            continue;
        }
        let mut manifest = match parse_manifest(text) {
            Ok(manifest) => manifest,
            Err(error) => {
                last_code = ErrorCode::ManifestRejected;
                last_message = error.message;
                continue;
            }
        };
        if manifest.revision != revision {
            last_code = ErrorCode::ManifestRejected;
            last_message =
                "revision changed between signature lookup and manifest parsing".to_string();
            continue;
        }
        if manifest.namespace_id != provider.namespace {
            last_code = ErrorCode::ManifestRejected;
            last_message = format!(
                "namespace is '{}', expected '{}'",
                manifest.namespace_id, provider.namespace
            );
            continue;
        }
        if local_revision >= 0 && manifest.revision < local_revision {
            last_code = ErrorCode::RevisionRollback;
            last_message = format!(
                "revision rollback refused: source revision {} is older than cached revision {}",
                manifest.revision, local_revision
            );
            saw_rollback = true;
            continue;
        }
        if manifest.v012 {
            manifest.expand_delivery_urls(base);
        }
        match install_nsci(http, store, &mut manifest, max_manifest_bytes, true, cancel) {
            Ok(()) => {}
            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
            Err(error) => {
                last_code = error.code;
                last_message = error.message;
                continue;
            }
        }
        manifest.source_url = url;
        return Ok((manifest, body));
    }

    if saw_rollback {
        return Err(
            Error::new(ErrorCode::RevisionRollback, last_message).with_phase(ErrorPhase::Verify)
        );
    }
    Err(Error::new(last_code, last_message).with_phase(ErrorPhase::Http))
}

/// Union of all currently loaded manifests in provider order. Duplicate
/// targets keep the first provider's entry.
pub fn union_manifest(states: &[ProviderState]) -> Option<Manifest> {
    let mut merged = Manifest::default();
    let mut have_identity = false;
    for state in states {
        let Some(manifest) = &state.manifest else {
            continue;
        };
        if !have_identity {
            merged.filetype = manifest.filetype.clone();
            merged.namespace_id = manifest.namespace_id.clone();
            merged.generated_by = manifest.generated_by.clone();
            merged.generate_date = manifest.generate_date.clone();
            merged.source_url = manifest.source_url.clone();
            merged.v012 = manifest.v012;
            have_identity = true;
        }
        merged
            .web_seed_mirrors
            .merge_first_wins(&manifest.web_seed_mirrors);
        merged.revision = merged.revision.max(manifest.revision);
        for (key, value) in &manifest.raw_kv {
            merged
                .raw_kv
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        for (key, value) in &manifest.torrents {
            merged
                .torrents
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        for (key, value) in &manifest.direct_files {
            merged
                .direct_files
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
    have_identity.then_some(merged)
}

/// Returns a direct-file delivery from the first provider publishing `hash`.
pub fn direct_delivery<'a>(states: &'a [ProviderState], hash: &str) -> Option<&'a DirectFileEntry> {
    states
        .iter()
        .filter_map(|state| state.manifest.as_ref())
        .find_map(|manifest| manifest.direct_files.get(hash))
}
