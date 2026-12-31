//! High-level client facade.
//!
//! Blocking calls perform one operation and invoke progress on the caller's
//! thread. The first vertical slice implements manifest refresh, direct-file
//! download and torrent listing; torrent engine operations are added in later
//! slices without changing the callback contract.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nodestone_engine::{
    AddTorrentOptions, EngineError, MagnetOptions, RuntimeSettings, Session, SessionConfig,
    TorrentId, TorrentState, TorrentStatus, WebSeedMirrorHost, WebSeedMirrorMount,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cancel::CancelHandle;
use crate::config::{Config, NetworkCost, Options, Provider, UploadLimits, UploadPolicy};
use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::http::{check_free_space, DownloadSpec, HttpClient, HttpSettings};
use crate::metadata::{MetadataState, VerifyVerdict};
use crate::protocol::manifest::{
    Delivery as ManifestDelivery, DeliveryKind as ManifestDeliveryKind, Manifest,
};
use crate::protocol::mirrors::{
    expand_url_template, valid_mirror_base, UrlVars, WebSeedMirrorSource,
};
use crate::protocol::sign::decode_minisign_public_key;
use crate::protocol::torrent::parse_torrent as parse_torrent_v2;
use crate::protocol::torrent::ParsedTorrent;
use crate::protocol::url::{make_portable_segment, nsfid_from_url};
use crate::protocol::version::{
    apply_asset_index, parse_version_document, url_relative_path, MetadataFile, MetadataKind,
    VersionMetadata,
};
use crate::registry::{
    direct_delivery, fetch_provider, load_cached, persist, union_manifest, ProviderState,
};
use crate::store::{DirectFileState, NsciRow, Store};
use crate::types::{
    BatchItem, BatchOutcome, Delivery as PublicDelivery, DeliveryKind as PublicDeliveryKind,
    DiagnosticEvent, Diagnostics, FileFailure, FileOutcome, FileRequest, LogEvent, Progress,
    ProgressScope, SeedFilePlan, SeedPlan, SeedState, SeedStatus, SeedVersionOptions,
    SeedVersionResult, TorrentFile, TorrentListing, TorrentMeta,
};
use crate::util::{base64_decode, base64_encode, to_hex};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

type LogSink = Arc<dyn Fn(LogEvent) + Send + Sync>;
/// Callback for structured SDK diagnostic events.
pub type DiagnosticSink = Arc<dyn Fn(DiagnosticEvent) + Send + Sync>;
type ProviderFetchResult = Result<(Manifest, Vec<u8>)>;
type AppliedStoreState = (Option<Manifest>, Vec<(u8, String)>);

/// Re-applies the union of the loaded provider manifests to the durable cache:
/// unreferenced torrents and rows are swept, the published NSFID mapping
/// replaces the cached one once it is known, and stale direct-file
/// bookkeeping is dropped. An empty union is never applied.
fn apply_store_state(store: &Store, providers: &[ProviderState]) -> Result<AppliedStoreState> {
    let Some(manifest) = union_manifest(providers) else {
        return Ok((None, Vec::new()));
    };
    let mut logs = Vec::new();
    let dropped = store.apply_manifest(&manifest)?;
    for hash in dropped {
        let path = store.torrent_path(&hash);
        if !path.exists() {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            logs.push((0, format!("removed stale torrent {hash}")));
        }
    }
    let mapping_known = providers
        .iter()
        .filter_map(|state| state.manifest.as_ref())
        .any(|manifest| !manifest.raw_kv.is_empty());
    if mapping_known {
        store.replace_nsci(&manifest.raw_kv)?;
    } else {
        logs.push((
            1,
            "no published NSFID mapping is available yet; keeping the cached one".to_string(),
        ));
    }
    let mut keep = HashSet::new();
    for state in providers {
        let Some(manifest) = &state.manifest else {
            continue;
        };
        keep.extend(manifest.direct_files.keys().cloned());
        for (hash, entry) in &manifest.torrents {
            if entry.delivery.kind == ManifestDeliveryKind::Integrated
                && entry.delivery.integrated_type == "raw_file"
            {
                keep.insert(hash.clone());
            }
        }
    }
    let dropped_direct = store.prune_direct_files(&keep)?;
    if !dropped_direct.is_empty() {
        logs.push((
            0,
            format!(
                "dropped bookkeeping for {} unpublished direct file(s)",
                dropped_direct.len()
            ),
        ));
    }
    Ok((Some(manifest), logs))
}

/// Builds the engine-facing mirror table from verified provider manifests.
///
/// Hosts are visited in provider order and the first provider naming a host
/// wins, including a present-but-invalid list (which becomes an entry with no
/// mounts so the host stops using the legacy fallback). Each mount's `to`
/// templates are expanded with the vars of the provider that owns the host;
/// unknown variables and invalid bases drop only that base, and duplicate
/// expanded bases are removed while keeping order.
fn build_web_seed_mirror_hosts(sources: &[WebSeedMirrorSource]) -> Vec<WebSeedMirrorHost> {
    let mut hosts = Vec::new();
    let mut seen_hosts: HashSet<&str> = HashSet::new();
    for source in sources {
        for (host, mounts) in source.mirrors.host_entries() {
            if !seen_hosts.insert(host) {
                continue;
            }
            let mounts = mounts
                .map(|mounts| {
                    mounts
                        .iter()
                        .map(|mount| {
                            let mut to: Vec<String> = Vec::new();
                            for template in &mount.to {
                                let Some(base) = expand_url_template(template, &source.vars) else {
                                    continue;
                                };
                                if !valid_mirror_base(&base)
                                    || to.iter().any(|existing| existing == &base)
                                {
                                    continue;
                                }
                                to.push(base);
                            }
                            WebSeedMirrorMount {
                                from: mount.from.clone(),
                                to,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            hosts.push(WebSeedMirrorHost {
                host: host.to_string(),
                mounts,
            });
        }
    }
    hosts
}

#[cfg(test)]
mod web_seed_mirror_host_tests {
    use super::build_web_seed_mirror_hosts;
    use crate::protocol::mirrors::{UrlVars, WebSeedMirrorSource, WebSeedMirrors};
    use nodestone_engine::{WebSeedMirrorHost, WebSeedMirrorMount};
    use serde_json::{json, Value};

    fn source(
        provider: &str,
        namespace: &str,
        revision: i64,
        mirrors: Value,
    ) -> WebSeedMirrorSource {
        WebSeedMirrorSource {
            namespace: namespace.to_owned(),
            vars: UrlVars::new(provider, namespace, revision),
            mirrors: WebSeedMirrors::parse(Some(&mirrors)),
        }
    }

    #[test]
    fn builds_host_entries_in_provider_order_with_first_provider_winning() {
        let first = source(
            "https://one.example/root/",
            "alpha",
            3,
            json!({
                "shared.example": [{
                    "from": "fixture/",
                    "to": ["${PROVIDER_URL}/mirror/${NAMESPACE}/${REVISION}"]
                }],
                "a.example": [{ "to": ["https://one.example/a"] }]
            }),
        );
        let second = source(
            "https://two.example",
            "beta",
            9,
            json!({
                "shared.example": [{ "to": ["https://two.example/shared"] }],
                "b.example": [{ "from": "fixture/", "to": [] }]
            }),
        );

        assert_eq!(
            build_web_seed_mirror_hosts(&[first, second]),
            vec![
                WebSeedMirrorHost {
                    host: "a.example".to_owned(),
                    mounts: vec![WebSeedMirrorMount {
                        from: String::new(),
                        to: vec!["https://one.example/a".to_owned()],
                    }],
                },
                WebSeedMirrorHost {
                    host: "shared.example".to_owned(),
                    mounts: vec![WebSeedMirrorMount {
                        from: "fixture/".to_owned(),
                        to: vec!["https://one.example/root/mirror/alpha/3".to_owned()],
                    }],
                },
                WebSeedMirrorHost {
                    host: "b.example".to_owned(),
                    mounts: vec![WebSeedMirrorMount {
                        from: "fixture/".to_owned(),
                        to: Vec::new(),
                    }],
                },
            ]
        );
    }

    #[test]
    fn preserves_present_invalid_hosts_and_drops_bad_bases_individually() {
        let first = source(
            "https://m.example",
            "ns",
            1,
            json!({
                "bad.example": [
                    { "from": "dup", "to": [] },
                    { "from": "dup", "to": [] }
                ],
                "disabled.example": [],
                "drop-bases.example": [{
                    "from": "fixture/",
                    "to": [
                        "${UNKNOWN}/m",
                        "https://m.example/x/",
                        "https://m.example/ok",
                        "${PROVIDER_URL}/ok"
                    ]
                }]
            }),
        );
        let second = source(
            "https://m.example",
            "ns",
            2,
            json!({
                "bad.example": [{ "to": ["https://m.example/later"] }]
            }),
        );

        assert_eq!(
            build_web_seed_mirror_hosts(&[first, second]),
            vec![
                WebSeedMirrorHost {
                    host: "bad.example".to_owned(),
                    mounts: Vec::new(),
                },
                WebSeedMirrorHost {
                    host: "disabled.example".to_owned(),
                    mounts: Vec::new(),
                },
                WebSeedMirrorHost {
                    host: "drop-bases.example".to_owned(),
                    mounts: vec![WebSeedMirrorMount {
                        from: "fixture/".to_owned(),
                        to: vec!["https://m.example/ok".to_owned()],
                    }],
                },
            ]
        );
    }

    #[test]
    fn absent_or_empty_tables_produce_no_host_entries() {
        assert!(build_web_seed_mirror_hosts(&[]).is_empty());
        let empty = source("https://m.example", "ns", 1, json!({}));
        assert!(build_web_seed_mirror_hosts(&[empty]).is_empty());
    }
}

thread_local! {
    static SCOPED_LOG_SINK: RefCell<Option<LogSink>> = RefCell::new(None);
}

struct ScopedLogSinkGuard {
    previous: Option<LogSink>,
}

impl Drop for ScopedLogSinkGuard {
    fn drop(&mut self) {
        SCOPED_LOG_SINK.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

#[cfg(test)]
mod target_tests {
    use super::{remove_wrong_sized_target, safe_join, url_file_name};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "nodestone-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn zero_expected_size_never_deletes_the_target() {
        let root = temp_root("zero-size");
        let destination = root.join("zero.bin");
        fs::write(&destination, b"x").unwrap();
        assert!(!remove_wrong_sized_target(&destination, 0).unwrap());
        assert_eq!(fs::read(&destination).unwrap(), b"x");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn trailing_slash_urls_fall_back_to_download_bin() {
        assert_eq!(url_file_name("https://host/path/"), "download.bin");
        assert_eq!(url_file_name("https://host/"), "download.bin");
        assert_eq!(url_file_name("https://host/name.jar?x=/"), "name.jar");
        assert_eq!(url_file_name("https://host/path"), "path");
    }

    #[test]
    fn safe_join_rejects_parent_and_absolute_paths() {
        let base = std::path::Path::new("base");
        assert!(safe_join(base, "../escape").is_none());
        assert!(safe_join(base, "/abs").is_none());
        assert!(safe_join(base, "").is_none());
        assert_eq!(safe_join(base, "a/b"), Some(base.join("a").join("b")));
    }

    #[test]
    fn safe_join_rejects_existing_links_below_the_base() {
        let root = temp_root("link");
        let outside = temp_root("outside");
        fs::create_dir_all(root.join("dir")).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, root.join("dir").join("link")).is_ok();
        #[cfg(windows)]
        let linked =
            std::os::windows::fs::symlink_dir(&outside, root.join("dir").join("link")).is_ok();
        if linked {
            assert!(safe_join(&root, "dir/link/file.bin").is_none());
        }
        assert!(safe_join(&root, "dir/file.bin").is_some());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn removes_only_wrong_sized_target_files() {
        let root = std::env::temp_dir().join(format!(
            "nodestone-target-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("target.bin");

        assert!(!remove_wrong_sized_target(&destination, 5).unwrap());

        fs::write(&destination, b"12345").unwrap();
        assert!(!remove_wrong_sized_target(&destination, 5).unwrap());
        assert_eq!(fs::read(&destination).unwrap(), b"12345");

        fs::write(&destination, b"12").unwrap();
        assert!(remove_wrong_sized_target(&destination, 5).unwrap());
        assert!(!destination.exists());

        let _ = fs::remove_dir_all(&root);
    }
}

fn direct_hash_of(nsfid: &str) -> Option<String> {
    let hash = nsfid.strip_prefix("sha256:")?;
    if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(hash.to_ascii_lowercase())
    } else {
        None
    }
}

struct ManifestRetry;

impl ManifestRetry {
    /// A cold client has no cached manifest to serve, so a very short cooldown
    /// keeps repeated misses from paying the same connect timeout again while
    /// still letting the next user action notice a recovered source quickly.
    fn cold_delay() -> Duration {
        Duration::from_secs(1)
    }

    /// Matches the historical floor and ceiling: at least a minute between
    /// retries against a source that just failed, at most fifteen.
    fn after_failure(ttl_seconds: i64) -> Duration {
        let requested = if ttl_seconds > 0 {
            ttl_seconds as u64
        } else {
            60
        };
        Duration::from_secs(requested.clamp(60, 900))
    }
}

fn utc_day_now() -> i64 {
    now_secs().div_euclid(86_400)
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|error| storage_error("cannot read the current directory", error))
}

fn seed_stall_limit(options: &Options) -> Option<Duration> {
    if options.stall_timeout_seconds <= 0 {
        None
    } else {
        Some(Duration::from_secs(options.stall_timeout_seconds as u64))
    }
}

fn http_read_timeout(options: &Options) -> Option<Duration> {
    if options.stall_timeout_seconds <= 0 {
        None
    } else {
        Some(Duration::from_secs(options.stall_timeout_seconds as u64))
    }
}

fn effective_manifest_limit(options: &Options) -> u64 {
    if options.max_manifest_bytes > 0 {
        options.max_manifest_bytes as u64
    } else {
        32 * 1024 * 1024
    }
}

fn effective_torrent_limit(options: &Options) -> u64 {
    if options.max_torrent_bytes > 0 {
        options.max_torrent_bytes as u64
    } else {
        32 * 1024 * 1024
    }
}

fn http_settings_for(options: &Options, metadata: bool) -> HttpSettings {
    let request_seconds = if metadata {
        if options.metadata_timeout_seconds > 0 {
            options.metadata_timeout_seconds
        } else {
            15
        }
    } else {
        options.request_timeout_seconds
    };
    let max_body = effective_manifest_limit(options)
        .max(effective_torrent_limit(options))
        .max(crate::metadata::METADATA_MAX_BYTES);
    HttpSettings {
        user_agent: Some(options.effective_user_agent()),
        connect_timeout: Duration::from_secs(options.connect_timeout_seconds.max(0) as u64),
        request_timeout: (request_seconds > 0).then(|| Duration::from_secs(request_seconds as u64)),
        read_timeout: http_read_timeout(options),
        max_body_bytes: max_body,
        proxy: options.proxy.clone(),
        tls: options.tls.clone(),
        resume: options.resume_enabled(),
        ..HttpSettings::default()
    }
}

fn storage_error(context: &str, error: std::io::Error) -> Error {
    let code = match error.kind() {
        std::io::ErrorKind::StorageFull => ErrorCode::DiskFull,
        _ => ErrorCode::StorageFailure,
    };
    Error::new(code, format!("{context}: {error}")).with_phase(ErrorPhase::Io)
}

/// Writes all configured extra root certificate files into one PEM bundle for
/// libtorrent's session-wide TLS context. Returns `None` and removes a stale
/// bundle when no extra roots are configured.
fn prepare_extra_root_bundle(
    certificates: &[PathBuf],
    state_dir: &Path,
) -> Result<Option<PathBuf>> {
    let bundle_path = state_dir.join("extra-root-cas.pem");
    if certificates.is_empty() {
        match fs::remove_file(&bundle_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Error::new(
                    ErrorCode::StorageFailure,
                    format!(
                        "cannot remove stale extra root bundle {}: {error}",
                        bundle_path.display()
                    ),
                ))
            }
        }
        return Ok(None);
    }

    let mut bundle = Vec::new();
    for path in certificates {
        let bytes = fs::read(path).map_err(|error| {
            Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "cannot read extra root certificate {}: {error}",
                    path.display()
                ),
            )
        })?;
        if !bundle.is_empty() && !bundle.ends_with(b"\n") {
            bundle.push(b'\n');
        }
        bundle.extend_from_slice(&bytes);
        if !bundle.ends_with(b"\n") {
            bundle.push(b'\n');
        }
    }

    fs::create_dir_all(state_dir).map_err(|error| {
        Error::new(
            ErrorCode::StorageFailure,
            format!(
                "cannot create session state directory {}: {error}",
                state_dir.display()
            ),
        )
    })?;
    static NEXT_BUNDLE_TEMP: AtomicU64 = AtomicU64::new(0);
    let temp_path = state_dir.join(format!(
        ".extra-root-cas.{}.{}.tmp",
        std::process::id(),
        NEXT_BUNDLE_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(&bundle)?;
        file.flush()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(Error::new(
            ErrorCode::StorageFailure,
            format!(
                "cannot write extra root bundle {}: {error}",
                bundle_path.display()
            ),
        ));
    }
    if let Err(rename_error) = fs::rename(&temp_path, &bundle_path) {
        // Windows cannot replace an existing file with rename; remove the old
        // bundle and retry once. The new bundle is already complete on disk.
        let remove_result = match fs::remove_file(&bundle_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(final_error) = remove_result.and_then(|()| fs::rename(&temp_path, &bundle_path))
        {
            let _ = fs::remove_file(&temp_path);
            return Err(Error::new(
                ErrorCode::StorageFailure,
                format!(
                    "cannot replace extra root bundle {}: {rename_error} / {final_error}",
                    bundle_path.display()
                ),
            ));
        }
    }
    Ok(Some(bundle_path))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    to_hex(&hasher.finalize())
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(to_hex(&hasher.finalize()))
}

/// Asks the filesystem to flush a completed download to stable storage. The
/// best-effort contract matches what 0.4 achieved through the disk cache
/// flush; a failure here must not turn a verified file into an error.
fn sync_file_best_effort(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(path) {
        let _ = file.sync_all();
    } else if let Ok(file) = fs::File::open(path) {
        let _ = file.sync_all();
    }
}

/// Flushes completed files in parallel so a batch with thousands of small
/// files does not pay one serial fsync per file at completion.
fn sync_files_best_effort(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    if workers <= 1 || paths.len() < 64 {
        for path in paths {
            sync_file_best_effort(path);
        }
        return;
    }
    let chunk = paths.len().div_ceil(workers);
    std::thread::scope(|scope| {
        for part in paths.chunks(chunk) {
            scope.spawn(move || {
                for path in part {
                    sync_file_best_effort(path);
                }
            });
        }
    });
}

/// Extracts the HTTP status from the errors produced by the HTTP layer
/// (`HTTP <status> from <url>`).
fn http_status_from_error(error: &Error) -> Option<u16> {
    let rest = error.message.strip_prefix("HTTP ")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn is_gone_error(error: &Error) -> bool {
    matches!(http_status_from_error(error), Some(404 | 410))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ResumeFileFingerprint {
    file_index: u32,
    relative: String,
    target: String,
    size: u64,
    mtime_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ResumeFingerprint {
    version: u32,
    torrenthash: String,
    files: Vec<ResumeFileFingerprint>,
}

fn seed_fingerprint_for(
    parsed: &ParsedTorrent,
    renames: &[(u32, PathBuf)],
    selected: Option<&[u32]>,
) -> Option<ResumeFingerprint> {
    let targets: BTreeMap<u32, &PathBuf> =
        renames.iter().map(|(index, path)| (*index, path)).collect();
    let mut files = Vec::new();
    for file in parsed.files.iter().filter(|file| !file.pad_file) {
        let index = file.index as u32;
        if let Some(selected) = selected {
            if !selected.contains(&index) {
                continue;
            }
        }
        let target = targets.get(&index)?;
        let metadata = fs::metadata(target).ok()?;
        if !metadata.is_file() || metadata.len() != file.size {
            return None;
        }
        let modified = metadata.modified().ok()?;
        let since_epoch = modified.duration_since(UNIX_EPOCH).ok()?;
        let mtime_ns = since_epoch
            .as_secs()
            .checked_mul(1_000_000_000)?
            .checked_add(since_epoch.subsec_nanos() as u64)?;
        files.push(ResumeFileFingerprint {
            file_index: index,
            relative: posix_relative(&file.rel_path),
            target: target.to_string_lossy().into_owned(),
            size: metadata.len(),
            mtime_ns,
        });
    }
    if files.is_empty() {
        return None;
    }
    Some(ResumeFingerprint {
        version: 1,
        torrenthash: parsed.torrenthash.to_ascii_lowercase(),
        files,
    })
}

fn resume_fingerprint_path(state_dir: &Path, hash: &str) -> PathBuf {
    state_dir
        .join("fastresume")
        .join(format!("{hash}.fingerprint.json"))
}

fn resume_blob_path(state_dir: &Path, hash: &str) -> PathBuf {
    state_dir.join("fastresume").join(format!("{hash}.resume"))
}

fn discard_seed_resume(state_dir: &Path, hash: &str) {
    let _ = fs::remove_file(resume_fingerprint_path(state_dir, hash));
    let _ = fs::remove_file(resume_blob_path(state_dir, hash));
}

fn load_seed_resume(state_dir: &Path, hash: &str, expected: &ResumeFingerprint) -> Option<Vec<u8>> {
    let fingerprint_path = resume_fingerprint_path(state_dir, hash);
    let blob_path = resume_blob_path(state_dir, hash);
    let fingerprint = fs::read(&fingerprint_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ResumeFingerprint>(&bytes).ok());
    if fingerprint.as_ref() != Some(expected) {
        discard_seed_resume(state_dir, hash);
        return None;
    }
    let metadata = fs::metadata(&blob_path).ok();
    let usable = metadata
        .as_ref()
        .map(|meta| meta.is_file() && meta.len() > 0 && meta.len() <= 64 * 1024 * 1024)
        .unwrap_or(false);
    if !usable {
        discard_seed_resume(state_dir, hash);
        return None;
    }
    let blob = fs::read(&blob_path).ok().filter(|bytes| !bytes.is_empty());
    if blob.is_none() {
        discard_seed_resume(state_dir, hash);
    }
    blob
}

fn write_seed_fingerprint(state_dir: &Path, fingerprint: &ResumeFingerprint) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(fingerprint)
        .map_err(|error| storage_error("cannot encode the fastresume fingerprint", error.into()))?;
    let path = resume_fingerprint_path(state_dir, &fingerprint.torrenthash);
    save_atomic(&path, &bytes)
}

fn save_atomic(destination: &Path, bytes: &[u8]) -> Result<()> {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| storage_error("cannot create the download directory", error))?;
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("download.bin");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".{file_name}.{nonce}.part"));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(storage_error(
            "cannot write the temporary download file",
            error,
        ));
    }
    if let Err(error) = fs::rename(&temporary, destination) {
        let _ = fs::remove_file(&temporary);
        return Err(storage_error(
            "cannot move the completed file into place",
            error,
        ));
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    if let Ok(directory) = fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

fn safe_join(base: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty() {
        return None;
    }
    let path = Path::new(relative);
    if path.is_absolute() {
        return None;
    }
    let mut result = base.to_path_buf();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                result.push(part);
                // Reject an existing symlink or Windows reparse point below
                // the base directory: a pre-created link must not redirect a
                // write or read outside the directory.
                if let Ok(metadata) = fs::symlink_metadata(&result) {
                    if is_link_or_reparse_point(&metadata) {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
    Some(result)
}

/// `true` when `metadata` describes a symbolic link or a Windows reparse
/// point (which includes directory junctions and mount points).
#[cfg(not(windows))]
fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// `true` when `metadata` describes a symbolic link or a Windows reparse
/// point (which includes directory junctions and mount points).
#[cfg(windows)]
fn is_link_or_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn url_file_name(url: &str) -> String {
    let before_query = url.split(['?', '#']).next().unwrap_or(url);
    // Match the 0.4 behaviour: a URL that ends in a path separator has no
    // file name segment, so the caller gets the generic fallback instead of
    // the last directory name.
    if before_query.ends_with('/') {
        return "download.bin".to_string();
    }
    let segment = before_query.rsplit('/').next().unwrap_or("");
    if segment.is_empty() {
        return "download.bin".to_string();
    }
    let safe = make_portable_segment(segment.as_bytes());
    String::from_utf8_lossy(&safe).into_owned()
}

fn orig_url_from_url_nsfid(nsfid: &str) -> Option<String> {
    let encoded = nsfid.strip_prefix("url:")?;
    let bytes = base64_decode(encoded)?;
    String::from_utf8(bytes).ok()
}

/// Describes the effective proxy selection for diagnostics: where the
/// selection comes from, the explicit URL with credentials removed, and the
/// `no_proxy` exemptions in effect.
fn proxy_diagnostics(options: &Options) -> (String, String, String) {
    match options.proxy.mode {
        crate::config::ProxyMode::Disabled => {
            ("disabled".to_string(), String::new(), String::new())
        }
        crate::config::ProxyMode::Explicit => {
            let url = options
                .proxy
                .url
                .as_deref()
                .map(redact_proxy_url)
                .unwrap_or_default();
            (
                "explicit".to_string(),
                url,
                options.proxy.no_proxy.clone().unwrap_or_default(),
            )
        }
        crate::config::ProxyMode::Auto => {
            let mut env_names = Vec::new();
            for name in [
                "ALL_PROXY",
                "all_proxy",
                "HTTPS_PROXY",
                "https_proxy",
                "HTTP_PROXY",
                "http_proxy",
            ] {
                let set = std::env::var_os(name)
                    .map(|value| !value.is_empty())
                    .unwrap_or(false);
                if set {
                    env_names.push(name);
                }
            }
            if env_names.is_empty() {
                ("auto-system".to_string(), String::new(), String::new())
            } else {
                (
                    "auto-environment".to_string(),
                    String::new(),
                    format!("environment:{}", env_names.join(",")),
                )
            }
        }
    }
}

/// Strips credentials from a proxy URL so diagnostics never print secrets.
fn redact_proxy_url(raw: &str) -> String {
    match reqwest::Url::parse(raw) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.to_string()
        }
        Err(_) => String::new(),
    }
}

/// Removes credentials, query parameters and fragments before a URL enters a
/// diagnostic event. Paths are kept because they identify the published file.
fn diagnostic_url(raw: &str) -> String {
    match reqwest::Url::parse(raw) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => raw.split(['?', '#']).next().unwrap_or(raw).to_string(),
    }
}

fn nsfid_from_input(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "empty file identifier",
        ));
    }
    if trimmed.starts_with("url:") || trimmed.starts_with("sha256:") {
        return Ok(trimmed.to_string());
    }
    nsfid_from_url(trimmed)
}

/// NCP v0.12 tier-2 fetch: any absolute `http(s)` URL. A raw URL may carry a
/// query or fragment, so it need not have an NCP-URL identifier form. A
/// `url:` NSFID is decoded and accepted under the same rule; other identifiers
/// are not arbitrary URLs.
fn arbitrary_url_from_input(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if let Some(encoded) = trimmed.strip_prefix("url:") {
        let bytes = base64_decode(encoded)?;
        let url = String::from_utf8(bytes).ok()?;
        return http_url(url.trim());
    }
    http_url(trimmed)
}

fn http_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
        Some(url.to_string())
    } else {
        None
    }
}

fn failure_from_error(input: &str, nsfid_or_url: &str, error: &Error) -> FileFailure {
    FileFailure {
        input: input.to_string(),
        nsfid_or_url: nsfid_or_url.to_string(),
        code: error.code as i32,
        code_name: error.code_name().to_string(),
        message: error.message.clone(),
        phase: error.phase.name().to_string(),
    }
}

fn failure(
    input: &str,
    nsfid_or_url: &str,
    code: ErrorCode,
    phase: ErrorPhase,
    message: impl Into<String>,
) -> FileFailure {
    FileFailure {
        input: input.to_string(),
        nsfid_or_url: nsfid_or_url.to_string(),
        code: code as i32,
        code_name: code.name().to_string(),
        message: message.into(),
        phase: phase.name().to_string(),
    }
}

/// Tracks the last progress frame and guarantees one terminal frame when an
/// operation returns an error before emitting one itself.
struct ProgressCapture<'a> {
    inner: Option<&'a mut dyn FnMut(Progress)>,
    last: Option<Progress>,
    terminal_sent: bool,
}

impl<'a> ProgressCapture<'a> {
    fn new(inner: Option<&'a mut dyn FnMut(Progress)>) -> Self {
        Self {
            inner,
            last: None,
            terminal_sent: false,
        }
    }

    fn emit(&mut self, frame: Progress) {
        if self.terminal_sent {
            return;
        }
        if frame.terminal {
            self.terminal_sent = true;
        }
        self.last = Some(frame);
        if let Some(callback) = self.inner.as_deref_mut() {
            callback(frame);
        }
    }

    fn ensure_terminal(&mut self, scope: ProgressScope) {
        if self.terminal_sent {
            return;
        }
        let mut frame = self.last.unwrap_or(Progress {
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            rate: 0.0,
            upload_rate: 0.0,
            download_rate: 0.0,
            num_peers: 0,
            num_seeds: 0,
            torrent_count: 0,
            total_upload: 0,
            total_download: 0,
            scope,
            item_index: None,
            terminal: true,
        });
        frame.scope = scope;
        frame.item_index = None;
        frame.terminal = true;
        self.terminal_sent = true;
        if let Some(callback) = self.inner.as_deref_mut() {
            callback(frame);
        }
    }
}

struct BatchTracker {
    files_total: i32,
    files_done: i32,
    bytes_total: i64,
    bytes_done: i64,
    started: Instant,
}

impl BatchTracker {
    /// Advances the batch byte counter without ever letting it move backwards.
    fn advance(&mut self, bytes: i64) {
        if bytes > self.bytes_done {
            self.bytes_done = bytes;
        }
    }

    fn progress(
        &self,
        item_index: Option<usize>,
        scope: ProgressScope,
        terminal: bool,
    ) -> Progress {
        let elapsed = self.started.elapsed().as_secs_f64();
        let rate = if elapsed > 0.0 {
            self.bytes_done as f64 / elapsed
        } else {
            0.0
        };
        Progress {
            files_done: self.files_done,
            files_total: self.files_total,
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
            rate,
            upload_rate: 0.0,
            download_rate: rate,
            num_peers: 0,
            num_seeds: 0,
            torrent_count: 0,
            total_upload: 0,
            total_download: self.bytes_done,
            scope,
            item_index,
            terminal,
        }
    }
}

struct ResolvedDirect {
    row: NsciRow,
    delivery: ManifestDelivery,
    expected_size: i64,
    orig_url: Option<String>,
    manifest_generation: u64,
}

/// A tier-2 URL that is not described by any manifest or NSCL row. It has no
/// declared hash or size, so it is downloaded without verification.
struct ArbitraryDownload {
    url: String,
    nsfid: String,
    destination: PathBuf,
}

struct ResolvedTorrent {
    row: NsciRow,
    meta: Arc<TorrentMeta>,
    file_index: u32,
    relative: String,
    expected_size: i64,
    orig_url: Option<String>,
}

/// Lookup tables for one torrent's files, built once per hash so preparing a
/// large batch does not scan the file list once per requested file.
struct TorrentIndex {
    meta: Arc<TorrentMeta>,
    by_rel_path: HashMap<String, usize>,
    by_nsfid: HashMap<String, usize>,
}

enum PreparedFile {
    Direct(ResolvedDirect),
    Torrent(ResolvedTorrent),
    Arbitrary(ArbitraryDownload),
}

enum ResolvedManifestFile {
    Direct(ResolvedDirect),
    Torrent(ResolvedTorrent),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManifestAssetKind {
    Direct,
    Torrent,
}

/// The manifest-controlled identity of one file resolution. Asset URLs and
/// torrent hashes belong to it: after a forced refresh a change in either is
/// what makes one retry worthwhile.
#[derive(Clone, PartialEq, Eq)]
struct FileMapping {
    kind: ManifestAssetKind,
    torrenthash: String,
    rel_path: Option<String>,
    orig_url: Option<String>,
    delivery: Option<ManifestDelivery>,
}

struct RegistryState {
    providers: Vec<ProviderState>,
    manifest: Option<Manifest>,
}

struct NetworkCostState {
    cost: NetworkCost,
    declared: bool,
    last_probe: Option<Instant>,
}

type NetworkCostProbe = Arc<dyn Fn() -> Result<NetworkCost> + Send + Sync>;

struct SeedEntry {
    id: TorrentId,
    name: String,
    explicit_paused: bool,
    policy_paused: bool,
    last_activity: Instant,
    last_wanted_done: u64,
    last_uploaded: u64,
    last_downloaded: u64,
}

/// One SDK client bound to a cache directory, download directory and provider
/// list. Calls take `&self`; the SQLite connection, provider registry and
/// upload budget have their own short-lived locks, and no lock is held while
/// a network transfer or user callback runs. Callbacks run inline on the
/// caller's thread.
pub struct Client {
    config: Config,
    options: RwLock<Options>,
    store: Store,
    http: RwLock<Arc<HttpClient>>,
    metadata_http: RwLock<Arc<HttpClient>>,
    metadata: Mutex<MetadataState>,
    registry: Mutex<RegistryState>,
    refresh_gate: Mutex<()>,
    /// Incremented at the end of every real manifest refresh attempt. Asset
    /// requests capture it when they resolve a file, so a 404 can tell whether
    /// another request already refreshed the manifest since that resolution.
    manifest_generation: AtomicU64,
    /// The last failed manifest refresh and the instant until which an
    /// implicit freshness check must not repeat it. An explicit
    /// `refresh_manifest` call bypasses this.
    manifest_failure: Mutex<Option<(Instant, Error)>>,
    upload_limits: Mutex<UploadLimits>,
    engine: Mutex<Option<Arc<Session>>>,
    seeds: Mutex<BTreeMap<String, SeedEntry>>,
    /// In-flight torrent downloads keyed by lowercase info-hash. `stop_seed`
    /// sets these flags so a running download of the same torrent ends with
    /// `Cancelled`, matching the 0.4 ability to stop a downloading torrent.
    active_downloads: Mutex<HashMap<String, Vec<Arc<AtomicBool>>>>,
    /// Highest upload counter already billed against the daily allowance for
    /// each active torrent. Counters are tracked per torrent so removing one
    /// torrent cannot lower the watermark for the others; covered torrents
    /// include downloads as well as seeds.
    upload_watermarks: Mutex<HashMap<String, u64>>,
    /// Last (rate, hard-block) pair successfully applied to the live session.
    /// This lets periodic quota ticks detect a UTC day rollover and a finished
    /// download without waiting for more billed upload bytes.
    applied_upload_state: Mutex<Option<(u64, bool)>>,
    network_cost: Mutex<NetworkCostState>,
    network_probe: Mutex<Option<NetworkCostProbe>>,
    upload_policy: Mutex<UploadPolicy>,
    log_sink: Mutex<Option<LogSink>>,
    diagnostic_sink: Mutex<Option<DiagnosticSink>>,
    engine_diagnostics: AtomicBool,
    active_http: Mutex<BTreeMap<u64, serde_json::Value>>,
    diagnostic_next_id: AtomicU64,
    shut_down: AtomicBool,
    shutdown_cancel: CancelHandle,
    active_ops: Mutex<HashMap<ThreadId, usize>>,
    active_ops_cv: Condvar,
}

struct OperationGuard<'a> {
    client: &'a Client,
}

/// Unregisters one in-flight download when it finishes or unwinds.
struct DownloadStopGuard<'a> {
    client: &'a Client,
    hash: String,
    flag: Arc<AtomicBool>,
}

impl Drop for DownloadStopGuard<'_> {
    fn drop(&mut self) {
        {
            let mut downloads = self
                .client
                .active_downloads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut empty = false;
            if let Some(flags) = downloads.get_mut(&self.hash) {
                flags.retain(|flag| !Arc::ptr_eq(flag, &self.flag));
                empty = flags.is_empty();
            }
            if empty {
                downloads.remove(&self.hash);
            }
        }
        // The download policy may have blocked uploads for the duration of
        // this transfer; restore the normal upload state once it ends.
        let _ = self.client.sync_upload_rate();
    }
}

impl Drop for OperationGuard<'_> {
    fn drop(&mut self) {
        let current = std::thread::current().id();
        let mut active = self
            .client
            .active_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = active.get_mut(&current) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                active.remove(&current);
                self.client.active_ops_cv.notify_all();
            }
        }
    }
}

impl Client {
    /// Opens a client, creating the cache directories and replaying cached
    /// manifests. Cached state is used without network access during open.
    pub fn open(mut config: Config) -> Result<Client> {
        validate_config(&config)?;
        validate_options(&config.options)?;
        // Resolve both directories once. The engine joins `save_path` with
        // rename targets; handing it relative paths makes those two relative
        // bases compound (for example `work/files/work/files/...`).
        config.cache_dir = absolute_path(&config.cache_dir)?;
        config.download_dir = absolute_path(&config.download_dir)?;
        let store = Store::open(config.cache_dir.join(crate::store::STATE_DIR_NAME))?;
        // 0.4 created the download directory while opening the client; keep
        // that guarantee so callers never observe a missing directory.
        fs::create_dir_all(&config.download_dir)
            .map_err(|error| storage_error("cannot create the download directory", error))?;
        let http = HttpClient::with_settings(http_settings_for(&config.options, false))?;
        let metadata_http = HttpClient::with_settings(http_settings_for(&config.options, true))?;
        let options = config.options.clone();
        let upload_limits = options.upload_limits;
        let upload_policy = options.upload_policy;
        let mut providers: Vec<ProviderState> = config
            .providers
            .iter()
            .cloned()
            .map(ProviderState::new)
            .collect();
        for state in &mut providers {
            load_cached(&store, &http, state);
        }
        let manifest = match apply_store_state(&store, &providers) {
            Ok((manifest, _logs)) => manifest,
            Err(_) => union_manifest(&providers),
        };
        let client = Client {
            config,
            options: RwLock::new(options),
            store,
            http: RwLock::new(Arc::new(http)),
            metadata_http: RwLock::new(Arc::new(metadata_http)),
            metadata: Mutex::new(MetadataState::new()),
            registry: Mutex::new(RegistryState {
                providers,
                manifest,
            }),
            refresh_gate: Mutex::new(()),
            manifest_generation: AtomicU64::new(0),
            manifest_failure: Mutex::new(None),
            upload_limits: Mutex::new(upload_limits),
            engine: Mutex::new(None),
            seeds: Mutex::new(BTreeMap::new()),
            active_downloads: Mutex::new(HashMap::new()),
            upload_watermarks: Mutex::new(HashMap::new()),
            applied_upload_state: Mutex::new(None),
            network_cost: Mutex::new(NetworkCostState {
                cost: NetworkCost::Unknown,
                declared: false,
                last_probe: None,
            }),
            network_probe: Mutex::new(None),
            upload_policy: Mutex::new(upload_policy),
            log_sink: Mutex::new(None),
            diagnostic_sink: Mutex::new(None),
            engine_diagnostics: AtomicBool::new(false),
            active_http: Mutex::new(BTreeMap::new()),
            diagnostic_next_id: AtomicU64::new(1),
            shut_down: AtomicBool::new(false),
            shutdown_cancel: CancelHandle::new(),
            active_ops: Mutex::new(HashMap::new()),
            active_ops_cv: Condvar::new(),
        };
        // A previous run may have saved a .torrent and exited before its file
        // tree was expanded; recover it now instead of waiting for the first
        // resolve. Per-torrent failures are logged and skipped. Without a
        // cached manifest the lazy recovery in `resolve` must answer from the
        // cached torrent without triggering a manifest fetch.
        let has_manifest_timestamp =
            matches!(client.store.get_revision_fetched_at(), Ok(value) if value > 0);
        if has_manifest_timestamp {
            if let Err(error) = client.expand_pending_torrents() {
                client.emit_log(
                    1,
                    format!(
                        "cannot expand cached torrents while opening the client: {}",
                        error.message
                    ),
                );
            }
        }
        Ok(client)
    }

    /// Installs (or removes) a synchronous log sink.
    ///
    /// Events are delivered on the thread that performs the operation, never
    /// from a background thread and never after the operation returns. The
    /// sink is shared by all operations on this client; pass `None` to detach.
    pub fn set_log_sink(&self, sink: Option<Arc<dyn Fn(LogEvent) + Send + Sync>>) {
        *self
            .log_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = sink;
    }

    /// Installs (or removes) a structured diagnostic event sink.
    ///
    /// Events are only produced while a sink is installed. They currently
    /// cover direct HTTP transfers, including individual URL candidates and
    /// retries, with sanitized URLs. No C ABI exposes this hook.
    pub fn set_diagnostic_sink(&self, sink: Option<DiagnosticSink>) {
        *self
            .diagnostic_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = sink;
    }

    fn diagnostic_sink(&self) -> Option<DiagnosticSink> {
        self.diagnostic_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn emit_diagnostic(&self, name: &str, detail: serde_json::Value) {
        if let Some(sink) = self.diagnostic_sink() {
            sink(DiagnosticEvent {
                name: name.to_string(),
                detail,
            });
        }
    }

    /// Enables or disables the engine diagnostic event stream. Events are
    /// drained with [`Self::take_engine_diagnostics_events`]. This is a
    /// client-side Rust API and is not exposed through the C ABI.
    pub fn set_engine_diagnostics(&self, enabled: bool) -> Result<()> {
        if self.is_shut_down() {
            return Err(Error::new(ErrorCode::NotInitialised, "client is shut down"));
        }
        self.engine_diagnostics.store(enabled, Ordering::SeqCst);
        let session = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(session) = session {
            session
                .set_diagnostics_enabled(enabled)
                .map_err(|error| Error::new(ErrorCode::InternalError, error.to_string()))?;
        }
        Ok(())
    }

    /// Drains queued libtorrent engine events. Only populated while engine
    /// diagnostics are enabled; returns an empty vector when no engine exists
    /// or no events are pending.
    pub fn take_engine_diagnostics_events(&self) -> Result<Vec<serde_json::Value>> {
        let session = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(session) = session else {
            return Ok(Vec::new());
        };
        let raw = session
            .diagnostics_events_json()
            .map_err(|error| Error::new(ErrorCode::InternalError, error.to_string()))?;
        serde_json::from_str(&raw).map_err(|error| {
            Error::new(
                ErrorCode::InternalError,
                format!("invalid engine diagnostics events JSON: {error}"),
            )
        })
    }

    /// Snapshot of direct HTTP requests currently in flight, for diagnostic
    /// detail samples. Empty when diagnostics are disabled.
    pub fn active_http_requests(&self) -> Vec<serde_json::Value> {
        self.active_http
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Runs `operation` with a temporary log sink for all operations on the
    /// current thread. The sink is active only for the duration of the call
    /// (and nested calls on the same thread) and is restored on return or
    /// unwind. It takes precedence over the client's process-wide log sink.
    ///
    /// This is intended for ABI layers that need to route one synchronous
    /// call's log events to a per-call callback without exposing or retaining
    /// that callback in the core.
    pub fn with_log_sink<R>(&self, sink: LogSink, operation: impl FnOnce() -> R) -> R {
        let previous = SCOPED_LOG_SINK.with(|slot| slot.borrow_mut().replace(sink));
        let _guard = ScopedLogSinkGuard { previous };
        operation()
    }

    fn emit_log(&self, level: u8, message: impl Into<String>) {
        let scoped = SCOPED_LOG_SINK.with(|slot| slot.borrow().clone());
        let sink = scoped.or_else(|| {
            self.log_sink
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        });
        if let Some(sink) = sink {
            sink(LogEvent {
                level,
                message: message.into(),
            });
        }
    }

    pub fn download_dir(&self) -> &Path {
        &self.config.download_dir
    }

    pub fn options(&self) -> Options {
        self.current_options()
    }

    /// Re-applies tuning knobs on a live client.
    ///
    /// Settings the running engine was built from are immutable:
    /// `session_state_path`, the listen ports and `extra_trackers` cannot
    /// change while the session exists. Passing a different value for any of
    /// them is an `InvalidArgument` error naming the field.
    pub fn set_options(&self, options: Options) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        validate_options(&options)?;
        let current = self.current_options();
        let immutable = |name: &str| {
            Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "{name} is fixed when the client starts; it can only be changed by creating the client again"
                ),
            )
        };
        if options.session_state_path != current.session_state_path {
            return Err(immutable("session_state_path"));
        }
        if options.listen_port_start != current.listen_port_start {
            return Err(immutable("listen_port_start"));
        }
        if options.listen_port_end != current.listen_port_end {
            return Err(immutable("listen_port_end"));
        }
        if options.extra_trackers != current.extra_trackers {
            return Err(immutable("extra_trackers"));
        }
        if options.tls != current.tls {
            return Err(immutable("tls"));
        }
        if options.upload_limits.rate_limit < 0 || options.upload_limits.daily_limit < 0 {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "upload limits cannot be negative",
            ));
        }
        let http = HttpClient::with_settings(http_settings_for(&options, false))?;
        let metadata_http = HttpClient::with_settings(http_settings_for(&options, true))?;
        self.apply_runtime_settings(&options)?;
        *self
            .http
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(http);
        *self
            .metadata_http
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(metadata_http);
        *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = options.upload_limits;
        *self
            .upload_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = options.upload_policy;
        *self
            .options
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = options;
        self.apply_upload_policy();
        self.sync_upload_rate()?;
        self.emit_log(0, "options applied");
        Ok(())
    }

    fn apply_runtime_settings(&self, options: &Options) -> Result<()> {
        let mut settings = runtime_settings_for(options);
        settings.upload_blocked = self.upload_blocked();
        let guard = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = guard.as_ref() {
            session.apply_settings(&settings).map_err(|error| {
                Error::new(
                    ErrorCode::InternalError,
                    format!("cannot apply the session settings: {error}"),
                )
            })?;
            let previous = self.current_options();
            let proxy_mode = match options.proxy.mode {
                crate::config::ProxyMode::Auto => nodestone_engine::ProxyMode::Auto,
                crate::config::ProxyMode::Disabled => nodestone_engine::ProxyMode::Disabled,
                crate::config::ProxyMode::Explicit => nodestone_engine::ProxyMode::Explicit,
            };
            if let Err(error) = session.set_proxy(
                proxy_mode,
                options.proxy.url.as_deref(),
                options.proxy.no_proxy.as_deref(),
            ) {
                let mut previous_settings = runtime_settings_for(&previous);
                previous_settings.upload_blocked = self.upload_blocked();
                let _ = session.apply_settings(&previous_settings);
                return Err(Error::new(
                    ErrorCode::InvalidArgument,
                    format!("cannot apply the proxy settings to the session: {error}"),
                ));
            }
        }
        Ok(())
    }

    fn current_options(&self) -> Options {
        self.options
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn http_client(&self) -> Arc<HttpClient> {
        Arc::clone(
            &self
                .http
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn metadata_http_client(&self) -> Arc<HttpClient> {
        Arc::clone(
            &self
                .metadata_http
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Adds the engine's aggregate swarm numbers to one progress frame.
    fn fill_aggregate(&self, frame: &mut Progress) {
        let engine = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(session) = engine.as_ref() else {
            return;
        };
        let Ok(totals) = session.session_totals() else {
            return;
        };
        frame.upload_rate = totals.upload_rate as f64;
        frame.download_rate = totals.download_rate as f64;
        frame.num_peers = totals.num_peers as i32;
        frame.num_seeds = totals.num_seeds as i32;
        frame.torrent_count = totals.torrent_count as i32;
        frame.total_upload = totals.total_upload as i64;
        frame.total_download = totals.total_download as i64;
    }

    fn progress_frame(
        &self,
        tracker: &BatchTracker,
        index: Option<usize>,
        scope: ProgressScope,
        terminal: bool,
    ) -> Progress {
        let mut frame = tracker.progress(index, scope, terminal);
        self.fill_aggregate(&mut frame);
        frame
    }

    fn is_shut_down(&self) -> bool {
        self.shut_down.load(Ordering::Acquire)
    }

    fn begin_operation(&self) -> OperationGuard<'_> {
        let mut active = self
            .active_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *active.entry(std::thread::current().id()).or_insert(0) += 1;
        OperationGuard { client: self }
    }

    fn wait_for_other_operations(&self) {
        let current = std::thread::current().id();
        let mut active = self
            .active_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            let busy = active
                .iter()
                .any(|(thread, count)| *thread != current && *count > 0);
            if !busy {
                return;
            }
            active = self
                .active_ops_cv
                .wait(active)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn with_shutdown_cancel(&self, cancel: &CancelHandle) -> CancelHandle {
        cancel.combined_with(&self.shutdown_cancel)
    }

    fn require_running(&self) -> Result<()> {
        if self.is_shut_down() {
            Err(Error::new(ErrorCode::NotInitialised, "client is shut down"))
        } else {
            Ok(())
        }
    }

    pub fn provider_count(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .len()
    }

    /// The providers this client serves, in resolution order.
    pub fn providers(&self) -> Vec<Provider> {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .iter()
            .map(|state| state.provider.clone())
            .collect()
    }

    pub fn provider_at(&self, index: usize) -> Result<Provider> {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .get(index)
            .map(|state| state.provider.clone())
            .ok_or_else(|| Error::new(ErrorCode::InvalidArgument, "provider index is out of range"))
    }

    pub fn add_provider(&self, provider: &Provider) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        validate_provider(provider)?;
        let mut state = ProviderState::new(provider.clone());
        let http = self.http_client();
        load_cached(&self.store, &http, &mut state);
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if registry
            .providers
            .iter()
            .any(|existing| existing.provider.namespace == provider.namespace)
        {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "a provider with namespace '{}' is already registered",
                    provider.namespace
                ),
            ));
        }
        registry.providers.push(state);
        let (manifest, logs) = apply_store_state(&self.store, &registry.providers)?;
        if manifest.is_some() {
            registry.manifest = manifest;
        }
        drop(registry);
        for (level, message) in logs {
            self.emit_log(level, message);
        }
        Ok(())
    }

    pub fn provider_revision(&self, namespace: &str) -> Result<i64> {
        Ok(self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .iter()
            .find(|state| state.provider.namespace == namespace)
            .map(|state| state.revision)
            .unwrap_or(-1))
    }

    pub fn local_revision(&self) -> i64 {
        let registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .providers
            .first()
            .map(|state| state.revision)
            .unwrap_or(-1)
    }

    /// Mirror tables from verified provider manifests, in provider order.
    ///
    /// This is the Rust handoff for engine integration: for each source,
    /// expand `to` bases with `source.vars` and derive candidates for a
    /// WebSeed URL with `source.mirrors` (or `source.candidates`).
    pub fn web_seed_mirror_sources(&self) -> Vec<WebSeedMirrorSource> {
        let registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .providers
            .iter()
            .filter_map(|state| {
                let manifest = state.manifest.as_ref()?;
                if manifest.web_seed_mirrors.is_empty() {
                    return None;
                }
                let suffix = format!("/v012/{}/latest.json", manifest.namespace_id);
                let provider_root = manifest
                    .source_url
                    .strip_suffix(&suffix)
                    .map(str::to_string)
                    .or_else(|| state.provider.urls.first().cloned())
                    .unwrap_or_default();
                Some(WebSeedMirrorSource {
                    namespace: manifest.namespace_id.clone(),
                    vars: UrlVars::new(
                        provider_root,
                        manifest.namespace_id.clone(),
                        manifest.revision,
                    ),
                    mirrors: manifest.web_seed_mirrors.clone(),
                })
            })
            .collect()
    }

    /// Ordered WebSeed candidates for `original_url`: the official URL first,
    /// then mirrors from every verified provider manifest, de-duplicated
    /// across tables. Legacy `info["ns-mirrors"]` prefixes are not consulted
    /// here; engine integration can pass them to `source.candidates`.
    pub fn web_seed_candidates(&self, original_url: &str) -> Vec<String> {
        let mut urls = vec![original_url.to_string()];
        for source in self.web_seed_mirror_sources() {
            for url in source.candidates(original_url, None) {
                if !urls.iter().any(|existing| existing == &url) {
                    urls.push(url);
                }
            }
        }
        urls
    }

    /// The prepared engine mirror table from the current verified manifests.
    fn prepared_web_seed_mirrors(&self) -> Vec<WebSeedMirrorHost> {
        build_web_seed_mirror_hosts(&self.web_seed_mirror_sources())
    }

    pub fn set_upload_limits(&self, limits: UploadLimits) -> Result<()> {
        self.require_running()?;
        if limits.rate_limit < 0 || limits.daily_limit < 0 {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "upload limits must not be negative",
            ));
        }
        // Sample the current upload counters before applying the new limits
        // so `uploaded_today()` and the rate limit react immediately instead
        // of waiting for the next service tick (matching 0.4).
        self.service_upload_budget();
        *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = limits;
        self.sync_upload_rate()
    }

    /// Sets the session-wide libtorrent download rate limit in bytes per
    /// second. `0` removes the limit. Direct HTTP downloads are unaffected.
    pub fn set_download_rate_limit(&self, rate_limit: i64) -> Result<()> {
        if !(0..=i32::MAX as i64).contains(&rate_limit) {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "download_rate_limit must be within 0..=2147483647",
            ));
        }
        self.update_runtime_options(|options| options.download_rate_limit = rate_limit)
    }

    /// Changes the web-seed/thread budget used by subsequent connections.
    /// `0` selects the default of 64. Lowering the value does not cancel
    /// blocks already in flight.
    pub fn set_download_threads(&self, threads: i32) -> Result<()> {
        if threads < 0 {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "threads must not be negative",
            ));
        }
        let threads = if threads == 0 { 64 } else { threads };
        self.update_runtime_options(|options| options.max_web_seed_connections = threads)
    }

    /// Enables or disables BitTorrent peer transport at runtime.
    pub fn set_peers_enabled(&self, enabled: bool) -> Result<()> {
        self.update_runtime_options(|options| options.enable_peers = enabled)
    }

    /// Enables or disables HTTP web seeds at runtime. The candidate list is
    /// retained, so re-enabling resumes web-seed use.
    pub fn set_web_seeds_enabled(&self, enabled: bool) -> Result<()> {
        self.update_runtime_options(|options| options.enable_web_seeds = enabled)
    }

    /// Enables or disables tracker announces and scrapes at runtime.
    pub fn set_trackers_enabled(&self, enabled: bool) -> Result<()> {
        self.update_runtime_options(|options| options.enable_trackers = enabled)
    }

    fn update_runtime_options(&self, change: impl FnOnce(&mut Options)) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let mut options = self.current_options();
        change(&mut options);
        validate_options(&options)?;
        self.apply_runtime_settings(&options)?;
        *self
            .options
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = options;
        self.emit_log(0, "runtime options applied");
        Ok(())
    }

    pub fn upload_limits(&self) -> Result<UploadLimits> {
        Ok(*self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    pub fn uploaded_today(&self) -> i64 {
        self.store.uploaded_bytes(utc_day_now()).unwrap_or(0)
    }

    pub fn remaining_daily_upload(&self) -> i64 {
        let limits = *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if limits.daily_limit <= 0 {
            -1
        } else {
            (limits.daily_limit - self.uploaded_today()).max(0)
        }
    }

    pub fn upload_policy(&self) -> UploadPolicy {
        *self
            .upload_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_upload_policy(&self, policy: UploadPolicy) -> Result<()> {
        self.require_running()?;
        *self
            .upload_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = policy;
        self.apply_upload_policy();
        self.sync_upload_rate()
    }

    /// Returns the currently known network cost without probing.
    ///
    /// This is a pure read: querying from a UI or C ABI caller never blocks
    /// on a platform probe. Probing happens in [`Client::refresh_network_cost`]
    /// and on the service tick (`service_upload_budget`).
    pub fn network_cost(&self) -> NetworkCost {
        self.peek_network_cost()
    }

    /// Reads the cached cost without probing the platform.
    fn peek_network_cost(&self) -> NetworkCost {
        self.network_cost
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .cost
    }

    /// Explicitly re-probes the platform network cost while no cost was
    /// declared.
    ///
    /// Probing happens at most once every 30 seconds, only when
    /// `upload_policy.detect_network_cost` is on and the launcher has
    /// not declared a non-Unknown cost. `set_network_cost(Unknown)` hands
    /// detection back to the probe. Returns the cost known after this call.
    pub fn refresh_network_cost(&self) -> NetworkCost {
        let policy = self.upload_policy();
        {
            let mut state = self
                .network_cost
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let due = !state.declared
                && policy.detect_network_cost
                && state
                    .last_probe
                    .is_none_or(|last| last.elapsed() >= Duration::from_secs(30));
            if !due {
                return state.cost;
            }
            state.last_probe = Some(Instant::now());
        }
        let probed = {
            let probe = self
                .network_probe
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            match probe {
                Some(probe) => probe().unwrap_or(NetworkCost::Unknown),
                None => match nodestone_engine::probe_network_cost() {
                    Ok(nodestone_engine::NetworkCost::Unmetered) => NetworkCost::Unmetered,
                    Ok(nodestone_engine::NetworkCost::Metered) => NetworkCost::Metered,
                    _ => NetworkCost::Unknown,
                },
            }
        };
        let changed = {
            let mut state = self
                .network_cost
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changed = state.cost != probed;
            state.cost = probed;
            changed
        };
        if changed {
            self.apply_upload_policy();
            let _ = self.sync_upload_rate();
        }
        probed
    }

    /// Test seam: replaces the platform network-cost probe.
    pub fn set_network_cost_probe(&self, probe: Option<NetworkCostProbe>) {
        *self
            .network_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = probe;
    }

    pub fn set_network_cost(&self, cost: NetworkCost) -> Result<()> {
        self.require_running()?;
        {
            let mut state = self
                .network_cost
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.cost = cost;
            state.declared = cost != NetworkCost::Unknown;
            if cost == NetworkCost::Unknown {
                state.last_probe = None;
            }
        }
        self.apply_upload_policy();
        self.sync_upload_rate()
    }

    fn seed_gate_refusal(&self) -> Option<&'static str> {
        let cost = self.network_cost();
        let policy = self.upload_policy();
        if cost == NetworkCost::Metered && !policy.seed_on_metered {
            Some("the network is metered and the upload policy forbids seeding on it")
        } else {
            None
        }
    }

    /// The single admission point shared by every seeding entry point.
    fn admit_seed(&self) -> Result<()> {
        if let Some(reason) = self.seed_gate_refusal() {
            Err(Error::new(
                ErrorCode::UploadDisabled,
                format!("seeding is disabled: {reason}"),
            )
            .with_phase(ErrorPhase::Engine))
        } else {
            Ok(())
        }
    }

    /// Whether the daily upload allowance has been reached. When true the
    /// engine hard-blocks new piece payload uploads until the UTC day changes
    /// or the allowance is raised.
    fn upload_quota_exhausted(&self) -> bool {
        let limits = *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        limits.daily_limit > 0 && self.uploaded_today() >= limits.daily_limit
    }

    fn effective_upload_rate(&self) -> u64 {
        let limits = *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        limits.rate_limit.max(0) as u64
    }

    /// Suppresses torrent piece payload uploads independently of the rate
    /// limit when the daily allowance is spent or the upload policy disables
    /// uploading while a download is active; peer wire control traffic keeps
    /// downloads progressing.
    fn upload_blocked(&self) -> bool {
        self.upload_quota_exhausted() || self.download_upload_blocked()
    }

    fn download_upload_blocked(&self) -> bool {
        if self.upload_policy().upload_while_downloading {
            return false;
        }
        !self
            .active_downloads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    fn sync_upload_rate(&self) -> Result<()> {
        let session = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(session) = session {
            let rate = self.effective_upload_rate();
            let blocked = self.upload_blocked();
            let mut applied = self
                .applied_upload_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *applied != Some((rate, blocked)) {
                session.set_upload_state(rate, blocked).map_err(|error| {
                    engine_failure("cannot apply the upload rate limit", error, "")
                })?;
                *applied = Some((rate, blocked));
            }
        }
        Ok(())
    }

    fn apply_upload_policy(&self) {
        let refusal = self.seed_gate_refusal().is_some();
        let session = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(session) = session else { return };
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for entry in seeds.values_mut() {
            if refusal {
                if !entry.explicit_paused
                    && !entry.policy_paused
                    && session.pause_torrent(&entry.id).is_ok()
                {
                    entry.policy_paused = true;
                }
            } else if entry.policy_paused {
                if !entry.explicit_paused {
                    let _ = session.resume_torrent(&entry.id);
                }
                entry.policy_paused = false;
            }
        }
    }

    /// Explicitly refreshes every provider manifest.
    pub fn refresh_manifest(&self) -> Result<i64> {
        let cancel = CancelHandle::new();
        self.refresh_manifest_with_cancel(&cancel)
    }

    pub fn refresh_manifest_with_cancel(&self, cancel: &CancelHandle) -> Result<i64> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(cancel);
        let cancel = &cancel;
        // Only refresh operations contend with each other. A long refresh
        // still never blocks an unrelated direct download or metadata read.
        let _refresh_guard = self
            .refresh_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = self.refresh_manifest_locked(cancel);
        let cancelled = result
            .as_ref()
            .err()
            .is_some_and(|error| error.code == ErrorCode::Cancelled);
        if !cancelled {
            self.manifest_generation.fetch_add(1, Ordering::SeqCst);
        }
        result
    }

    /// Performs the actual refresh while the caller holds `refresh_gate`.
    fn refresh_manifest_locked(&self, cancel: &CancelHandle) -> Result<i64> {
        let (was_empty, snapshot) = {
            let registry = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (registry.manifest.is_none(), registry.providers.clone())
        };
        // The 0.4 contract distinguishes "no usable manifest at all" from
        // "cached manifest still usable": a failed refresh with a usable cache
        // succeeds, except that a revision rollback is surfaced.
        let has_cache = was_empty
            && snapshot.iter().any(|state| {
                state.manifest.is_some()
                    || self
                        .store
                        .get_meta(&format!("manifest.{}.json", state.provider.namespace))
                        .ok()
                        .flatten()
                        .map(|text| !text.trim().is_empty())
                        .unwrap_or(false)
            });
        let had_cache = !was_empty || has_cache;
        let mut any_ok = false;
        let mut last_error: Option<Error> = None;
        let mut rollback_error: Option<Error> = None;
        let mut results: Vec<(usize, ProviderFetchResult)> = Vec::new();
        let http = self.http_client();
        let options = self.current_options();
        let max_manifest_bytes = effective_manifest_limit(&options);
        let max_sources_to_try = if options.max_sources_to_try > 0 {
            options.max_sources_to_try as usize
        } else {
            4
        };
        for (index, state) in snapshot.iter().enumerate() {
            let local_revision = state.revision;
            let fetched = fetch_provider(
                &http,
                &self.store,
                &state.provider,
                local_revision,
                max_manifest_bytes,
                max_sources_to_try,
                cancel,
            );
            results.push((index, fetched));
        }
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut logs: Vec<(u8, String)> = Vec::new();
        for (index, result) in results {
            match result {
                Ok((manifest, body)) => {
                    any_ok = true;
                    let state = &mut registry.providers[index];
                    logs.push((
                        0,
                        format!(
                            "manifest refreshed for {} at revision {}",
                            state.provider.namespace, manifest.revision
                        ),
                    ));
                    state.revision = state.revision.max(manifest.revision);
                    state.fetched_at = now_secs();
                    state.last_error = None;
                    state.manifest = Some(manifest);
                    if let Err(error) =
                        persist(&self.store, state, std::str::from_utf8(&body).unwrap_or(""))
                    {
                        last_error = Some(error);
                    }
                }
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => {
                    if error.code == ErrorCode::RevisionRollback && rollback_error.is_none() {
                        rollback_error = Some(error.clone());
                    }
                    if let Some(state) = registry.providers.get_mut(index) {
                        logs.push((
                            1,
                            format!(
                                "manifest refresh failed for {}: {}",
                                state.provider.namespace, error.message
                            ),
                        ));
                        state.last_error = Some(error.message.clone());
                    }
                    last_error = Some(error);
                }
            }
        }
        if !any_ok {
            let error = last_error.unwrap_or_else(|| {
                Error::new(
                    ErrorCode::NoUsableSource,
                    "no manifest provider is configured",
                )
            });
            let error = if had_cache {
                // With a usable cache, a rollback is the only refresh
                // failure that must reach the caller. Every other failure
                // keeps serving the old manifest and is only recorded.
                match rollback_error {
                    Some(rollback) => rollback,
                    None => {
                        let delay = ManifestRetry::after_failure(options.manifest_ttl_seconds);
                        *self
                            .manifest_failure
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                            Some((Instant::now() + delay, error.clone()));
                        let revision = registry
                            .manifest
                            .as_ref()
                            .map(|manifest| manifest.revision)
                            .or_else(|| registry.providers.iter().map(|state| state.revision).max())
                            .unwrap_or(-1);
                        drop(registry);
                        for (level, message) in logs {
                            self.emit_log(level, message);
                        }
                        return Ok(revision);
                    }
                }
            } else {
                error
            };
            if error.code != ErrorCode::Cancelled {
                let delay = if was_empty {
                    ManifestRetry::cold_delay()
                } else {
                    ManifestRetry::after_failure(options.manifest_ttl_seconds)
                };
                *self
                    .manifest_failure
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some((Instant::now() + delay, error.clone()));
            }
            return Err(error);
        }
        let (merged, store_logs) = apply_store_state(&self.store, &registry.providers)?;
        if let Err(error) = self.store.set_revision_fetched_at(now_secs()) {
            logs.push((
                1,
                format!("cannot record the manifest refresh time: {}", error.message),
            ));
        }
        logs.extend(store_logs);
        if let Some(manifest) = merged {
            registry.manifest = Some(manifest);
        }
        let revision = registry
            .manifest
            .as_ref()
            .map(|manifest| manifest.revision)
            .or_else(|| registry.providers.iter().map(|state| state.revision).max())
            .unwrap_or(-1);
        drop(registry);
        *self
            .manifest_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        for (level, message) in logs {
            self.emit_log(level, message);
        }
        // A newer manifest can publish torrents whose cached .torrent files
        // were written but never expanded; recovery is idempotent.
        if let Err(error) = self.expand_pending_torrents() {
            self.emit_log(
                1,
                format!(
                    "cannot expand cached torrents after the manifest refresh: {}",
                    error.message
                ),
            );
        }
        Ok(revision)
    }

    fn ensure_manifest_fresh(&self, cancel: &CancelHandle) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(Error::new(ErrorCode::Cancelled, "download cancelled"));
        }
        let ttl = self.current_options().manifest_ttl_seconds;
        let now_seconds = now_secs();
        // Freshness is tracked per provider: a provider that was never
        // fetched, or whose own fetched_at is older than the TTL, makes the
        // aggregate stale. Applying a store state must not reset this clock.
        let (was_empty, stale) = {
            let registry = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let was_empty = registry.manifest.is_none();
            let stale = if ttl < 0 {
                false
            } else if was_empty || registry.providers.is_empty() {
                true
            } else {
                registry.providers.iter().any(|state| {
                    state.fetched_at <= 0
                        || ttl == 0
                        || now_seconds.saturating_sub(state.fetched_at) >= ttl
                })
            };
            (was_empty, stale)
        };
        if !stale {
            return Ok(());
        }
        let now = Instant::now();
        {
            let failure = self
                .manifest_failure
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((until, error)) = failure.as_ref() {
                if now < *until {
                    return if was_empty {
                        Err(error.clone())
                    } else {
                        Ok(())
                    };
                }
            }
        }
        match self.refresh_manifest_with_cancel(cancel) {
            Ok(_) => Ok(()),
            Err(error) if error.code == ErrorCode::Cancelled => Err(error),
            Err(error) if was_empty => Err(error),
            Err(error) if error.code == ErrorCode::RevisionRollback => Err(error),
            Err(_) => Ok(()),
        }
    }

    /// Refreshes once after an asset returned 404/410. Concurrent asset
    /// requests that resolved against the same manifest generation share the
    /// first request's refresh attempt; later callers only re-resolve.
    fn refresh_after_gone(&self, observed_generation: u64, cancel: &CancelHandle) -> Result<()> {
        check_cancel(cancel)?;
        let _refresh_guard = self
            .refresh_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        check_cancel(cancel)?;
        if self.manifest_generation.load(Ordering::SeqCst) != observed_generation {
            return Ok(());
        }
        let result = self.refresh_manifest_locked(cancel);
        if let Err(error) = result {
            if error.code == ErrorCode::Cancelled {
                return Err(error);
            }
        }
        // A failed refresh also advances the generation: the manifest did not
        // change, so callers compare the re-resolved mapping and return the
        // original asset error without retrying or looping.
        self.manifest_generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Lists every torrent advertised by the active manifest union.
    pub fn list_torrents(&self) -> Result<Vec<TorrentListing>> {
        self.list_torrents_with_cancel(&CancelHandle::new())
    }

    /// Lists torrents after refreshing a stale manifest; cancellation stops
    /// the refresh before any listing is returned.
    ///
    /// Every configured provider is listed, in configuration order. A torrent
    /// published by more than one namespace appears once, under the first
    /// namespace that carries it; [`TorrentListing::namespace`] names that
    /// namespace.
    pub fn list_torrents_with_cancel(&self, cancel: &CancelHandle) -> Result<Vec<TorrentListing>> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(cancel);
        let cancel = &cancel;
        self.ensure_manifest_fresh(cancel)?;
        let providers: Vec<(String, Manifest)> = {
            let registry = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            registry
                .providers
                .iter()
                .filter_map(|state| {
                    state
                        .manifest
                        .clone()
                        .map(|manifest| (state.provider.namespace.clone(), manifest))
                })
                .collect()
        };
        let mut seen = HashSet::new();
        let mut listings = Vec::new();
        for (namespace, manifest) in providers {
            for (hash, entry) in &manifest.torrents {
                if !seen.insert(hash.clone()) {
                    continue;
                }
                let delivery = &entry.delivery;
                let delivery_kind = if delivery.kind == ManifestDeliveryKind::Integrated
                    && delivery.integrated_type == "raw_file"
                {
                    "raw_file"
                } else {
                    match delivery.kind {
                        ManifestDeliveryKind::Integrated => "integrated",
                        ManifestDeliveryKind::Url => "url",
                        ManifestDeliveryKind::Magnetic => "magnetic",
                    }
                };
                listings.push(TorrentListing {
                    namespace: namespace.clone(),
                    torrenthash: hash.clone(),
                    name: magnet_display_name(&delivery.magnet),
                    delivery_kind: delivery_kind.to_string(),
                    torrent_url: delivery.urls.first().cloned(),
                    magnet: if delivery.magnet.is_empty() {
                        None
                    } else {
                        Some(delivery.magnet.clone())
                    },
                    total_size: -1,
                });
            }
        }
        Ok(listings)
    }

    /// Resolves a file identifier or URL to its cache row, refreshing the
    /// manifest when the identifier is not yet known.
    fn resolve(&self, nsfid: &str, cancel: &CancelHandle) -> Result<NsciRow> {
        if let Some(row) = self.store.lookup(nsfid)? {
            if let Err(error) = self.ensure_manifest_fresh(cancel) {
                if error.code == ErrorCode::Cancelled {
                    return Err(error);
                }
            }
            if let Some(fresh) = self.store.lookup(nsfid)? {
                return Ok(fresh);
            }
            return Ok(row);
        }

        // A previous run may have written a .torrent but died before its file
        // tree was expanded. Recovery is idempotent and happens before any
        // manifest decision, so an indexed entry is answered from the cache.
        self.expand_pending_torrents()?;
        if let Some(row) = self.store.lookup(nsfid)? {
            return Ok(row);
        }

        let direct_hash = direct_hash_of(nsfid);
        let observed_generation = self.manifest_generation.load(Ordering::SeqCst);
        self.ensure_manifest_fresh(cancel)?;
        if self.store.lookup(nsfid)?.is_none() && direct_hash.is_none() {
            // A mapping can be absent only from a stale in-memory manifest
            // while its TTL is still fresh. Force one refresh, but share it
            // with anyone who refreshed while this lookup was waiting.
            self.refresh_after_gone(observed_generation, cancel)?;
            if let Some(row) = self.store.lookup(nsfid)? {
                return Ok(row);
            }
        }
        self.finish_resolve(nsfid, direct_hash.as_deref(), None)
    }

    /// Recovers torrents that were saved but whose expansion transaction never
    /// committed. Failures for one torrent are logged and skipped.
    fn expand_pending_torrents(&self) -> Result<()> {
        for hash in self.store.unexpanded_torrents()? {
            let path = self.store.torrent_path(&hash);
            if !path.exists() {
                continue;
            }
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.emit_log(1, format!("cannot expand cached torrent {hash}: {error}"));
                    continue;
                }
            };
            let parsed = match parse_torrent_v2(&bytes) {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.emit_log(
                        1,
                        format!("cannot expand cached torrent {hash}: {}", error.message),
                    );
                    continue;
                }
            };
            let rows = self.expand_torrent_rows(&parsed);
            match self.store.record_expansion(&hash, &rows) {
                Ok(()) => self.emit_log(
                    0,
                    format!(
                        "recovered unexpanded torrent {hash} ({} entries)",
                        rows.len()
                    ),
                ),
                Err(error) => self.emit_log(
                    1,
                    format!("cannot expand cached torrent {hash}: {}", error.message),
                ),
            }
        }
        Ok(())
    }

    /// Resolves an entry for a batch whose single freshness decision has
    /// already been made. The batch passes the refresh error so an unresolvable
    /// entry reports why the manifest could not be confirmed instead of a
    /// misleading "not found".
    fn resolve_batch(
        &self,
        nsfid: &str,
        refresh_error: Option<&Error>,
        observed_generation: u64,
        cancel: &CancelHandle,
    ) -> Result<NsciRow> {
        if let Some(row) = self.store.lookup(nsfid)? {
            return Ok(row);
        }
        let direct_hash = direct_hash_of(nsfid);
        if direct_hash.is_none() {
            // Do not let a fresh TTL or a previous failure cooldown hide a
            // newly published mapping. Coalesce with an in-flight refresh.
            self.refresh_after_gone(observed_generation, cancel)?;
            if let Some(row) = self.store.lookup(nsfid)? {
                return Ok(row);
            }
        }
        self.finish_resolve(nsfid, direct_hash.as_deref(), refresh_error)
    }

    fn finish_resolve(
        &self,
        nsfid: &str,
        direct_hash: Option<&str>,
        refresh_error: Option<&Error>,
    ) -> Result<NsciRow> {
        if let Some(row) = self.store.lookup(nsfid)? {
            return Ok(row);
        }
        if let Some(hash) = direct_hash {
            if self.direct_source(hash, None).is_some() {
                return Ok(NsciRow {
                    nsfid: nsfid.to_string(),
                    torrenthash: hash.to_string(),
                    rel_path: None,
                    orig_url: None,
                });
            }
        }
        if let Some(error) = refresh_error {
            return Err(error.clone());
        }
        let mut error = Error::new(
            ErrorCode::NotFound,
            "no cached or published file matches the identifier",
        )
        .with_nsfid(nsfid);
        if let Some(url) = orig_url_from_url_nsfid(nsfid) {
            error = error.with_url(&url);
        }
        Err(error)
    }

    /// One freshness decision for a whole batch. Cancellation still ends the
    /// operation; any other refresh failure is returned for the batch entries
    /// that cannot be resolved from the cached manifest.
    fn ensure_manifest_for_batch(&self, cancel: &CancelHandle) -> Result<Option<Error>> {
        match self.ensure_manifest_fresh(cancel) {
            Ok(()) => Ok(None),
            Err(error) if error.code == ErrorCode::Cancelled => Err(error),
            Err(error) => Ok(Some(error)),
        }
    }

    fn direct_source(&self, hash: &str, _nsfid: Option<&str>) -> Option<(ManifestDelivery, i64)> {
        let registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = direct_delivery(&registry.providers, hash) {
            return Some((entry.delivery.clone(), entry.size));
        }
        let manifest = registry.manifest.as_ref()?;
        let entry = manifest.torrents.get(hash)?;
        if entry.delivery.kind == ManifestDeliveryKind::Integrated
            && entry.delivery.integrated_type == "raw_file"
        {
            return Some((entry.delivery.clone(), -1));
        }
        None
    }

    fn resolve_direct(
        &self,
        row: NsciRow,
        input: &str,
        cancel: &CancelHandle,
    ) -> Result<ResolvedDirect> {
        check_cancel(cancel)?;
        let manifest_generation = self.manifest_generation.load(Ordering::SeqCst);
        let orig_url = row
            .orig_url
            .clone()
            .or_else(|| orig_url_from_url_nsfid(&row.nsfid));
        let _ = input;
        let (delivery, expected_size) = self
            .direct_source(&row.torrenthash, Some(&row.nsfid))
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!("file {} is published as a torrent", row.torrenthash),
                )
                .with_nsfid(&row.nsfid)
            })?;
        if delivery.kind == ManifestDeliveryKind::Magnetic {
            return Err(Error::new(
                ErrorCode::TorrentUnavailable,
                format!("file {} is delivered as a torrent magnet", row.torrenthash),
            )
            .with_nsfid(&row.nsfid));
        }
        Ok(ResolvedDirect {
            row,
            delivery,
            expected_size,
            orig_url,
            manifest_generation,
        })
    }

    /// Builds a tier-2 download for a URL input, or `None` when the input is
    /// not an absolute `http(s)` URL (an identifier or malformed text).
    fn prepare_arbitrary(
        &self,
        input: &str,
        nsfid_hint: Option<&str>,
        target_path: Option<&str>,
    ) -> Result<Option<ArbitraryDownload>> {
        let Some(url) = arbitrary_url_from_input(input) else {
            return Ok(None);
        };
        let destination = self.arbitrary_target_path(&url, target_path)?;
        let nsfid = nsfid_hint
            .filter(|nsfid| nsfid.starts_with("url:"))
            .map(str::to_string)
            .unwrap_or_else(|| format!("url:{}", base64_encode(url.as_bytes())));
        Ok(Some(ArbitraryDownload {
            url,
            nsfid,
            destination,
        }))
    }

    fn resolve_torrent(
        &self,
        row: &NsciRow,
        meta_cache: &mut HashMap<String, Arc<TorrentIndex>>,
        cancel: &CancelHandle,
    ) -> Result<ResolvedTorrent> {
        check_cancel(cancel)?;
        let orig_url = row
            .orig_url
            .clone()
            .or_else(|| orig_url_from_url_nsfid(&row.nsfid));
        let index = match meta_cache.get(&row.torrenthash) {
            Some(index) => Arc::clone(index),
            None => {
                let delivery =
                    self.get_torrent_internal(&row.torrenthash, "", Some(row), cancel)?;
                let meta = Arc::new(delivery.meta);
                let mut by_rel_path = HashMap::new();
                let mut by_nsfid = HashMap::new();
                for (position, file) in meta.files.iter().enumerate() {
                    if file.pad_file {
                        continue;
                    }
                    by_rel_path.entry(file.rel_path.clone()).or_insert(position);
                    if let Some(nsfid) = &file.nsfid {
                        by_nsfid.entry(nsfid.clone()).or_insert(position);
                    }
                }
                let index = Arc::new(TorrentIndex {
                    meta,
                    by_rel_path,
                    by_nsfid,
                });
                meta_cache.insert(row.torrenthash.clone(), Arc::clone(&index));
                index
            }
        };
        let file = row
            .rel_path
            .as_deref()
            .and_then(|relative| index.by_rel_path.get(relative))
            .or_else(|| index.by_nsfid.get(row.nsfid.as_str()))
            .and_then(|position| index.meta.files.get(*position))
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!(
                        "torrent {} does not publish file {}",
                        row.torrenthash, row.nsfid
                    ),
                )
                .with_nsfid(&row.nsfid)
            })?;
        if file.index < 0 {
            return Err(
                Error::new(ErrorCode::TorrentInvalid, "torrent file index is negative")
                    .with_nsfid(&row.nsfid),
            );
        }
        let file_index = file.index as u32;
        let relative = file.rel_path.clone();
        let expected_size = file.size.max(0);
        Ok(ResolvedTorrent {
            row: row.clone(),
            meta: Arc::clone(&index.meta),
            file_index,
            relative,
            expected_size,
            orig_url,
        })
    }

    /// Describes the current manifest mapping for one row without fetching
    /// asset bytes. Direct entries are identified by their delivery and
    /// torrent entries by their hash plus advertised delivery.
    fn file_mapping_for_row(&self, row: &NsciRow, cancel: &CancelHandle) -> Result<FileMapping> {
        match self.resolve_direct(row.clone(), "", cancel) {
            Ok(resolved) => Ok(Self::file_mapping_from_direct(&resolved)),
            Err(error) if error.code == ErrorCode::TorrentUnavailable => Ok(FileMapping {
                kind: ManifestAssetKind::Torrent,
                torrenthash: row.torrenthash.to_ascii_lowercase(),
                rel_path: row.rel_path.clone(),
                orig_url: row
                    .orig_url
                    .clone()
                    .or_else(|| orig_url_from_url_nsfid(&row.nsfid)),
                delivery: self.torrent_entry(&row.torrenthash),
            }),
            Err(error) => Err(error),
        }
    }

    fn file_mapping_from_direct(resolved: &ResolvedDirect) -> FileMapping {
        FileMapping {
            kind: ManifestAssetKind::Direct,
            torrenthash: resolved.row.torrenthash.to_ascii_lowercase(),
            rel_path: resolved.row.rel_path.clone(),
            orig_url: resolved.orig_url.clone(),
            delivery: Some(resolved.delivery.clone()),
        }
    }

    fn resolve_manifest_file_once(
        &self,
        row: NsciRow,
        mapping: &FileMapping,
        meta_cache: &mut HashMap<String, Arc<TorrentIndex>>,
        cancel: &CancelHandle,
    ) -> Result<ResolvedManifestFile> {
        match mapping.kind {
            ManifestAssetKind::Direct => Ok(ResolvedManifestFile::Direct(
                self.resolve_direct(row, "", cancel)?,
            )),
            ManifestAssetKind::Torrent => Ok(ResolvedManifestFile::Torrent(
                self.resolve_torrent(&row, meta_cache, cancel)?,
            )),
        }
    }

    /// Resolves one file, refreshing the manifest once when a manifest-owned
    /// asset returns 404/410. The refreshed mapping is retried only when it
    /// differs from the mapping that just failed.
    fn resolve_manifest_file_with_retry(
        &self,
        row: NsciRow,
        meta_cache: &mut HashMap<String, Arc<TorrentIndex>>,
        cancel: &CancelHandle,
    ) -> Result<ResolvedManifestFile> {
        let observed_generation = self.manifest_generation.load(Ordering::SeqCst);
        let mapping = self.file_mapping_for_row(&row, cancel)?;
        match self.resolve_manifest_file_once(row.clone(), &mapping, meta_cache, cancel) {
            Ok(resolved) => Ok(resolved),
            Err(error) if is_gone_error(&error) => {
                self.refresh_after_gone(observed_generation, cancel)?;
                let Some(fresh_row) = self.resolve_row_without_refresh(&row.nsfid)? else {
                    return Err(error);
                };
                let Ok(fresh_mapping) = self.file_mapping_for_row(&fresh_row, cancel) else {
                    return Err(error);
                };
                if fresh_mapping == mapping {
                    return Err(error);
                }
                self.resolve_manifest_file_once(fresh_row, &fresh_mapping, meta_cache, cancel)
            }
            Err(error) => Err(error),
        }
    }

    /// Looks up an nsfid in the manifest/store state already in memory. Used
    /// only after a forced refresh, never as a freshness decision.
    fn resolve_row_without_refresh(&self, nsfid: &str) -> Result<Option<NsciRow>> {
        if let Some(row) = self.store.lookup(nsfid)? {
            return Ok(Some(row));
        }
        let direct_hash = direct_hash_of(nsfid);
        let Some(hash) = direct_hash else {
            return Ok(None);
        };
        if let Some((_, _)) = self.direct_source(&hash, Some(nsfid)) {
            return Ok(Some(NsciRow {
                nsfid: nsfid.to_string(),
                torrenthash: hash,
                rel_path: None,
                orig_url: None,
            }));
        }
        Ok(None)
    }

    fn direct_target_path(&self, row: &NsciRow, explicit: Option<&str>) -> Result<PathBuf> {
        let base = &self.config.download_dir;
        if let Some(target) = explicit.filter(|value| !value.trim().is_empty()) {
            let path = Path::new(target);
            return Ok(if path.is_absolute() {
                path.to_path_buf()
            } else {
                base.join(path)
            });
        }
        if let Some(local_path) = self
            .store
            .direct_file_state(&row.torrenthash)?
            .map(|state| state.local_path)
            .filter(|value| !value.trim().is_empty())
        {
            return Ok(PathBuf::from(local_path));
        }
        if let Some(relative) = row.rel_path.as_deref() {
            if let Some(joined) = safe_join(base, relative) {
                return Ok(joined);
            }
        }
        let fallback_url = row
            .orig_url
            .clone()
            .or_else(|| orig_url_from_url_nsfid(&row.nsfid));
        let name = fallback_url
            .as_deref()
            .map(url_file_name)
            .unwrap_or_else(|| format!("{}.bin", row.torrenthash));
        Ok(base.join(name))
    }

    /// Destination for a tier-2 URL: an explicit request target, otherwise the
    /// URL's final path segment in the download directory.
    fn arbitrary_target_path(&self, url: &str, explicit: Option<&str>) -> Result<PathBuf> {
        let base = &self.config.download_dir;
        if let Some(target) = explicit.filter(|value| !value.trim().is_empty()) {
            let path = Path::new(target);
            return Ok(if path.is_absolute() {
                path.to_path_buf()
            } else {
                base.join(path)
            });
        }
        Ok(base.join(url_file_name(url)))
    }

    fn torrent_target_path(
        &self,
        row: &NsciRow,
        relative: &str,
        explicit: Option<&str>,
    ) -> Result<PathBuf> {
        let base = &self.config.download_dir;
        if let Some(target) = explicit.filter(|value| !value.trim().is_empty()) {
            let path = Path::new(target);
            return Ok(if path.is_absolute() {
                path.to_path_buf()
            } else {
                base.join(path)
            });
        }
        if let Some(joined) = safe_join(base, relative) {
            return Ok(joined);
        }
        let fallback_url = row
            .orig_url
            .clone()
            .or_else(|| orig_url_from_url_nsfid(&row.nsfid));
        let name = fallback_url
            .as_deref()
            .map(url_file_name)
            .unwrap_or_else(|| format!("{}.bin", row.torrenthash));
        Ok(base.join(name))
    }

    fn prepare_torrent_target(
        &self,
        destination: &Path,
        expected_size: i64,
        nsfid: &str,
        torrenthash: &str,
    ) -> Result<()> {
        match remove_wrong_sized_target(destination, expected_size) {
            Ok(true) => {
                self.emit_log(
                    1,
                    format!(
                        "torrent file {} was removed because its size does not match {expected_size}; it will be downloaded again",
                        destination.display()
                    ),
                );
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(error) => Err(Error::new(
                ErrorCode::StorageFailure,
                format!(
                    "cannot remove {} before fetching torrent {} again: {error}",
                    destination.display(),
                    torrenthash
                ),
            )
            .with_phase(ErrorPhase::Io)
            .with_nsfid(nsfid)),
        }
    }

    fn record_direct(&self, hash: &str, size: i64, destination: &Path) -> Result<()> {
        self.store.set_direct_file_state(&DirectFileState {
            sha256: hash.to_string(),
            size,
            local_path: destination.to_string_lossy().into_owned(),
            last_used_at: now_secs(),
        })
    }

    /// Downloads one batch of file requests. Every input has exactly one
    /// result slot; per-item errors are reported in that slot. Cancellation is
    /// returned as an operation-level error.
    pub fn download_files(
        &self,
        requests: &[FileRequest],
        progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<BatchOutcome> {
        self.download_files_with_ids(requests, progress, cancel, &[])
    }

    /// Like [`Client::download_files`], adding per-call Minecraft version ids
    /// whose metadata is used to verify the downloaded files.
    pub fn download_files_with_ids(
        &self,
        requests: &[FileRequest],
        progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
        version_metadata_ids: &[String],
    ) -> Result<BatchOutcome> {
        self.download_files_with_callbacks(requests, progress, None, cancel, version_metadata_ids)
    }

    /// Like [`Client::download_files`], with a separate callback for the
    /// preparation phase. Preparation resolves every input and computes the
    /// total byte count before the first payload byte can be requested; the
    /// normal `progress` stream deliberately stays file/batch oriented.
    pub fn download_files_with_prepare_progress(
        &self,
        requests: &[FileRequest],
        progress: Option<&mut dyn FnMut(Progress)>,
        prepare: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<BatchOutcome> {
        self.download_files_with_callbacks(requests, progress, prepare, cancel, &[])
    }

    fn download_files_with_callbacks(
        &self,
        requests: &[FileRequest],
        progress: Option<&mut dyn FnMut(Progress)>,
        prepare: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
        version_metadata_ids: &[String],
    ) -> Result<BatchOutcome> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(&cancel.unwrap_or_default());
        let mut capture = ProgressCapture::new(progress);
        let result = {
            let mut emit = |frame: Progress| capture.emit(frame);
            self.run_download_files(
                requests,
                Some(&mut emit),
                prepare,
                cancel,
                version_metadata_ids,
            )
        };
        if result.is_err() {
            // Guarantee a final progress frame even when a batch failed or was
            // cancelled during preparation, so core callers share the C ABI's
            // contract without the ABI layer synthesizing the frame.
            capture.ensure_terminal(ProgressScope::Batch);
        }
        let mut logs: Vec<(u8, String)> = Vec::new();
        {
            let mut metadata = self
                .metadata
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            metadata.flush(&self.config.download_dir, &mut |level, message| {
                logs.push((level, message));
            });
        }
        for (level, message) in logs {
            self.emit_log(level, message);
        }
        result
    }

    fn run_download_files(
        &self,
        requests: &[FileRequest],
        mut progress: Option<&mut dyn FnMut(Progress)>,
        mut prepare: Option<&mut dyn FnMut(Progress)>,
        cancel: CancelHandle,
        version_metadata_ids: &[String],
    ) -> Result<BatchOutcome> {
        self.service_upload_budget();
        let options = self.current_options();
        let fail_fast = options.fail_fast_enabled();
        let metadata_ids =
            merge_version_metadata_ids(&options.version_metadata_ids, version_metadata_ids);
        let verification_enabled =
            options.metadata_verification != crate::config::MetadataVerification::Disabled;
        let check_bytes = verification_enabled && !metadata_ids.is_empty();
        if verification_enabled && metadata_ids.is_empty() {
            self.emit_log(
                1,
                "extra verification is enabled but no version id was given; files are checked against the torrent only",
            );
        }
        let mut files_verified = 0i32;
        let mut files_unverifiable = 0i32;
        let mut verified_nsfids: HashSet<String> = HashSet::new();
        let mut finished_count = 0usize;
        let mut total_count = 0usize;
        let mut prepared: Vec<Option<PreparedFile>> = Vec::with_capacity(requests.len());
        let mut failures_at: Vec<Option<FileFailure>> = vec![None; requests.len()];
        let mut bytes_total = 0i64;
        let prep_started = Instant::now();
        let mut prep_tracker = BatchTracker {
            files_total: requests.len() as i32,
            files_done: 0,
            bytes_total: 0,
            bytes_done: 0,
            started: prep_started,
        };
        let mut last_prep_emit = Instant::now();
        if !requests.is_empty() {
            if let Some(callback) = prepare.as_mut() {
                callback(self.progress_frame(&prep_tracker, None, ProgressScope::Batch, false));
            }
        }
        let mut meta_cache: HashMap<String, Arc<TorrentIndex>> = HashMap::new();
        let observed_generation = self.manifest_generation.load(Ordering::SeqCst);
        let ensure_error = if requests.is_empty() {
            None
        } else {
            self.expand_pending_torrents()?;
            self.ensure_manifest_for_batch(&cancel)?
        };

        for (index, request) in requests.iter().enumerate() {
            if last_prep_emit.elapsed() >= Duration::from_millis(200) {
                prep_tracker.bytes_total = bytes_total;
                prep_tracker.files_done = finished_count as i32;
                if let Some(callback) = prepare.as_mut() {
                    callback(self.progress_frame(&prep_tracker, None, ProgressScope::Batch, false));
                }
                last_prep_emit = Instant::now();
            }
            check_cancel(&cancel)?;
            total_count += 1;
            let input = request.nsfid_or_url.trim();
            let nsfid = match nsfid_from_url_or_id(input) {
                Ok(value) => value,
                Err(error) => {
                    if error.code != ErrorCode::Cancelled {
                        if let Some(item) =
                            self.prepare_arbitrary(input, None, request.target_path.as_deref())?
                        {
                            self.emit_log(
                                1,
                                format!(
                                    "{input} has no manifest entry; downloading it without hash verification"
                                ),
                            );
                            prepared.push(Some(PreparedFile::Arbitrary(item)));
                            continue;
                        }
                    }
                    failures_at[index] = Some(failure_from_error(input, input, &error));
                    finished_count += 1;
                    prepared.push(None);
                    if fail_fast {
                        return Err(error);
                    }
                    continue;
                }
            };
            let row = match self.resolve_batch(
                &nsfid,
                ensure_error.as_ref(),
                observed_generation,
                &cancel,
            ) {
                Ok(row) => row,
                Err(error) => {
                    let manifest_unavailable = ensure_error.as_ref().is_some_and(|refresh| {
                        refresh.code == error.code
                            && refresh.message == error.message
                            && refresh.phase == error.phase
                    });
                    if error.code != ErrorCode::Cancelled
                        && (error.code == ErrorCode::NotFound || manifest_unavailable)
                    {
                        if let Some(item) = self.prepare_arbitrary(
                            input,
                            Some(&nsfid),
                            request.target_path.as_deref(),
                        )? {
                            self.emit_log(
                                1,
                                format!(
                                    "{input} has no declared manifest file; downloading it without hash verification"
                                ),
                            );
                            prepared.push(Some(PreparedFile::Arbitrary(item)));
                            continue;
                        }
                    }
                    failures_at[index] = Some(failure_from_error(input, &nsfid, &error));
                    finished_count += 1;
                    prepared.push(None);
                    if fail_fast {
                        return Err(error);
                    }
                    continue;
                }
            };
            match self.resolve_manifest_file_with_retry(row, &mut meta_cache, &cancel) {
                Ok(ResolvedManifestFile::Direct(resolved)) => {
                    bytes_total = bytes_total.saturating_add(direct_expected_bytes(&resolved));
                    prepared.push(Some(PreparedFile::Direct(resolved)));
                }
                Ok(ResolvedManifestFile::Torrent(resolved)) => {
                    bytes_total = bytes_total.saturating_add(resolved.expected_size);
                    prepared.push(Some(PreparedFile::Torrent(resolved)));
                }
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => {
                    failures_at[index] = Some(failure_from_error(input, &nsfid, &error));
                    finished_count += 1;
                    prepared.push(None);
                    if fail_fast {
                        return Err(error);
                    }
                }
            }
        }

        prep_tracker.bytes_total = bytes_total;
        prep_tracker.files_done = finished_count as i32;
        if !requests.is_empty() {
            if let Some(callback) = prepare.as_mut() {
                callback(self.progress_frame(&prep_tracker, None, ProgressScope::Batch, false));
            }
        }
        drop(meta_cache);
        let mut tracker = BatchTracker {
            files_total: total_count as i32,
            files_done: finished_count as i32,
            bytes_total,
            bytes_done: 0,
            started: prep_started,
        };
        // Torrent-backed files are downloaded in engine-aligned groups of at
        // most `max_parallel_torrents` so a batch keeps several torrents active
        // at once while the poller stays on the caller's thread.
        let mut pending_torrents: Vec<(usize, Option<String>, ResolvedTorrent)> = Vec::new();
        for (index, request) in requests.iter().enumerate() {
            if failures_at[index].is_some() {
                continue;
            }
            if matches!(prepared[index], Some(PreparedFile::Torrent(_))) {
                if let Some(PreparedFile::Torrent(resolved)) = prepared[index].take() {
                    pending_torrents.push((index, request.target_path.clone(), resolved));
                }
            }
        }
        let mut torrent_outcomes: BTreeMap<usize, Result<FileOutcome>> = BTreeMap::new();
        let mut torrent_bytes_needed = 0u64;
        for (_, _, resolved) in &pending_torrents {
            if resolved.expected_size > 0 {
                torrent_bytes_needed =
                    torrent_bytes_needed.saturating_add(resolved.expected_size as u64);
            }
        }
        if torrent_bytes_needed > 0 {
            if let Some(error) = check_free_space(&self.config.download_dir, torrent_bytes_needed) {
                return Err(error);
            }
        }
        let parallel_limit = options
            .effective_max_parallel_torrents()
            .map(|value| value.max(1) as usize)
            .unwrap_or(usize::MAX);
        if !pending_torrents.is_empty() {
            check_cancel(&cancel)?;
            // One group call handles every pending torrent: buckets sharing an
            // info-hash are added once and at most `parallel_limit` torrents
            // run at a time, with a freed slot starting the next bucket
            // immediately (no chunk barrier).
            //
            // With `max_parallel_torrents == 1` the previous chunked layout
            // ran each torrent as a standalone item that kept going after a
            // failure (fail_fast then aborted at the results loop); preserve
            // that observable order for single-slot batches.
            let group_fail_fast = fail_fast && parallel_limit > 1;
            let group = self.download_torrent_group(
                pending_torrents,
                &mut tracker,
                &mut progress,
                &cancel,
                group_fail_fast,
                parallel_limit,
            )?;
            for (index, outcome) in group {
                torrent_outcomes.insert(index, outcome);
            }
        }
        let mut results: Vec<BatchItem> = Vec::with_capacity(requests.len());
        for (index, request) in requests.iter().enumerate() {
            check_cancel(&cancel)?;
            if let Some(error) = failures_at[index].take() {
                let code = ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::InternalError);
                let message = error.message.clone();
                results.push(BatchItem::Failure(error));
                if let Some(callback) = progress.as_deref_mut() {
                    callback(self.progress_frame(
                        &tracker,
                        Some(index),
                        ProgressScope::File,
                        false,
                    ));
                }
                if fail_fast {
                    return Err(Error::new(code, message));
                }
                continue;
            }
            let downloaded = if let Some(outcome) = torrent_outcomes.remove(&index) {
                outcome
            } else {
                let Some(resolved) = prepared[index].take() else {
                    results.push(BatchItem::Failure(failure(
                        &request.nsfid_or_url,
                        &request.nsfid_or_url,
                        ErrorCode::InternalError,
                        ErrorPhase::Unknown,
                        "request was not resolved",
                    )));
                    continue;
                };
                match resolved {
                    PreparedFile::Direct(resolved) => self.download_one(
                        request,
                        resolved,
                        index,
                        &mut tracker,
                        &mut progress,
                        &cancel,
                        true,
                    ),
                    PreparedFile::Torrent(resolved) => self.download_torrent_file(
                        request,
                        resolved,
                        index,
                        &mut tracker,
                        &mut progress,
                        &cancel,
                    ),
                    PreparedFile::Arbitrary(item) => {
                        self.download_arbitrary(item, index, &mut tracker, &mut progress, &cancel)
                    }
                }
            };
            match downloaded {
                Ok(outcome) => {
                    tracker.files_done += 1;
                    // Tier-2 arbitrary URLs have no declared hash and are
                    // never candidates for extra metadata verification.
                    if check_bytes
                        && outcome.torrenthash.is_some()
                        && verified_nsfids.insert(outcome.nsfid.clone())
                    {
                        let orig_url = outcome
                            .orig_url
                            .clone()
                            .unwrap_or_else(|| outcome.nsfid.clone());
                        let path = PathBuf::from(&outcome.local_path);
                        match self.verify_downloaded(
                            &options,
                            &metadata_ids,
                            &orig_url,
                            &path,
                            &cancel,
                            &mut files_verified,
                            &mut files_unverifiable,
                        ) {
                            Ok(None) => results.push(BatchItem::File(outcome)),
                            Ok(Some((log_message, error_message))) => {
                                self.emit_log(1, log_message);
                                let failure = failure(
                                    &request.nsfid_or_url,
                                    &outcome.nsfid,
                                    ErrorCode::IntegrityFailure,
                                    ErrorPhase::Verify,
                                    error_message.clone(),
                                );
                                results.push(BatchItem::Failure(failure));
                                if fail_fast {
                                    return Err(Error::new(
                                        ErrorCode::IntegrityFailure,
                                        error_message,
                                    )
                                    .with_phase(ErrorPhase::Verify)
                                    .with_nsfid(&outcome.nsfid)
                                    .with_url(&orig_url));
                                }
                            }
                            Err(error) => return Err(error),
                        }
                    } else {
                        results.push(BatchItem::File(outcome));
                    }
                }
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => {
                    tracker.files_done += 1;
                    failures_at[index] = Some(failure_from_error(
                        &request.nsfid_or_url,
                        &request.nsfid_or_url,
                        &error,
                    ));
                    results.push(BatchItem::Failure(failures_at[index].take().unwrap()));
                    if let Some(callback) = progress.as_deref_mut() {
                        callback(self.progress_frame(
                            &tracker,
                            Some(index),
                            ProgressScope::File,
                            false,
                        ));
                    }
                    if fail_fast {
                        return Err(error);
                    }
                }
            }
        }

        if let Some(callback) = progress {
            callback(self.progress_frame(&tracker, None, ProgressScope::Batch, true));
        }
        self.emit_log(
            0,
            format!(
                "download batch finished: {} file(s), {} failure(s)",
                tracker.files_done,
                results
                    .iter()
                    .filter(|item| matches!(item, BatchItem::Failure(_)))
                    .count()
            ),
        );
        // Preserve input order: results are pushed in iteration order above.
        Ok(BatchOutcome {
            results,
            files_verified,
            files_unverifiable,
        })
    }

    /// Verifies one downloaded file against Minecraft version metadata.
    ///
    /// Returns `Ok(None)` when the file is accepted (verified, unverifiable or
    /// skipped) and `Ok(Some((log, error)))` when the hash does not match; the
    /// file is removed in that case.
    #[allow(clippy::too_many_arguments)]
    fn verify_downloaded(
        &self,
        options: &Options,
        metadata_ids: &[String],
        orig_url: &str,
        path: &Path,
        cancel: &CancelHandle,
        files_verified: &mut i32,
        files_unverifiable: &mut i32,
    ) -> Result<Option<(String, String)>> {
        let http = self.metadata_http_client();
        let outcome = {
            let mut metadata = self
                .metadata
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            metadata.verify_file(
                options,
                self.store.root(),
                &self.config.download_dir,
                &http,
                metadata_ids,
                orig_url,
                path,
                cancel,
            )?
        };
        match outcome.verdict() {
            VerifyVerdict::Skipped => Ok(None),
            VerifyVerdict::Match => {
                *files_verified += 1;
                Ok(None)
            }
            VerifyVerdict::Unknown => {
                *files_unverifiable += 1;
                Ok(None)
            }
            VerifyVerdict::Mismatch => {
                let _ = fs::remove_file(path);
                let log = format!(
                    "{orig_url} failed extra verification: {} expects SHA-1 {}, the file has {}",
                    outcome.source, outcome.expected, outcome.actual
                );
                let error = format!("{} failed extra verification", path.display());
                Ok(Some((log, error)))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn download_one(
        &self,
        request: &FileRequest,
        resolved: ResolvedDirect,
        index: usize,
        tracker: &mut BatchTracker,
        progress: &mut Option<&mut dyn FnMut(Progress)>,
        cancel: &CancelHandle,
        allow_refresh: bool,
    ) -> Result<FileOutcome> {
        check_cancel(cancel)?;
        let observed_generation = resolved.manifest_generation;
        self.service_upload_budget();
        let destination = self.direct_target_path(&resolved.row, request.target_path.as_deref())?;
        let hash = resolved.row.torrenthash.to_ascii_lowercase();
        let base_bytes = tracker.bytes_done;

        if destination.exists() && resolved.expected_size > 0 {
            if let Ok(meta) = fs::metadata(&destination) {
                let actual = meta.len() as i64;
                if actual != resolved.expected_size {
                    let label = resolved
                        .orig_url
                        .clone()
                        .unwrap_or_else(|| resolved.row.nsfid.clone());
                    self.emit_log(
                        1,
                        format!(
                            "{label} is {actual} bytes on disk but the manifest says {}; fetching it again",
                            resolved.expected_size
                        ),
                    );
                    if let Err(error) = fs::remove_file(&destination) {
                        self.emit_log(
                            1,
                            format!(
                                "cannot remove {} before fetching it again: {error}",
                                destination.display()
                            ),
                        );
                        return Err(Error::new(
                            ErrorCode::StorageFailure,
                            format!(
                                "cannot remove {} before fetching it again: {error}",
                                destination.display()
                            ),
                        )
                        .with_phase(ErrorPhase::Io)
                        .with_nsfid(&resolved.row.nsfid));
                    }
                }
            }
        }

        if destination.exists() {
            if let Ok(actual) = sha256_file(&destination) {
                if actual.eq_ignore_ascii_case(&hash)
                    && (resolved.expected_size < 0
                        || fs::metadata(&destination)
                            .map(|meta| meta.len() as i64 == resolved.expected_size)
                            .unwrap_or(false))
                {
                    let size = fs::metadata(&destination)
                        .map(|meta| meta.len() as i64)
                        .unwrap_or(resolved.expected_size.max(0));
                    if resolved.expected_size > 0 {
                        tracker.advance(tracker.bytes_done.saturating_add(size));
                    }
                    self.record_direct(&hash, size, &destination)?;
                    return Ok(FileOutcome {
                        nsfid: resolved.row.nsfid,
                        local_path: destination.to_string_lossy().into_owned(),
                        orig_url: resolved.orig_url,
                        torrenthash: Some(hash),
                    });
                }
            }
        }

        match resolved.delivery.kind {
            ManifestDeliveryKind::Integrated => {
                let payload = decode_payload(&resolved.delivery)?;
                if resolved.expected_size >= 0 {
                    let size = resolved.expected_size as usize;
                    if payload.len() != size {
                        return Err(Error::new(
                            ErrorCode::IntegrityFailure,
                            format!(
                                "embedded file is {} bytes, expected {}",
                                payload.len(),
                                resolved.expected_size
                            ),
                        )
                        .with_phase(ErrorPhase::Verify)
                        .with_nsfid(&resolved.row.nsfid));
                    }
                }
                let actual = sha256_hex(&payload);
                if !actual.eq_ignore_ascii_case(&hash) {
                    return Err(Error::new(
                        ErrorCode::IntegrityFailure,
                        format!("embedded file hashed to {actual}, expected {hash}"),
                    )
                    .with_phase(ErrorPhase::Verify)
                    .with_nsfid(&resolved.row.nsfid));
                }
                if let Some(error) = check_free_space(&destination, payload.len() as u64) {
                    return Err(error);
                }
                save_atomic(&destination, &payload)?;
                let size = payload.len() as i64;
                self.record_direct(&hash, size, &destination)?;
                tracker.advance(base_bytes.saturating_add(size));
                if let Some(callback) = progress.as_deref_mut() {
                    callback(self.progress_frame(tracker, Some(index), ProgressScope::File, false));
                }
            }
            ManifestDeliveryKind::Url => {
                if resolved.delivery.urls.is_empty() {
                    return Err(Error::new(
                        ErrorCode::NoUsableSource,
                        "direct file delivery has no URL",
                    )
                    .with_phase(ErrorPhase::Http)
                    .with_nsfid(&resolved.row.nsfid));
                }
                let urls = resolved.delivery.urls.clone();
                let expected_size = resolved.expected_size;
                let mut last_error: Option<Error>;
                let mut succeeded: Option<u64> = None;
                let http = self.http_client();
                let tracing = self.diagnostic_sink().is_some();
                {
                    let attempt = 0;
                    let spec = DownloadSpec {
                        max_bytes: None,
                        exact_size: (expected_size >= 0).then_some(expected_size as u64),
                        sha256: Some(hash.clone()),
                    };
                    last_error = None;
                    for (candidate_index, candidate) in urls.iter().enumerate() {
                        check_cancel(cancel)?;
                        let request_id = if tracing {
                            self.diagnostic_next_id.fetch_add(1, Ordering::Relaxed)
                        } else {
                            0
                        };
                        let sanitized_url = if tracing {
                            diagnostic_url(candidate)
                        } else {
                            String::new()
                        };
                        let started = Instant::now();
                        if tracing {
                            let start = serde_json::json!({
                                "request_id": request_id,
                                "url": sanitized_url,
                                "nsfid": resolved.row.nsfid,
                                "torrenthash": hash,
                                "attempt": attempt,
                                "candidate": candidate_index,
                                "role": "direct",
                            });
                            self.emit_diagnostic("http_request_start", start.clone());
                            self.active_http
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .insert(request_id, start);
                        }
                        let received = Cell::new(0u64);
                        let last_done = Cell::new(0u64);
                        let mut callback = progress.as_deref_mut();
                        let trace = |name: &str, mut detail: serde_json::Value| {
                            if tracing {
                                if let Some(object) = detail.as_object_mut() {
                                    object.insert(
                                        "request_id".to_string(),
                                        serde_json::json!(request_id),
                                    );
                                }
                                self.emit_diagnostic(name, detail);
                            }
                        };
                        let http_result = http.download_to_file_traced(
                            candidate,
                            &destination,
                            &spec,
                            cancel,
                            |done, _total| {
                                if tracing {
                                    let previous = last_done.get();
                                    if done >= previous {
                                        received.set(received.get() + (done - previous));
                                    } else {
                                        received.set(received.get() + done);
                                    }
                                    last_done.set(done);
                                }
                                tracker.advance(base_bytes.saturating_add(done as i64));
                                self.service_upload_budget();
                                if let Some(callback) = callback.as_deref_mut() {
                                    callback(self.progress_frame(
                                        tracker,
                                        Some(index),
                                        ProgressScope::File,
                                        false,
                                    ));
                                }
                            },
                            Some(&trace),
                        );
                        if tracing {
                            let error = http_result
                                .as_ref()
                                .err()
                                .map(|error| format!("{}: {}", error.code_name(), error.message));
                            self.emit_diagnostic(
                                "http_request_end",
                                serde_json::json!({
                                    "request_id": request_id,
                                    "url": sanitized_url,
                                    "nsfid": resolved.row.nsfid,
                                    "torrenthash": hash,
                                    "attempt": attempt,
                                    "candidate": candidate_index,
                                    "role": "direct",
                                    "ok": http_result.is_ok(),
                                    "bytes": received.get(),
                                    "file_size": http_result.as_ref().ok(),
                                    "elapsed_ms": started.elapsed().as_millis() as u64,
                                    "error": error,
                                }),
                            );
                            self.active_http
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .remove(&request_id);
                        }
                        match http_result {
                            Ok(size) => {
                                succeeded = Some(size);
                                break;
                            }
                            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                            Err(error) => {
                                last_error = Some(error);
                            }
                        }
                    }
                }
                let Some(size) = succeeded else {
                    let error = last_error.unwrap_or_else(|| {
                        Error::new(
                            ErrorCode::DownloadFailed,
                            "all direct URL candidates failed",
                        )
                        .with_phase(ErrorPhase::Http)
                        .with_nsfid(&resolved.row.nsfid)
                    });
                    // A signed manifest can rotate an expired direct URL. On a
                    // gone/expired status refresh once, re-resolve this nsfid,
                    // and retry only when the refreshed mapping differs.
                    let refreshable =
                        matches!(http_status_from_error(&error), Some(401 | 403 | 404 | 410));
                    if allow_refresh && refreshable {
                        self.refresh_after_gone(observed_generation, cancel)?;
                        if let Some(fresh_row) =
                            self.resolve_row_without_refresh(&resolved.row.nsfid)?
                        {
                            if let Ok(fresh_mapping) = self.file_mapping_for_row(&fresh_row, cancel)
                            {
                                let old_mapping = Self::file_mapping_from_direct(&resolved);
                                if fresh_mapping != old_mapping {
                                    let mut meta_cache = HashMap::new();
                                    match self.resolve_manifest_file_once(
                                        fresh_row,
                                        &fresh_mapping,
                                        &mut meta_cache,
                                        cancel,
                                    )? {
                                        ResolvedManifestFile::Direct(fresh) => {
                                            return self.download_one(
                                                request, fresh, index, tracker, progress, cancel,
                                                false,
                                            );
                                        }
                                        ResolvedManifestFile::Torrent(fresh) => {
                                            return self.download_torrent_file(
                                                request, fresh, index, tracker, progress, cancel,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return Err(error);
                };
                self.record_direct(&hash, size as i64, &destination)?;
                tracker.advance(base_bytes.saturating_add(size as i64));
            }
            ManifestDeliveryKind::Magnetic => {
                let mut meta_cache = HashMap::new();
                let resolved_torrent =
                    self.resolve_torrent(&resolved.row, &mut meta_cache, cancel)?;
                return self.download_torrent_file(
                    request,
                    resolved_torrent,
                    index,
                    tracker,
                    progress,
                    cancel,
                );
            }
        }

        Ok(FileOutcome {
            nsfid: resolved.row.nsfid,
            local_path: destination.to_string_lossy().into_owned(),
            orig_url: resolved.orig_url,
            torrenthash: Some(hash),
        })
    }

    /// Downloads one tier-2 URL with no declared hash or size. No `.part`
    /// resume state is reused, so the bytes come from this exact URL; the
    /// completed destination is replaced only after the transfer succeeds.
    fn download_arbitrary(
        &self,
        item: ArbitraryDownload,
        index: usize,
        tracker: &mut BatchTracker,
        progress: &mut Option<&mut dyn FnMut(Progress)>,
        cancel: &CancelHandle,
    ) -> Result<FileOutcome> {
        check_cancel(cancel)?;
        self.service_upload_budget();
        let base_bytes = tracker.bytes_done;
        crate::http::discard_partial_download(&item.destination)?;
        let http = self.http_client();
        let spec = DownloadSpec {
            max_bytes: None,
            exact_size: None,
            sha256: None,
        };
        let tracing = self.diagnostic_sink().is_some();
        let request_id = if tracing {
            self.diagnostic_next_id.fetch_add(1, Ordering::Relaxed)
        } else {
            0
        };
        let sanitized_url = if tracing {
            diagnostic_url(&item.url)
        } else {
            String::new()
        };
        let started = Instant::now();
        if tracing {
            let start = serde_json::json!({
                "request_id": request_id,
                "url": sanitized_url,
                "nsfid": item.nsfid,
                "torrenthash": null,
                "attempt": 0,
                "candidate": 0,
                "role": "arbitrary",
            });
            self.emit_diagnostic("http_request_start", start.clone());
            self.active_http
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(request_id, start);
        }
        let received = Cell::new(0u64);
        let last_done = Cell::new(0u64);
        let mut callback = progress.as_deref_mut();
        let trace = |name: &str, mut detail: serde_json::Value| {
            if tracing {
                if let Some(object) = detail.as_object_mut() {
                    object.insert("request_id".to_string(), serde_json::json!(request_id));
                }
                self.emit_diagnostic(name, detail);
            }
        };
        let result = http.download_to_file_traced(
            &item.url,
            &item.destination,
            &spec,
            cancel,
            |done, _total| {
                if tracing {
                    let previous = last_done.get();
                    if done >= previous {
                        received.set(received.get() + (done - previous));
                    } else {
                        received.set(received.get() + done);
                    }
                    last_done.set(done);
                }
                tracker.advance(base_bytes.saturating_add(done as i64));
                self.service_upload_budget();
                if let Some(callback) = callback.as_deref_mut() {
                    callback(self.progress_frame(tracker, Some(index), ProgressScope::File, false));
                }
            },
            Some(&trace),
        );
        if tracing {
            let error = result
                .as_ref()
                .err()
                .map(|error| format!("{}: {}", error.code_name(), error.message));
            self.emit_diagnostic(
                "http_request_end",
                serde_json::json!({
                    "request_id": request_id,
                    "url": sanitized_url,
                    "nsfid": item.nsfid,
                    "torrenthash": null,
                    "attempt": 0,
                    "candidate": 0,
                    "role": "arbitrary",
                    "ok": result.is_ok(),
                    "bytes": received.get(),
                    "file_size": result.as_ref().ok(),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "error": error,
                }),
            );
            self.active_http
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&request_id);
        }
        let size = match result {
            Ok(size) => size,
            Err(error) => {
                return Err(error
                    .with_nsfid(item.nsfid.clone())
                    .with_url(item.url.clone()));
            }
        };
        tracker.advance(base_bytes.saturating_add(size as i64));
        Ok(FileOutcome {
            nsfid: item.nsfid,
            local_path: item.destination.to_string_lossy().into_owned(),
            orig_url: Some(item.url),
            torrenthash: None,
        })
    }

    fn download_torrent_file(
        &self,
        request: &FileRequest,
        resolved: ResolvedTorrent,
        index: usize,
        tracker: &mut BatchTracker,
        progress: &mut Option<&mut dyn FnMut(Progress)>,
        cancel: &CancelHandle,
    ) -> Result<FileOutcome> {
        let mut outcomes = self.download_torrent_group(
            vec![(index, request.target_path.clone(), resolved)],
            tracker,
            progress,
            cancel,
            false,
            1,
        )?;
        outcomes
            .pop()
            .map(|(_, outcome)| outcome)
            .unwrap_or_else(|| {
                Err(Error::new(
                    ErrorCode::InternalError,
                    "torrent download produced no outcome",
                ))
            })
    }

    /// Downloads a batch of torrent-backed files, grouping entries that share
    /// an info-hash so one torrent is added once no matter how many of its
    /// files the batch requests, while polling distinct torrents concurrently.
    #[allow(clippy::too_many_arguments)]
    fn download_torrent_group(
        &self,
        works: Vec<(usize, Option<String>, ResolvedTorrent)>,
        tracker: &mut BatchTracker,
        progress: &mut Option<&mut dyn FnMut(Progress)>,
        cancel: &CancelHandle,
        fail_fast: bool,
        max_parallel: usize,
    ) -> Result<Vec<(usize, Result<FileOutcome>)>> {
        struct Entry {
            index: usize,
            nsfid: String,
            orig_url: Option<String>,
            torrenthash: String,
            destination: Option<PathBuf>,
            expected: i64,
            result: Option<Result<FileOutcome>>,
        }
        struct Bucket {
            hash: String,
            first_nsfid: String,
            torrent_file: String,
            /// Set once the torrent was handed to the engine (successfully or
            /// not); unstarted buckets wait for a free parallel slot.
            started: bool,
            id: Option<TorrentId>,
            entries: Vec<Entry>,
            selected: Vec<u32>,
            renames: Vec<(u32, PathBuf)>,
            expected_total: i64,
            pending: usize,
            done_bytes: i64,
            last_emit: Option<Instant>,
            last_activity: Instant,
            /// Last observed `total_done` (bytes done), the progress metric
            /// 0.4 used for stall detection.
            last_done_bytes: u64,
            stall_retried: bool,
            /// Set by `stop_seed` for an in-progress download of this hash.
            stop: Option<Arc<AtomicBool>>,
        }
        let mut buckets: Vec<Bucket> = Vec::new();
        let mut stop_guards: Vec<DownloadStopGuard<'_>> = Vec::new();
        for (index, target_path, resolved) in works {
            check_cancel(cancel)?;
            let hash = resolved.row.torrenthash.to_ascii_lowercase();
            let position = match buckets.iter().position(|bucket| bucket.hash == hash) {
                Some(position) => position,
                None => {
                    let (stop, guard) = self.register_download_stop(&hash);
                    stop_guards.push(guard);
                    buckets.push(Bucket {
                        hash: hash.clone(),
                        first_nsfid: resolved.row.nsfid.clone(),
                        torrent_file: resolved.meta.torrent_file.clone(),
                        started: false,
                        id: None,
                        entries: Vec::new(),
                        selected: Vec::new(),
                        renames: Vec::new(),
                        expected_total: 0,
                        pending: 0,
                        done_bytes: 0,
                        last_emit: None,
                        last_activity: Instant::now(),
                        last_done_bytes: 0,
                        stall_retried: false,
                        stop: Some(stop),
                    });
                    buckets.len() - 1
                }
            };
            let entry_hash = resolved.row.torrenthash.to_ascii_lowercase();
            let prepared = (|| -> Result<PathBuf> {
                let destination = self.torrent_target_path(
                    &resolved.row,
                    &resolved.relative,
                    target_path.as_deref(),
                )?;
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent).map_err(|error| {
                        storage_error("cannot create the torrent download directory", error)
                    })?;
                }
                self.prepare_torrent_target(
                    &destination,
                    resolved.expected_size,
                    &resolved.row.nsfid,
                    &resolved.row.torrenthash,
                )?;
                Ok(destination)
            })();
            let bucket = &mut buckets[position];
            match prepared {
                Ok(destination) => {
                    bucket.selected.push(resolved.file_index);
                    bucket
                        .renames
                        .push((resolved.file_index, destination.clone()));
                    bucket.expected_total = bucket
                        .expected_total
                        .saturating_add(resolved.expected_size.max(0));
                    bucket.pending += 1;
                    bucket.entries.push(Entry {
                        index,
                        nsfid: resolved.row.nsfid,
                        orig_url: resolved.orig_url,
                        torrenthash: entry_hash,
                        destination: Some(destination),
                        expected: resolved.expected_size,
                        result: None,
                    });
                }
                Err(error) => bucket.entries.push(Entry {
                    index,
                    nsfid: resolved.row.nsfid,
                    orig_url: resolved.orig_url,
                    torrenthash: entry_hash,
                    destination: None,
                    expected: resolved.expected_size,
                    result: Some(Err(error)),
                }),
            }
        }
        // Apply the download-time upload block before any payload moves.
        let _ = self.sync_upload_rate();
        let pending_buckets = buckets.iter().filter(|bucket| bucket.pending > 0).count();
        let base_all = tracker.bytes_done;
        let session = self.engine()?;
        let web_seed_mirrors = self.prepared_web_seed_mirrors();
        let current_options = self.current_options();
        let stall_limit = if current_options.stall_timeout_seconds <= 0 {
            None
        } else {
            Some(Duration::from_secs(
                current_options.stall_timeout_seconds as u64,
            ))
        };
        let max_parallel = max_parallel.max(1);
        let remove_all = |buckets: &[Bucket]| {
            for bucket in buckets {
                if let Some(id) = &bucket.id {
                    let _ = session.remove_torrent(id, false);
                }
            }
        };
        let mut aggregate_total = base_all.saturating_add(
            buckets
                .iter()
                .map(|bucket| bucket.done_bytes.max(0))
                .sum::<i64>(),
        );
        loop {
            // Keep at most `max_parallel` torrents in the engine. A slot freed
            // by a finished torrent starts the next pending one immediately
            // instead of waiting for the rest of a chunk (0.4 semantics).
            let mut active = buckets
                .iter()
                .filter(|bucket| bucket.id.is_some() && bucket.pending > 0)
                .count();
            for bucket in buckets.iter_mut() {
                if active >= max_parallel {
                    break;
                }
                if bucket.started || bucket.pending == 0 {
                    continue;
                }
                bucket.started = true;
                let bytes = match fs::read(&bucket.torrent_file) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let failure = Error::new(
                            ErrorCode::StorageFailure,
                            format!(
                                "cannot read cached torrent {}: {error}",
                                bucket.torrent_file
                            ),
                        )
                        .with_phase(ErrorPhase::Engine);
                        for entry in bucket.entries.iter_mut() {
                            if entry.result.is_none() {
                                entry.result =
                                    Some(Err(Error::new(failure.code, failure.message.clone())
                                        .with_phase(failure.phase)
                                        .with_nsfid(&entry.nsfid)));
                            }
                        }
                        bucket.pending = 0;
                        continue;
                    }
                };
                let mut add = AddTorrentOptions::new(&self.config.download_dir);
                add.selected_files = Some(std::mem::take(&mut bucket.selected));
                add.force_recheck = true;
                add.renames = std::mem::take(&mut bucket.renames);
                add.web_seed_mirrors = web_seed_mirrors.clone();
                add.max_connections = torrent_connection_cap_for_batch(
                    pending_buckets,
                    bucket.expected_total,
                    bucket.pending > 0,
                    current_options.effective_max_web_seed_connections(),
                );
                match session.add_torrent(&bytes, &add) {
                    Ok(id) => {
                        bucket.id = Some(id);
                        active += 1;
                    }
                    Err(error) => {
                        let failure = engine_failure(
                            "cannot add torrent to the engine",
                            error,
                            &bucket.first_nsfid,
                        );
                        for entry in bucket.entries.iter_mut() {
                            if entry.result.is_none() {
                                entry.result =
                                    Some(Err(Error::new(failure.code, failure.message.clone())
                                        .with_phase(failure.phase)
                                        .with_nsfid(&entry.nsfid)));
                            }
                        }
                        bucket.pending = 0;
                    }
                }
            }
            let active = buckets
                .iter()
                .filter(|bucket| bucket.id.is_some() && bucket.pending > 0)
                .count();
            if active == 0 {
                break;
            }
            if let Err(error) = check_cancel(cancel) {
                remove_all(&buckets);
                return Err(error);
            }
            if self.is_shut_down() {
                remove_all(&buckets);
                return Err(Error::new(ErrorCode::NotInitialised, "client is shut down"));
            }
            self.service_upload_budget();
            let now = Instant::now();
            let mut fatal: Option<Error> = None;
            for bucket in buckets.iter_mut() {
                if bucket.pending == 0 {
                    continue;
                }
                let Some(id) = bucket.id.clone() else {
                    continue;
                };
                if bucket
                    .stop
                    .as_ref()
                    .map(|flag| flag.load(Ordering::Acquire))
                    .unwrap_or(false)
                {
                    // `stop_seed` was called for this hash while the download
                    // was still running: remove the torrent and report the
                    // item as cancelled rather than failing it.
                    for entry in bucket.entries.iter_mut() {
                        if entry.result.is_none() {
                            entry.result = Some(Err(Error::new(
                                ErrorCode::Cancelled,
                                format!("torrent {} download was stopped", bucket.hash),
                            )
                            .with_phase(ErrorPhase::Engine)
                            .with_nsfid(&entry.nsfid)));
                        }
                    }
                    bucket.pending = 0;
                    let _ = session.remove_torrent(&id, false);
                    bucket.id = None;
                    continue;
                }
                let status = match session.torrent_status(&id) {
                    Ok(status) => status,
                    Err(error) => {
                        let failure = engine_failure(
                            "cannot read torrent status",
                            error,
                            &bucket.first_nsfid,
                        );
                        for entry in bucket.entries.iter_mut() {
                            if entry.result.is_none() {
                                entry.result =
                                    Some(Err(Error::new(failure.code, failure.message.clone())
                                        .with_phase(failure.phase)
                                        .with_nsfid(&entry.nsfid)));
                            }
                        }
                        bucket.pending = 0;
                        let _ = session.remove_torrent(&id, false);
                        bucket.id = None;
                        if fail_fast {
                            fatal = Some(failure);
                            break;
                        }
                        continue;
                    }
                };
                if status.errc != 0 {
                    let failure = torrent_status_failure(status.errc, &bucket.first_nsfid);
                    for entry in bucket.entries.iter_mut() {
                        if entry.result.is_none() {
                            entry.result =
                                Some(Err(Error::new(failure.code, failure.message.clone())
                                    .with_phase(failure.phase)
                                    .with_nsfid(&entry.nsfid)));
                        }
                    }
                    bucket.pending = 0;
                    let _ = session.remove_torrent(&id, false);
                    bucket.id = None;
                    if fail_fast {
                        fatal = Some(failure);
                        break;
                    }
                    continue;
                }
                let wanted_done = status.total_wanted_done.min(status.total_wanted);
                // While libtorrent is still checking files or resume data the
                // torrent is not complete, even if stale flags say otherwise.
                let checking = matches!(
                    status.state,
                    TorrentState::CheckingFiles | TorrentState::CheckingResumeData
                );
                let completed = !checking
                    && (status.is_finished
                        || status.is_seeding
                        || (status.total_wanted > 0 && wanted_done >= status.total_wanted));
                let fraction = if status.total_wanted > 0 {
                    wanted_done as f64 / status.total_wanted as f64
                } else if completed {
                    1.0
                } else {
                    0.0
                };
                let estimated = if completed {
                    bucket.expected_total
                } else if bucket.expected_total > 0 {
                    (bucket.expected_total as f64 * fraction).round() as i64
                } else {
                    0
                };
                let previous = bucket.done_bytes;
                bucket.done_bytes = estimated.max(0);
                aggregate_total = aggregate_total
                    .saturating_sub(previous.max(0))
                    .saturating_add(bucket.done_bytes.max(0));
                let advanced = aggregate_total > tracker.bytes_done;
                if advanced {
                    tracker.advance(aggregate_total);
                }
                if advanced || completed {
                    let due = bucket
                        .last_emit
                        .map(|at| at.elapsed() >= Duration::from_millis(100))
                        .unwrap_or(true);
                    if due || completed {
                        let frame_index = bucket
                            .entries
                            .iter()
                            .find(|entry| entry.result.is_none())
                            .map(|entry| entry.index);
                        if let (Some(index), Some(callback)) =
                            (frame_index, progress.as_deref_mut())
                        {
                            callback(self.progress_frame(
                                tracker,
                                Some(index),
                                ProgressScope::File,
                                false,
                            ));
                        }
                        bucket.last_emit = Some(Instant::now());
                    }
                }
                // 0.4 applied stall detection to every non-completed state
                // (including the checking states) using the byte counter.
                if completed {
                    bucket.last_activity = now;
                    bucket.last_done_bytes = status.total_done;
                } else if status.total_done > bucket.last_done_bytes {
                    bucket.last_done_bytes = status.total_done;
                    bucket.last_activity = now;
                } else if let Some(limit) = stall_limit {
                    if bucket.last_activity.elapsed() >= limit {
                        if !bucket.stall_retried {
                            bucket.stall_retried = true;
                            if let Err(error) = session.force_reannounce(&id) {
                                self.emit_log(
                                    1,
                                    format!(
                                        "cannot reannounce stalled torrent {}: {error}",
                                        bucket.hash
                                    ),
                                );
                            }
                            bucket.last_activity = now;
                            bucket.last_done_bytes = status.total_done;
                        } else {
                            let window = limit.as_secs();
                            let message = if status.num_peers == 0 {
                                format!(
                                    "torrent {}: no progress and no connected peers for {window}s",
                                    bucket.hash
                                )
                            } else {
                                format!(
                                    "torrent {}: no progress for {window}s despite {} connected peer(s)",
                                    bucket.hash, status.num_peers
                                )
                            };
                            let failure = Error::new(ErrorCode::DownloadFailed, message)
                                .with_phase(ErrorPhase::Engine);
                            for entry in bucket.entries.iter_mut() {
                                if entry.result.is_none() {
                                    entry.result = Some(Err(Error::new(
                                        failure.code,
                                        failure.message.clone(),
                                    )
                                    .with_phase(failure.phase)
                                    .with_nsfid(&entry.nsfid)));
                                }
                            }
                            bucket.pending = 0;
                            let _ = session.remove_torrent(&id, false);
                            bucket.id = None;
                            if fail_fast {
                                fatal = Some(failure);
                                break;
                            }
                            continue;
                        }
                    }
                }
                if completed {
                    // Request the cache flush without blocking here. The
                    // per-file size check below observes when libtorrent has
                    // materialized each destination, and the fsync in the
                    // verification pass is the durability barrier.
                    if let Err(error) = session.flush_torrent(&id, Duration::from_secs(0)) {
                        self.emit_log(
                            1,
                            format!(
                                "cannot flush the disk cache of torrent {}: {error}",
                                bucket.hash
                            ),
                        );
                    }
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut pending: Vec<usize> = bucket
                        .entries
                        .iter()
                        .enumerate()
                        .filter(|(_, entry)| entry.result.is_none())
                        .map(|(index, _)| index)
                        .collect();
                    let mut any_error = false;
                    let mut first_error: Option<Error> = None;
                    let mut completed_bytes = 0i64;
                    let mut sync_paths: Vec<PathBuf> = Vec::new();
                    loop {
                        let deadline_reached = Instant::now() >= deadline;
                        let mut waiting = Vec::new();
                        for index in pending {
                            let entry = &mut bucket.entries[index];
                            let Some(destination) = entry.destination.as_ref() else {
                                continue;
                            };
                            let metadata = match fs::metadata(destination) {
                                Ok(metadata) => metadata,
                                Err(_) if !deadline_reached => {
                                    waiting.push(index);
                                    continue;
                                }
                                Err(error) => {
                                    let failure = Error::new(
                                        ErrorCode::StorageFailure,
                                        format!(
                                            "torrent completed without creating {}: {error}",
                                            destination.display()
                                        ),
                                    )
                                    .with_phase(ErrorPhase::Verify)
                                    .with_nsfid(&entry.nsfid);
                                    if first_error.is_none() {
                                        first_error = Some(failure.clone());
                                    }
                                    any_error = true;
                                    entry.result = Some(Err(failure));
                                    bucket.pending -= 1;
                                    continue;
                                }
                            };
                            let size = metadata.len() as i64;
                            let wrong_size = entry.expected >= 0 && size != entry.expected;
                            if wrong_size && !deadline_reached {
                                waiting.push(index);
                                continue;
                            }
                            let outcome = if wrong_size {
                                let failure = Error::new(
                                    ErrorCode::IntegrityFailure,
                                    format!(
                                        "torrent file is {size} bytes, expected {} bytes",
                                        entry.expected
                                    ),
                                )
                                .with_phase(ErrorPhase::Verify)
                                .with_nsfid(&entry.nsfid);
                                if first_error.is_none() {
                                    first_error = Some(failure.clone());
                                }
                                any_error = true;
                                Err(failure)
                            } else {
                                sync_paths.push(destination.clone());
                                completed_bytes = completed_bytes.saturating_add(size.max(0));
                                Ok(FileOutcome {
                                    nsfid: entry.nsfid.clone(),
                                    local_path: destination.to_string_lossy().into_owned(),
                                    orig_url: entry.orig_url.clone(),
                                    torrenthash: Some(entry.torrenthash.clone()),
                                })
                            };
                            entry.result = Some(outcome);
                            bucket.pending -= 1;
                        }
                        if waiting.is_empty() {
                            break;
                        }
                        if Instant::now() >= deadline {
                            pending = waiting;
                            continue;
                        }
                        if let Err(error) = check_cancel(cancel) {
                            sync_files_best_effort(&sync_paths);
                            remove_all(&buckets);
                            return Err(error);
                        }
                        if self.is_shut_down() {
                            sync_files_best_effort(&sync_paths);
                            remove_all(&buckets);
                            return Err(Error::new(
                                ErrorCode::NotInitialised,
                                "client is shut down",
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(25));
                        pending = waiting;
                    }
                    sync_files_best_effort(&sync_paths);
                    let previous = bucket.done_bytes;
                    bucket.done_bytes = completed_bytes;
                    aggregate_total = aggregate_total
                        .saturating_sub(previous.max(0))
                        .saturating_add(bucket.done_bytes.max(0));
                    if aggregate_total > tracker.bytes_done {
                        tracker.advance(aggregate_total);
                    }
                    if let Some(callback) = progress.as_deref_mut() {
                        callback(self.progress_frame(tracker, None, ProgressScope::Batch, false));
                    }
                    let _ = session.remove_torrent(&id, false);
                    bucket.id = None;
                    if fail_fast && any_error {
                        fatal = first_error;
                        break;
                    }
                }
            }
            if let Some(failure) = fatal {
                remove_all(&buckets);
                return Err(failure);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let mut outcomes = Vec::new();
        for bucket in buckets {
            if let Some(id) = &bucket.id {
                let _ = session.remove_torrent(id, false);
            }
            for entry in bucket.entries {
                let outcome = entry.result.unwrap_or_else(|| {
                    Err(
                        Error::new(ErrorCode::InternalError, "torrent download did not finish")
                            .with_nsfid(&entry.nsfid),
                    )
                });
                outcomes.push((entry.index, outcome));
            }
        }
        Ok(outcomes)
    }

    /// Fetches files by URL or identifier.
    pub fn fetch_files(
        &self,
        urls: &[String],
        progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<BatchOutcome> {
        self.fetch_files_with_ids(urls, progress, cancel, &[])
    }

    /// Like [`Client::fetch_files`], adding per-call Minecraft version ids
    /// whose metadata is used to verify the downloaded files.
    pub fn fetch_files_with_ids(
        &self,
        urls: &[String],
        progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
        version_metadata_ids: &[String],
    ) -> Result<BatchOutcome> {
        let requests: Vec<FileRequest> = urls
            .iter()
            .map(|url| FileRequest {
                nsfid_or_url: url.clone(),
                target_path: None,
            })
            .collect();
        self.download_files_with_ids(&requests, progress, cancel, version_metadata_ids)
    }

    /// Like [`Client::fetch_files`], with a separate preparation callback.
    pub fn fetch_files_with_prepare_progress(
        &self,
        urls: &[String],
        progress: Option<&mut dyn FnMut(Progress)>,
        prepare: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<BatchOutcome> {
        let requests: Vec<FileRequest> = urls
            .iter()
            .map(|url| FileRequest {
                nsfid_or_url: url.clone(),
                target_path: None,
            })
            .collect();
        self.download_files_with_prepare_progress(&requests, progress, prepare, cancel)
    }

    /// Resolves where one file lives without fetching its bytes.
    fn obtain_local_path(
        &self,
        input: &str,
        target: Option<&str>,
        cancel: &CancelHandle,
    ) -> Result<FileOutcome> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(cancel);
        let cancel = &cancel;
        check_cancel(cancel)?;
        let nsfid = nsfid_from_url_or_id(input)?;
        let row = self.resolve(&nsfid, cancel)?;
        self.obtain_local_path_for_row(row, target, cancel)
    }

    fn obtain_local_path_for_row(
        &self,
        row: NsciRow,
        target: Option<&str>,
        cancel: &CancelHandle,
    ) -> Result<FileOutcome> {
        let orig_url = row
            .orig_url
            .clone()
            .or_else(|| orig_url_from_url_nsfid(&row.nsfid));
        let mut target_row = row;
        if target_row.orig_url.is_none() {
            target_row.orig_url = orig_url.clone();
        }
        let mut meta_cache = HashMap::new();
        match self.resolve_manifest_file_with_retry(target_row, &mut meta_cache, cancel)? {
            ResolvedManifestFile::Direct(resolved) => {
                let path = self.direct_target_path(&resolved.row, target)?;
                Ok(FileOutcome {
                    nsfid: resolved.row.nsfid,
                    local_path: path.to_string_lossy().into_owned(),
                    orig_url: resolved.orig_url.or(orig_url),
                    torrenthash: Some(resolved.row.torrenthash),
                })
            }
            ResolvedManifestFile::Torrent(resolved) => {
                let path = self.torrent_target_path(&resolved.row, &resolved.relative, target)?;
                Ok(FileOutcome {
                    nsfid: resolved.row.nsfid,
                    local_path: path.to_string_lossy().into_owned(),
                    orig_url: resolved.orig_url.or(orig_url),
                    torrenthash: Some(resolved.meta.torrenthash.clone()),
                })
            }
        }
    }

    /// Returns the local path for one file without fetching its bytes.
    pub fn get_file(&self, nsfid_or_url: &str) -> Result<String> {
        self.get_file_with_target_cancel(nsfid_or_url, None, &CancelHandle::new())
    }

    pub fn get_file_with_target(&self, nsfid_or_url: &str, target: &str) -> Result<String> {
        self.get_file_with_target_cancel(nsfid_or_url, Some(target), &CancelHandle::new())
    }

    pub fn get_file_with_cancel(
        &self,
        nsfid_or_url: &str,
        cancel: &CancelHandle,
    ) -> Result<String> {
        self.get_file_with_target_cancel(nsfid_or_url, None, cancel)
    }

    pub fn get_file_with_target_and_cancel(
        &self,
        nsfid_or_url: &str,
        target: &str,
        cancel: &CancelHandle,
    ) -> Result<String> {
        self.get_file_with_target_cancel(nsfid_or_url, Some(target), cancel)
    }

    fn get_file_with_target_cancel(
        &self,
        nsfid_or_url: &str,
        target: Option<&str>,
        cancel: &CancelHandle,
    ) -> Result<String> {
        self.obtain_local_path(nsfid_or_url, target, cancel)
            .map(|outcome| outcome.local_path)
    }

    /// Resolves the local paths of a batch of files without fetching bytes.
    pub fn get_files(&self, inputs: &[String]) -> Result<BatchOutcome> {
        self.get_files_with_cancel(inputs, &CancelHandle::new())
    }

    pub fn get_files_with_cancel(
        &self,
        inputs: &[String],
        cancel: &CancelHandle,
    ) -> Result<BatchOutcome> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(cancel);
        let cancel = &cancel;
        let observed_generation = self.manifest_generation.load(Ordering::SeqCst);
        let ensure_error = if inputs.is_empty() {
            None
        } else {
            self.expand_pending_torrents()?;
            self.ensure_manifest_for_batch(cancel)?
        };
        let mut results = Vec::with_capacity(inputs.len());
        for input in inputs {
            check_cancel(cancel)?;
            let key = nsfid_from_url_or_id(input).unwrap_or_else(|_| input.clone());
            let outcome = (|| -> Result<FileOutcome> {
                let nsfid = nsfid_from_url_or_id(input)?;
                let row =
                    self.resolve_batch(&nsfid, ensure_error.as_ref(), observed_generation, cancel)?;
                self.obtain_local_path_for_row(row, None, cancel)
            })();
            match outcome {
                Ok(outcome) => results.push(BatchItem::File(outcome)),
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => {
                    self.emit_log(1, format!("cannot resolve {input}: {}", error.message));
                    results.push(BatchItem::Failure(failure_from_error(input, &key, &error)));
                }
            }
        }
        Ok(BatchOutcome {
            results,
            files_verified: 0,
            files_unverifiable: 0,
        })
    }

    fn engine(&self) -> Result<Arc<Session>> {
        if self.is_shut_down() {
            return Err(Error::new(ErrorCode::NotInitialised, "client is shut down"));
        }
        let mut guard = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = guard.as_ref() {
            return Ok(Arc::clone(session));
        }
        // Re-check under the engine lock: shutdown may have flipped the flag
        // while we were waiting for a previous session operation.
        if self.is_shut_down() {
            return Err(Error::new(ErrorCode::NotInitialised, "client is shut down"));
        }
        let options = self.current_options();
        let tls_ca_bundle = prepare_extra_root_bundle(
            &options.tls.extra_root_certificates,
            &self.session_state_dir(),
        )?;
        let config = SessionConfig {
            download_dir: self.config.download_dir.clone(),
            state_dir: Some(self.session_state_dir()),
            user_agent: Some(options.effective_user_agent()),
            extra_trackers: options.extra_trackers.clone(),
            listen_port_start: options.listen_port_start.max(0) as u16,
            listen_port_end: options.listen_port_end.max(0) as u16,
            enable_dht: options.dht_enabled(),
            enable_lsd: options.lsd_enabled(),
            upload_rate_limit: self.effective_upload_rate(),
            upload_blocked: self.upload_blocked(),
            download_rate_limit: options.download_rate_limit.max(0) as u64,
            enable_peers: options.enable_peers,
            enable_web_seeds: options.enable_web_seeds,
            enable_trackers: options.enable_trackers,
            source_filter: match options.source_filter {
                crate::config::SourceFilter::Both => 0,
                crate::config::SourceFilter::MirrorOnly => 1,
                crate::config::SourceFilter::OriginOnly => 2,
            },
            nat_traversal: match options.effective_nat_traversal() {
                crate::config::NatTraversal::Off => nodestone_engine::NatTraversal::Off,
                crate::config::NatTraversal::Auto => nodestone_engine::NatTraversal::Auto,
                crate::config::NatTraversal::Upnp => nodestone_engine::NatTraversal::Upnp,
                crate::config::NatTraversal::Natpmp => nodestone_engine::NatTraversal::Natpmp,
            },
            max_web_seed_connections: options.effective_max_web_seed_connections(),
            web_seed_stall_timeout_seconds: options.web_seed_stall_timeout_seconds,
            web_seed_stall_rate_bytes: options.web_seed_stall_rate_bytes,
            web_seed_dwell_seconds: options.web_seed_dwell_seconds,
            web_seed_stall_limit: options.web_seed_stall_limit,
            proxy_mode: match options.proxy.mode {
                crate::config::ProxyMode::Auto => nodestone_engine::ProxyMode::Auto,
                crate::config::ProxyMode::Disabled => nodestone_engine::ProxyMode::Disabled,
                crate::config::ProxyMode::Explicit => nodestone_engine::ProxyMode::Explicit,
            },
            proxy_url: options.proxy.url.clone(),
            no_proxy: options.proxy.no_proxy.clone(),
            tls_ca_bundle,
        };
        let session = Session::new(&config)
            .map_err(|error| Error::new(ErrorCode::InternalError, error.to_string()))?;
        let mut settings = runtime_settings_for(&options);
        settings.upload_blocked = self.upload_blocked();
        session.apply_settings(&settings).map_err(|error| {
            Error::new(
                ErrorCode::InternalError,
                format!("cannot apply the session settings: {error}"),
            )
        })?;
        if self.engine_diagnostics.load(Ordering::SeqCst) {
            session
                .set_diagnostics_enabled(true)
                .map_err(|error| Error::new(ErrorCode::InternalError, error.to_string()))?;
        }
        let session = Arc::new(session);
        *guard = Some(Arc::clone(&session));
        Ok(session)
    }

    fn session_state_dir(&self) -> PathBuf {
        self.current_options()
            .session_state_path
            .clone()
            .unwrap_or_else(|| {
                self.config
                    .cache_dir
                    .join(crate::store::STATE_DIR_NAME)
                    .join("session")
            })
    }

    fn torrent_entry(&self, torrenthash: &str) -> Option<ManifestDelivery> {
        let registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for state in &registry.providers {
            let Some(manifest) = state.manifest.as_ref() else {
                continue;
            };
            if let Some(entry) = manifest.torrents.get(torrenthash) {
                return Some(entry.delivery.clone());
            }
        }
        None
    }

    fn torrent_meta_from_parsed(
        &self,
        parsed: &ParsedTorrent,
        torrent_file: &Path,
        delivery_kind: PublicDeliveryKind,
        from_cache: bool,
    ) -> TorrentMeta {
        let mut files = Vec::with_capacity(parsed.files.len());
        let mut real_file_count = 0;
        for file in &parsed.files {
            if !file.pad_file {
                real_file_count += 1;
            }
            files.push(TorrentFile {
                index: file.index as i32,
                size: file.size as i64,
                pad_file: file.pad_file,
                rel_path: file.rel_path.clone(),
                orig_url: file.orig_urls.first().cloned(),
                nsfid: file.nsfids.first().cloned(),
            });
        }
        TorrentMeta {
            torrenthash: parsed.torrenthash.clone(),
            name: parsed.name.clone(),
            torrent_file: torrent_file.to_string_lossy().into_owned(),
            delivery_kind,
            file_count: parsed.files.len() as i32,
            real_file_count,
            total_size: parsed.total_size as i64,
            from_cache,
            files,
        }
    }

    fn expand_torrent_rows(&self, parsed: &ParsedTorrent) -> Vec<NsciRow> {
        let mut rows = Vec::new();
        for file in &parsed.files {
            if file.pad_file {
                continue;
            }
            for (index, nsfid) in file.nsfids.iter().enumerate() {
                let orig_url = file.orig_urls.get(index).cloned().unwrap_or_default();
                rows.push(NsciRow {
                    nsfid: nsfid.clone(),
                    torrenthash: parsed.torrenthash.clone(),
                    rel_path: Some(file.rel_path.clone()),
                    orig_url: Some(orig_url),
                });
            }
        }
        rows
    }

    fn materialize_torrent(
        &self,
        torrenthash: &str,
        delivery: &ManifestDelivery,
        cancel: &CancelHandle,
    ) -> Result<(ParsedTorrent, PathBuf, PublicDeliveryKind, bool)> {
        let path = self.store.torrent_path(torrenthash);
        if self.store.is_expanded(torrenthash)? {
            if let Ok(bytes) = fs::read(&path) {
                let parsed = parse_torrent_v2(&bytes)?;
                if parsed.torrenthash.eq_ignore_ascii_case(torrenthash) {
                    return Ok((parsed, path, PublicDeliveryKind::Other, true));
                }
            }
        }

        let (bytes, kind) = match delivery.kind {
            ManifestDeliveryKind::Integrated => {
                if delivery.integrated_type == "raw_file" {
                    return Err(Error::new(
                        ErrorCode::TorrentUnavailable,
                        "target is a direct raw file, not a torrent",
                    ));
                }
                (delivery.payload.clone(), PublicDeliveryKind::Integrated)
            }
            ManifestDeliveryKind::Url => {
                let mut last_error = None;
                let mut fetched = None;
                let http = self.http_client();
                let max_torrent = effective_torrent_limit(&self.current_options());
                for url in &delivery.urls {
                    check_cancel(cancel)?;
                    match http.get(url, max_torrent, cancel) {
                        Ok(bytes) => {
                            fetched = Some(bytes);
                            break;
                        }
                        Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                        Err(error) => last_error = Some(error),
                    }
                }
                match fetched {
                    Some(bytes) => (bytes, PublicDeliveryKind::Url),
                    None => {
                        return Err(last_error.unwrap_or_else(|| {
                            Error::new(
                                ErrorCode::NoUsableSource,
                                "torrent URL delivery has no source",
                            )
                        }))
                    }
                }
            }
            ManifestDeliveryKind::Magnetic => {
                let bytes = self.fetch_magnet_metadata(&delivery.magnet, cancel)?;
                (bytes, PublicDeliveryKind::Magnetic)
            }
        };
        let parsed = parse_torrent_v2(&bytes)?;
        if !parsed.torrenthash.eq_ignore_ascii_case(torrenthash) {
            return Err(Error::new(
                ErrorCode::IntegrityFailure,
                format!(
                    "torrent hashes to {}, expected {torrenthash}",
                    parsed.torrenthash
                ),
            ));
        }
        save_atomic(&path, &bytes)?;
        let rows = self.expand_torrent_rows(&parsed);
        self.store.record_expansion(torrenthash, &rows)?;
        Ok((parsed, path, kind, false))
    }

    fn fetch_magnet_metadata(&self, magnet: &str, cancel: &CancelHandle) -> Result<Vec<u8>> {
        let magnet = magnet.trim();
        if magnet.is_empty() {
            return Err(Error::new(
                ErrorCode::TorrentUnavailable,
                "magnet link is empty",
            ));
        }
        let state_dir = self.session_state_dir();
        fs::create_dir_all(&state_dir)
            .map_err(|error| storage_error("cannot create the session state directory", error))?;
        let session = self.engine()?;
        let options = MagnetOptions::new(&state_dir);
        let id = session
            .add_magnet(magnet, &options)
            .map_err(|error| magnet_failure("cannot add magnet to the engine", error))?;
        let timeout_seconds = {
            let value = self.current_options().request_timeout_seconds;
            if value > 0 {
                value as u64
            } else {
                60
            }
        };
        let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
        let result = (|| -> Result<Vec<u8>> {
            loop {
                check_cancel(cancel)?;
                let status = session
                    .torrent_status(&id)
                    .map_err(|error| magnet_failure("cannot read magnet metadata status", error))?;
                if status.errc != 0 {
                    return Err(Error::new(
                        ErrorCode::TorrentUnavailable,
                        format!(
                            "libtorrent reported torrent error {} while fetching magnet metadata",
                            status.errc
                        ),
                    )
                    .with_phase(ErrorPhase::Engine));
                }
                if status.has_metadata {
                    return session
                        .torrent_metadata(&id)
                        .map_err(|error| magnet_failure("cannot export torrent metadata", error));
                }
                if Instant::now() >= deadline {
                    return Err(Error::new(
                        ErrorCode::TorrentUnavailable,
                        format!(
                            "timed out waiting for torrent metadata from the swarm after {timeout_seconds}s"
                        ),
                    )
                    .with_phase(ErrorPhase::Engine));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })();
        let _ = session.remove_torrent(&id, false);
        result
    }

    fn get_torrent_internal(
        &self,
        torrenthash: &str,
        target: &str,
        row_hint: Option<&NsciRow>,
        cancel: &CancelHandle,
    ) -> Result<PublicDelivery> {
        let _operation = self.begin_operation();
        let cancel = self.with_shutdown_cancel(cancel);
        let cancel = &cancel;
        if torrenthash.len() != 64 || !torrenthash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "a Target Hash is 64 hex characters",
            ));
        }
        let hash = torrenthash.to_ascii_lowercase();
        let mut direct = self.direct_source(&hash, None);
        let mut entry = self.torrent_entry(&hash);
        if direct.is_none() && entry.is_none() && !self.store.is_expanded(&hash)? {
            self.ensure_manifest_fresh(cancel)?;
            direct = self.direct_source(&hash, None);
            entry = self.torrent_entry(&hash);
        }
        if let Some((delivery, expected_size)) = direct {
            let orig_url = row_hint
                .and_then(|row| row.orig_url.clone())
                .or_else(|| delivery.urls.first().cloned());
            let nsfid = row_hint
                .map(|row| row.nsfid.clone())
                .or_else(|| orig_url.as_deref().and_then(|url| nsfid_from_url(url).ok()))
                .unwrap_or_else(|| format!("sha256:{hash}"));
            let row = NsciRow {
                nsfid: nsfid.clone(),
                torrenthash: hash.clone(),
                rel_path: row_hint.and_then(|row| row.rel_path.clone()),
                orig_url: orig_url.clone(),
            };
            let request = FileRequest {
                nsfid_or_url: nsfid.clone(),
                target_path: (!target.trim().is_empty()).then(|| target.to_string()),
            };
            let resolved = ResolvedDirect {
                row: row.clone(),
                delivery: delivery.clone(),
                expected_size,
                orig_url: orig_url.clone(),
                manifest_generation: self.manifest_generation.load(Ordering::SeqCst),
            };
            let mut tracker = BatchTracker {
                files_total: 1,
                files_done: 0,
                bytes_total: expected_size.max(0),
                bytes_done: 0,
                started: Instant::now(),
            };
            let mut no_progress: Option<&mut dyn FnMut(Progress)> = None;
            let outcome = self.download_one(
                &request,
                resolved,
                0,
                &mut tracker,
                &mut no_progress,
                cancel,
                true,
            )?;
            let size = fs::metadata(&outcome.local_path)
                .map(|meta| meta.len() as i64)
                .unwrap_or(expected_size.max(0));
            let name = Path::new(&outcome.local_path)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("download.bin")
                .to_string();
            let meta = TorrentMeta {
                torrenthash: hash,
                name,
                torrent_file: String::new(),
                delivery_kind: PublicDeliveryKind::RawFile,
                file_count: 1,
                real_file_count: 1,
                total_size: size,
                from_cache: false,
                files: vec![TorrentFile {
                    index: 0,
                    size,
                    pad_file: false,
                    rel_path: String::new(),
                    orig_url,
                    nsfid: Some(nsfid),
                }],
            };
            return Ok(PublicDelivery {
                meta,
                local_path: Some(outcome.local_path),
            });
        }
        let (parsed, path, kind, from_cache) = match entry {
            Some(delivery) => {
                if delivery.kind == ManifestDeliveryKind::Integrated
                    && delivery.integrated_type == "raw_file"
                {
                    return Err(Error::new(
                        ErrorCode::TorrentUnavailable,
                        "target is a direct raw file, not a torrent",
                    ));
                }
                self.materialize_torrent(&hash, &delivery, cancel)?
            }
            None if self.store.is_expanded(&hash)? => {
                let path = self.store.torrent_path(&hash);
                let bytes = fs::read(&path).map_err(|error| {
                    Error::new(
                        ErrorCode::StorageFailure,
                        format!("cannot read cached torrent {}: {error}", path.display()),
                    )
                })?;
                let parsed = parse_torrent_v2(&bytes)?;
                (parsed, path, PublicDeliveryKind::Other, true)
            }
            None => {
                return Err(Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!("torrent {hash} is not published by any registered provider"),
                ))
            }
        };
        let meta = self.torrent_meta_from_parsed(&parsed, &path, kind, from_cache);
        Ok(PublicDelivery {
            meta,
            local_path: None,
        })
    }

    pub fn get_torrent(&self, torrenthash: &str) -> Result<PublicDelivery> {
        self.get_torrent_with_cancel(torrenthash, &CancelHandle::new())
    }

    pub fn get_torrent_with_cancel(
        &self,
        torrenthash: &str,
        cancel: &CancelHandle,
    ) -> Result<PublicDelivery> {
        self.require_running()?;
        self.get_torrent_internal(torrenthash, "", None, cancel)
    }

    pub fn get_torrent_with_target(
        &self,
        torrenthash: &str,
        target: &str,
    ) -> Result<PublicDelivery> {
        self.get_torrent_with_target_and_cancel(torrenthash, target, &CancelHandle::new())
    }

    pub fn get_torrent_with_target_and_cancel(
        &self,
        torrenthash: &str,
        target: &str,
        cancel: &CancelHandle,
    ) -> Result<PublicDelivery> {
        self.require_running()?;
        self.get_torrent_internal(torrenthash, target, None, cancel)
    }

    pub fn get_torrent_for_url(&self, orig_url: &str) -> Result<PublicDelivery> {
        self.get_torrent_for_url_with_cancel(orig_url, &CancelHandle::new())
    }

    pub fn get_torrent_for_url_with_cancel(
        &self,
        orig_url: &str,
        cancel: &CancelHandle,
    ) -> Result<PublicDelivery> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(cancel);
        let cancel = &cancel;
        let nsfid = nsfid_from_url(orig_url)?;
        let row = self.resolve(&nsfid, cancel)?;
        self.get_torrent_internal(&row.torrenthash, "", Some(&row), cancel)
    }

    pub fn seed_status(&self) -> Result<Vec<SeedStatus>> {
        let _operation = self.begin_operation();
        self.require_running()?;
        self.service_upload_budget();
        let entries: Vec<(String, TorrentId)> = {
            let seeds = self
                .seeds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            seeds
                .iter()
                .map(|(hash, entry)| (hash.clone(), entry.id.clone()))
                .collect()
        };
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let session = self.engine()?;
        let stall_limit = seed_stall_limit(&self.current_options());
        let mut output = Vec::with_capacity(entries.len());
        for (hash, id) in entries {
            let status = session
                .torrent_status(&id)
                .map_err(|error| engine_failure("cannot read seed status", error, &hash))?;
            let (name, state) = {
                let mut seeds = self
                    .seeds
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(entry) = seeds.get_mut(&hash) else {
                    continue;
                };
                self.sample_seed_upload(entry, &status);
                let state = classify_seed_state(entry, &status, stall_limit);
                (entry.name.clone(), state)
            };
            output.push(seed_status_from_engine(hash, name, state, &status));
        }
        Ok(output)
    }

    /// Snapshot one seeded torrent. Convenience helper for callers that
    /// track a specific hash and want one `SeedStatus`.
    pub fn seed_status_for(&self, torrenthash: &str) -> Result<SeedStatus> {
        let hash = torrenthash.trim().to_ascii_lowercase();
        self.seed_status()?
            .into_iter()
            .find(|status| status.torrenthash == hash)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!("torrent is not being seeded: {hash}"),
                )
            })
    }

    fn seed_targets(
        &self,
        parsed: &ParsedTorrent,
        save_path: Option<&str>,
        content_path: Option<&str>,
    ) -> Result<(PathBuf, Vec<(u32, PathBuf)>)> {
        let real: Vec<_> = parsed.files.iter().filter(|file| !file.pad_file).collect();
        if real.is_empty() {
            return Err(Error::new(
                ErrorCode::TorrentInvalid,
                "torrent has no files to seed",
            ));
        }
        let single_file =
            real.len() == 1 && (real[0].rel_path.is_empty() || !real[0].rel_path.contains('/'));
        let explicit_content = content_path
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let mut renames = Vec::with_capacity(real.len());
        if let Some(content) = explicit_content {
            let content = absolute_path(Path::new(content))?;
            if single_file {
                renames.push((real[0].index as u32, content.clone()));
                let parent = content
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                return Ok((parent, renames));
            }
            for file in &real {
                let relative = if file.rel_path.is_empty() {
                    parsed.name.as_str()
                } else {
                    file.rel_path.as_str()
                };
                let target = safe_join(&content, relative).ok_or_else(|| {
                    Error::new(
                        ErrorCode::InvalidArgument,
                        format!("unsafe torrent path '{relative}'"),
                    )
                })?;
                renames.push((file.index as u32, target));
            }
            let parent = content
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            return Ok((parent, renames));
        }

        let save_path = match save_path.map(str::trim).filter(|value| !value.is_empty()) {
            Some(value) => absolute_path(Path::new(value))?,
            None => absolute_path(&self.config.download_dir)?,
        };
        for file in &real {
            let relative = if file.rel_path.is_empty() {
                parsed.name.as_str()
            } else {
                file.rel_path.as_str()
            };
            let target = safe_join(&save_path, relative).ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidArgument,
                    format!("unsafe torrent path '{relative}'"),
                )
            })?;
            renames.push((file.index as u32, target));
        }
        Ok((save_path, renames))
    }

    fn sample_seed_upload(&self, entry: &mut SeedEntry, status: &TorrentStatus) {
        let progressed = status.total_wanted_done > entry.last_wanted_done
            || status.total_upload > entry.last_uploaded
            || status.total_download > entry.last_downloaded;
        if progressed {
            entry.last_activity = Instant::now();
            entry.last_wanted_done = status.total_wanted_done;
            entry.last_uploaded = status.total_upload;
            entry.last_downloaded = status.total_download;
        }
    }

    /// Samples all torrent uploads (downloads and seeds) against the daily
    /// allowance, then re-probes network cost and re-applies the budget.
    ///
    /// Called from every download progress tick as well as seed status and
    /// service ticks; without the download-side calls the quota could not
    /// react while a download was uploading. Each active torrent has its own
    /// watermark: a session-wide total decreases when a torrent is removed,
    /// which would lose already-billed quota. The watermark lock covers the
    /// snapshot and update so two concurrent samples cannot apply an older
    /// per-torrent count after a newer one.
    fn service_upload_budget(&self) {
        let _ = self.refresh_network_cost();
        let session = {
            let engine = self
                .engine
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            engine.clone()
        };
        let Some(session) = session else { return };
        let uploads = match session.torrent_uploads() {
            Ok(uploads) => uploads,
            Err(_) => {
                let _ = self.sync_upload_rate();
                return;
            }
        };
        let delta = {
            let mut watermarks = self
                .upload_watermarks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            accumulate_torrent_uploads(&mut watermarks, &uploads)
        };
        if delta > 0 {
            let day = utc_day_now();
            let _ = self.store.add_uploaded_bytes(day, delta);
        }
        // Always reconcile so a UTC day rollover or the end of a metered
        // download is observed even without a later upload delta.
        let _ = self.sync_upload_rate();
    }

    pub fn seed_torrent(&self, path: &str, content_path: Option<&str>) -> Result<String> {
        self.seed_torrent_impl(path, None, content_path, false)
    }

    /// Seeds one torrent with an explicit save path or content path. A
    /// `content_path` takes precedence over `save_path`; when neither is given
    /// the call is rejected, matching the original SDK contract.
    pub fn seed_torrent_with_save_path(
        &self,
        path: &str,
        save_path: Option<&str>,
        content_path: Option<&str>,
    ) -> Result<String> {
        self.seed_torrent_impl(path, save_path, content_path, true)
    }

    fn seed_torrent_impl(
        &self,
        path: &str,
        save_path: Option<&str>,
        content_path: Option<&str>,
        require_target: bool,
    ) -> Result<String> {
        let _operation = self.begin_operation();
        self.require_running()?;
        self.admit_seed()?;
        let path = path.trim();
        if path.is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "torrent_file must not be empty",
            ));
        }
        let mut torrent_path = PathBuf::from(path);
        if !torrent_path.is_file() {
            let lower = path.to_ascii_lowercase();
            if lower.len() == 64 && lower.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                let cached = self.store.torrent_path(&lower);
                if cached.is_file() {
                    torrent_path = cached;
                }
            }
        }
        if !torrent_path.is_file() {
            return Err(Error::new(
                ErrorCode::TorrentUnavailable,
                format!("torrent file not found: {}", torrent_path.display()),
            ));
        }
        let bytes = fs::read(&torrent_path).map_err(|error| {
            Error::new(
                ErrorCode::StorageFailure,
                format!("cannot read torrent {}: {error}", torrent_path.display()),
            )
            .with_phase(ErrorPhase::Io)
        })?;
        let parsed = parse_torrent_v2(&bytes)?;
        let hash = parsed.torrenthash.to_ascii_lowercase();
        if self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&hash)
        {
            return Ok(hash);
        }
        // Legacy order: the torrent file is checked/parsed before the
        // save_path/content_path contract is enforced, so a missing torrent
        // reports TorrentUnavailable (or TorrentInvalid) instead of a target
        // argument error.
        let save = save_path.map(str::trim).filter(|value| !value.is_empty());
        let content = content_path
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if require_target && save.is_none() && content.is_none() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "seeding needs either a save_path or a content_path",
            ));
        }
        let session = self.engine()?;
        let (save_path, renames) = self.seed_targets(&parsed, save_path, content_path)?;
        fs::create_dir_all(&save_path)
            .map_err(|error| storage_error("cannot create the seeding directory", error))?;
        let state_dir = self.session_state_dir();
        let fingerprint = seed_fingerprint_for(&parsed, &renames, None);
        let resume = fingerprint
            .as_ref()
            .and_then(|expected| load_seed_resume(&state_dir, &hash, expected));
        if fingerprint.is_none() {
            discard_seed_resume(&state_dir, &hash);
        }
        let mut options = AddTorrentOptions::new(&save_path);
        options.renames = renames;
        options.force_recheck = resume.is_none();
        options.resume_data = resume;
        options.web_seed_mirrors = self.prepared_web_seed_mirrors();
        let id = match session.add_torrent(&bytes, &options) {
            Ok(id) => id,
            Err(EngineError::ResumeInvalid(_)) if options.resume_data.is_some() => {
                // The fingerprint passed, but libtorrent could not parse the
                // saved resume blob. Drop both files and retry with a full
                // recheck instead of failing seeding permanently.
                discard_seed_resume(&state_dir, &hash);
                options.resume_data = None;
                options.force_recheck = true;
                session.add_torrent(&bytes, &options).map_err(|error| {
                    engine_failure("cannot add torrent for seeding", error, &hash)
                })?
            }
            Err(error) => {
                return Err(engine_failure(
                    "cannot add torrent for seeding",
                    error,
                    &hash,
                ));
            }
        };
        if let Some(expected) = &fingerprint {
            if let Err(error) = write_seed_fingerprint(&state_dir, expected) {
                self.emit_log(
                    1,
                    format!("cannot write the seeding fingerprint: {}", error.message),
                );
            }
        }
        let now = Instant::now();
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        seeds.insert(
            hash.clone(),
            SeedEntry {
                id,
                name: parsed.name.clone(),
                explicit_paused: false,
                policy_paused: false,
                last_activity: now,
                last_wanted_done: 0,
                last_uploaded: 0,
                last_downloaded: 0,
            },
        );
        drop(seeds);
        self.emit_log(0, format!("seeding {} ({})", parsed.name, hash));
        Ok(hash)
    }

    /// Describes what seeding a cached torrent would serve, before adding it.
    pub fn plan_seed(&self, torrenthash: &str) -> Result<SeedPlan> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let hash = torrenthash.trim().to_ascii_lowercase();
        if hash.is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "planSeed needs a torrenthash",
            ));
        }
        let torrent_path = self.store.torrent_path(&hash);
        if !torrent_path.is_file() {
            return Err(Error::new(
                ErrorCode::NotFound,
                format!("no cached torrent for {hash}; download it first"),
            ));
        }
        let bytes = fs::read(&torrent_path).map_err(|error| {
            Error::new(
                ErrorCode::StorageFailure,
                format!("cannot read torrent {}: {error}", torrent_path.display()),
            )
            .with_phase(ErrorPhase::Io)
        })?;
        let parsed = parse_torrent_v2(&bytes)?;
        let content_path = absolute_path(&self.config.download_dir)?;
        let mut files = Vec::new();
        let mut missing = Vec::new();
        let mut size_mismatch = Vec::new();
        for file in &parsed.files {
            if file.pad_file {
                continue;
            }
            let relative = if file.rel_path.is_empty() {
                parsed.name.as_str()
            } else {
                file.rel_path.as_str()
            };
            let expected = safe_join(&content_path, relative).ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidArgument,
                    format!("unsafe torrent path '{relative}'"),
                )
            })?;
            let declared = i64::try_from(file.size).unwrap_or(i64::MAX);
            let actual = match fs::metadata(&expected) {
                Ok(meta) if meta.is_file() => i64::try_from(meta.len()).unwrap_or(i64::MAX),
                _ => -1,
            };
            let present = actual >= 0 && actual == declared;
            if actual < 0 {
                missing.push(file.index as i32);
            } else if !present {
                size_mismatch.push(file.index as i32);
            }
            files.push(SeedFilePlan {
                file_index: file.index as i32,
                rel_path: file.rel_path.clone(),
                expected_path: expected.to_string_lossy().into_owned(),
                size: declared,
                actual_size: actual,
                present,
            });
        }
        let content_path = if files.len() == 1
            && (files[0].rel_path.is_empty() || !files[0].rel_path.contains('/'))
        {
            PathBuf::from(&files[0].expected_path)
        } else {
            content_path
        };
        Ok(SeedPlan {
            torrenthash: parsed.torrenthash.clone(),
            name: parsed.name.clone(),
            content_path: content_path.to_string_lossy().into_owned(),
            files,
            missing,
            size_mismatch,
        })
    }

    /// Seeds the files a previous download placed under the download dir.
    pub fn seed_downloaded(&self, torrenthash: &str) -> Result<String> {
        self.require_running()?;
        let plan = self.plan_seed(torrenthash)?;
        let torrent_path = self.store.torrent_path(&plan.torrenthash);
        let seeded = self.seed_torrent_impl(
            &torrent_path.to_string_lossy(),
            None,
            Some(&plan.content_path),
            false,
        )?;
        self.emit_log(
            0,
            format!(
                "seeding downloaded torrent {seeded} from {}",
                plan.content_path
            ),
        );
        Ok(seeded)
    }

    /// Removes cached torrent files that are no longer published.
    pub fn prune(&self) -> Result<()> {
        self.require_running()?;
        let logs = {
            let registry = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (_manifest, logs) = apply_store_state(&self.store, &registry.providers)?;
            logs
        };
        for (level, message) in logs {
            self.emit_log(level, message);
        }
        // Compare file stems exactly on case-sensitive filesystems (like
        // 0.4) and case-insensitively on Windows, where the filesystem
        // itself is case-insensitive.
        let normalize = |hash: &str| {
            if cfg!(windows) {
                hash.to_ascii_lowercase()
            } else {
                hash.to_string()
            }
        };
        let known: HashSet<String> = self
            .store
            .torrent_hashes()?
            .into_iter()
            .map(|hash| normalize(&hash))
            .collect();
        let mut removed = 0usize;
        let Ok(entries) = fs::read_dir(self.store.torrents_dir()) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("torrent") {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            // Strip exactly one suffix; `trim_end_matches` would fold names
            // such as `abc.torrent.torrent` into `abc` and delete a file the
            // previous SDK kept.
            let Some(hash) = name.strip_suffix(".torrent") else {
                continue;
            };
            if known.contains(&normalize(hash)) {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {
                    removed += 1;
                    self.emit_log(0, format!("pruned stale torrent {hash}"));
                }
                Err(error) => {
                    self.emit_log(1, format!("cannot prune stale torrent {hash}: {error}"));
                }
            }
        }
        if removed > 0 {
            self.emit_log(0, format!("pruned {removed} torrent file(s)"));
        }
        Ok(())
    }

    /// Human readable diagnostic snapshot, matching the SDK report style.
    pub fn diagnostics(&self) -> String {
        self.diagnostics_snapshot().to_string()
    }

    /// Live engine diagnostics, serialized by the engine shim as JSON.
    ///
    /// This includes per-torrent libtorrent status, peer entries, web-seed
    /// state and NS scheduler state. It is intended for an active diagnostics
    /// sink; callers should not poll it on hot paths when logging is off.
    pub fn live_diagnostics(&self) -> Result<serde_json::Value> {
        let engine = self.engine()?;
        let raw = engine
            .diagnostics_json()
            .map_err(|error| Error::new(ErrorCode::InternalError, error.to_string()))?;
        serde_json::from_str(&raw).map_err(|error| {
            Error::new(
                ErrorCode::InternalError,
                format!("invalid engine diagnostics JSON: {error}"),
            )
        })
    }

    pub fn diagnostics_snapshot(&self) -> Diagnostics {
        let options = self.current_options();
        let upload_limits = *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let policy = self.upload_policy();
        let (providers, torrents, direct_files, entries, generated_by, generate_date, nsci) = {
            let registry = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let providers = registry
                .providers
                .iter()
                .map(|state| {
                    let mut line = format!(
                        "{} revision {} {}",
                        state.provider.namespace,
                        state.revision,
                        if state.has_manifest() {
                            "manifest loaded"
                        } else {
                            "no manifest"
                        }
                    );
                    if state.has_manifest() {
                        if state.fetched_at > 0 {
                            line.push_str(&format!(
                                ", fetched {}s ago",
                                (now_secs() - state.fetched_at).max(0)
                            ));
                        } else {
                            line.push_str(", fetch time unknown");
                        }
                    }
                    if let Some(error) = &state.last_error {
                        line.push_str(&format!(", last error: {error}"));
                    }
                    line.push_str(&format!(
                        ", sources {}, public keys {}",
                        state.provider.urls.len(),
                        state.provider.keys.len()
                    ));
                    line
                })
                .collect::<Vec<_>>();
            let (torrents, direct_files, entries, generated_by, generate_date, nsci) =
                match registry.manifest.as_ref() {
                    Some(manifest) => (
                        manifest.torrents.keys().cloned().collect::<Vec<_>>(),
                        manifest.direct_files.keys().cloned().collect::<Vec<_>>(),
                        manifest.raw_kv.len() as i64,
                        manifest.generated_by.clone(),
                        manifest.generate_date.clone(),
                        manifest.nsci.clone(),
                    ),
                    None => (
                        Vec::new(),
                        Vec::new(),
                        0,
                        String::new(),
                        String::new(),
                        String::new(),
                    ),
                };
            (
                providers,
                torrents,
                direct_files,
                entries,
                generated_by,
                generate_date,
                nsci,
            )
        };
        let network_cost = self.network_cost();
        let proxy_mode = match options.proxy.mode {
            crate::config::ProxyMode::Auto => "auto",
            crate::config::ProxyMode::Disabled => "disabled",
            crate::config::ProxyMode::Explicit => "explicit",
        };
        let (proxy_source, proxy_url, proxy_no_proxy) = proxy_diagnostics(&options);
        let tls_trust = self
            .http
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .tls_trust_info();
        let tls_trust_sources = tls_trust.sources.clone();
        let port_mapping = {
            let guard = self
                .engine
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .as_ref()
                .and_then(|session| session.port_mapping().ok())
        };
        let port_mapping_mapped = port_mapping.as_ref().is_some_and(|state| state.mapped);
        let port_mapping_transport = port_mapping
            .as_ref()
            .map(|state| state.transport.clone())
            .unwrap_or_else(|| "none".to_owned());
        let port_mapping_external_port = port_mapping
            .as_ref()
            .map(|state| state.external_port)
            .unwrap_or(0);
        let port_mapping_external_address = port_mapping
            .as_ref()
            .map(|state| state.external_address.clone())
            .unwrap_or_default();
        let port_mapping_last_error = port_mapping
            .as_ref()
            .map(|state| state.last_error.clone())
            .unwrap_or_default();
        let effective_nat = options.effective_nat_traversal();
        let nat_hint = if effective_nat.is_enabled() && !port_mapping_mapped {
            "port mapping is not established; if the router does not support UPnP/NAT-PMP or is behind a symmetric NAT, forward the listen port manually".to_owned()
        } else {
            String::new()
        };
        let (refresh_retry_in_seconds, refresh_last_error) = match self
            .manifest_failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            Some((until, error)) => {
                let remaining = until.saturating_duration_since(Instant::now());
                (
                    remaining.as_secs() as i64 + if remaining.subsec_nanos() > 0 { 1 } else { 0 },
                    error.message.clone(),
                )
            }
            None => (0, String::new()),
        };
        Diagnostics {
            sdk_version: options
                .client_id
                .as_deref()
                .filter(|client_id| !client_id.is_empty())
                .unwrap_or(crate::SDK_VERSION)
                .to_string(),
            ncp_version: crate::NCP_VERSION.to_string(),
            libtorrent_version: crate::libtorrent_version().to_string(),
            proxy_mode: proxy_mode.to_string(),
            proxy_source,
            proxy_url,
            proxy_no_proxy,
            tls_extra_root_certificates: tls_trust.extra_roots,
            tls_system_roots: tls_trust.native_roots > 0,
            tls_trust_sources,
            nat_traversal: effective_nat.as_str().to_owned(),
            port_mapping_mapped,
            port_mapping_transport,
            port_mapping_external_port,
            port_mapping_external_address,
            port_mapping_last_error,
            nat_hint,
            refresh_retry_in_seconds,
            refresh_last_error,
            source_filter: options.source_filter.label().to_string(),
            max_web_seed_connections: options.effective_max_web_seed_connections(),
            stall_timeout_seconds: options.effective_stall_timeout_seconds(),
            max_parallel_torrents: options.effective_max_parallel_torrents().unwrap_or(0),
            seed_on_metered: policy.seed_on_metered,
            upload_while_downloading: policy.upload_while_downloading,
            detect_network_cost: policy.detect_network_cost,
            cache_dir: self.config.cache_dir.to_string_lossy().into_owned(),
            download_dir: self.config.download_dir.to_string_lossy().into_owned(),
            revision: self.local_revision().to_string(),
            manifest_ttl_seconds: options.manifest_ttl_seconds,
            manifest_generated_by: generated_by,
            manifest_generate_date: generate_date,
            manifest_nsci: nsci,
            metadata_verification: options.metadata_verification.as_str().to_string(),
            providers,
            torrents,
            direct_files,
            entries,
            uploaded_today: self.uploaded_today(),
            rate_limit: upload_limits.rate_limit,
            daily_limit: upload_limits.daily_limit,
            network_cost: network_cost.as_str().to_string(),
            shut_down: self.is_shut_down(),
        }
    }

    /// Stops the engine and drops every seeded torrent. Idempotent; later
    /// operations fail with `NotInitialised`.
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shutdown_cancel.cancel();
        self.wait_for_other_operations();
        let session = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        self.seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        if let Some(session) = session {
            let _ = session.shutdown();
        }
        self.emit_log(0, "client shut down");
    }

    /// Seeds the installed files of one Minecraft version in place.
    ///
    /// The version JSON names the client JAR, libraries, natives and asset
    /// index; the asset index names the asset objects. Each file is matched
    /// through its published URL and the store's NSFID index to a torrent and
    /// its torrent-relative path. Only regular files whose size matches the
    /// document (when it publishes one) are selected; missing files are
    /// reported and left untouched. Nothing is copied or moved.
    pub fn seed_version(
        &self,
        options: &SeedVersionOptions,
        cancel: Option<CancelHandle>,
    ) -> Result<SeedVersionResult> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let cancel = self.with_shutdown_cancel(&cancel.unwrap_or_default());
        self.admit_seed()?;

        let version_text = options.version_json.trim();
        if version_text.is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "version_json must name the version's JSON document",
            ));
        }
        let version_path = absolute_path(Path::new(version_text))?;
        check_cancel(&cancel)?;
        if !version_path.is_file() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!("version document not found: {}", version_path.display()),
            )
            .with_phase(ErrorPhase::Io));
        }
        let document = fs::read_to_string(&version_path)
            .map_err(|error| storage_error("cannot read the version document", error))?;
        let mut metadata = parse_version_document(&document).map_err(|error| {
            Error::new(
                ErrorCode::InvalidArgument,
                format!("{}: {}", version_text, error.message),
            )
            .with_phase(ErrorPhase::Parse)
        })?;
        let version_id = metadata.id.clone();
        let game_dir = if options.seed_dir.trim().is_empty() {
            version_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        } else {
            absolute_path(Path::new(options.seed_dir.trim()))?
        };
        let assets_dir = pick_metadata_root(&options.assets_dir, &game_dir, "assets")?;
        let libraries_dir = pick_metadata_root(&options.libraries_dir, &game_dir, "libraries")?;

        let mut result = SeedVersionResult {
            version_id: version_id.clone(),
            ..SeedVersionResult::default()
        };

        // Asset objects are only discoverable through the asset index. Prefer
        // the launcher's local copy; optionally fetch the published document
        // when it is absent. A malformed or unreachable index never prevents
        // seeding the files that are already identifiable from the version JSON.
        let mut index_text: Option<String> = None;
        if let Some(index_file) = metadata
            .files
            .iter()
            .find(|file| file.kind == MetadataKind::AssetIndex)
        {
            let below = index_file
                .path
                .strip_prefix("assets/")
                .unwrap_or(&index_file.path);
            if let Some(local) = safe_join(&assets_dir, below) {
                if let Ok(text) = fs::read_to_string(&local) {
                    if !text.is_empty() {
                        index_text = Some(text);
                    }
                }
            }
        }
        if index_text.is_none()
            && options.fetch_missing_metadata
            && !metadata.asset_index_url.is_empty()
        {
            check_cancel(&cancel)?;
            match self.metadata_http_client().get(
                &metadata.asset_index_url,
                16 * 1024 * 1024,
                &cancel,
            ) {
                Ok(bytes) => {
                    if let Ok(text) = String::from_utf8(bytes) {
                        if !text.is_empty() {
                            index_text = Some(text);
                        }
                    }
                }
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => self.emit_log(
                    1,
                    format!(
                        "asset index fetch failed for {version_id}: {}",
                        error.message
                    ),
                ),
            }
        }
        if let Some(text) = index_text {
            if let Err(error) = apply_asset_index(&mut metadata, &text) {
                self.emit_log(
                    1,
                    format!("asset index ignored for {version_id}: {}", error.message),
                );
            }
        }

        struct VersionCandidate {
            local_path: PathBuf,
            torrenthash: String,
            rel_path: String,
            expected_size: i64,
        }

        let mut candidates: Vec<VersionCandidate> = Vec::new();
        let mut unknown_total = 0usize;
        let mut unknown: Vec<String> = Vec::new();
        for file in &metadata.files {
            if file.kind == MetadataKind::AssetIndex {
                continue;
            }
            if file.url.is_empty() {
                note_unknown(&mut unknown_total, &mut unknown, &file.path);
                continue;
            }
            let Some(local_path) =
                metadata_local_path(file, &metadata, &game_dir, &assets_dir, &libraries_dir)
            else {
                note_unknown(&mut unknown_total, &mut unknown, &file.path);
                continue;
            };
            let Ok(nsfid) = nsfid_from_url(&file.url) else {
                note_unknown(&mut unknown_total, &mut unknown, &file.path);
                continue;
            };
            let row = match self.store.lookup(&nsfid)? {
                Some(row) if !row.torrenthash.is_empty() => row,
                _ => {
                    note_unknown(&mut unknown_total, &mut unknown, &file.path);
                    continue;
                }
            };
            let rel_path = match row
                .rel_path
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(value) => value.to_string(),
                None => url_relative_path(&file.url),
            };
            if rel_path.is_empty() {
                note_unknown(&mut unknown_total, &mut unknown, &file.path);
                continue;
            }
            candidates.push(VersionCandidate {
                local_path,
                torrenthash: row.torrenthash.to_ascii_lowercase(),
                rel_path,
                expected_size: file.size,
            });
        }

        let roots = vec![game_dir.clone(), assets_dir.clone(), libraries_dir.clone()];
        let save_path = common_ancestor(&roots)
            .filter(|path| {
                path.components()
                    .any(|part| matches!(part, Component::Normal(_)))
            })
            .unwrap_or_else(|| game_dir.clone());

        let mut groups: BTreeMap<String, Vec<VersionCandidate>> = BTreeMap::new();
        for candidate in candidates {
            groups
                .entry(candidate.torrenthash.clone())
                .or_default()
                .push(candidate);
        }

        let mut last_error: Option<Error> = None;
        for (hash, group) in groups {
            check_cancel(&cancel)?;
            let torrent_file = self.store.torrent_path(&hash);
            if !torrent_file.is_file() {
                last_error = Some(Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!("torrent {hash} is not cached; resolve it before seeding the version"),
                ));
                continue;
            }
            let bytes = match fs::read(&torrent_file) {
                Ok(bytes) => bytes,
                Err(error) => {
                    last_error = Some(storage_error("cannot read the cached torrent", error));
                    continue;
                }
            };
            let parsed = match parse_torrent_v2(&bytes) {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.emit_log(1, format!("seeding {hash} failed: {}", error.message));
                    last_error = Some(error);
                    continue;
                }
            };
            let mut index_of: BTreeMap<String, u32> = BTreeMap::new();
            for file in &parsed.files {
                index_of.insert(posix_relative(&file.rel_path), file.index as u32);
            }

            let mut selected: Vec<u32> = Vec::new();
            let mut renames: Vec<(u32, PathBuf)> = Vec::new();
            let mut present_count = 0usize;
            for candidate in group {
                let Some(&file_index) = index_of.get(&posix_relative(&candidate.rel_path)) else {
                    continue;
                };
                if is_usable_seed_file(&candidate.local_path, candidate.expected_size) {
                    selected.push(file_index);
                    renames.push((file_index, candidate.local_path));
                    present_count += 1;
                } else {
                    result.files_missing += 1;
                    if result.missing.len() < 32 {
                        result.missing.push(candidate.rel_path);
                    }
                }
            }
            if selected.is_empty() {
                continue;
            }

            let already_seeding = self
                .seeds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains_key(&hash);
            if already_seeding {
                result.torrent_hashes.push(hash);
                result.files_seeded += present_count;
                continue;
            }

            let state_dir = self.session_state_dir();
            let fingerprint = seed_fingerprint_for(&parsed, &renames, Some(&selected));
            let resume = fingerprint
                .as_ref()
                .and_then(|expected| load_seed_resume(&state_dir, &hash, expected));
            if fingerprint.is_none() {
                discard_seed_resume(&state_dir, &hash);
            }
            let mut add_options = AddTorrentOptions::new(&save_path);
            add_options.selected_files = Some(selected);
            add_options.renames = renames;
            add_options.force_recheck = resume.is_none();
            add_options.resume_data = resume;
            add_options.web_seed_mirrors = self.prepared_web_seed_mirrors();
            let session = match self.engine() {
                Ok(session) => session,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            match session.add_torrent(&bytes, &add_options) {
                Ok(id) => {
                    if let Some(expected) = &fingerprint {
                        if let Err(error) = write_seed_fingerprint(&state_dir, expected) {
                            self.emit_log(
                                1,
                                format!("cannot write the seeding fingerprint: {}", error.message),
                            );
                        }
                    }
                    let now = Instant::now();
                    let name = parsed.name.clone();
                    {
                        let mut seeds = self
                            .seeds
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        seeds.insert(
                            hash.clone(),
                            SeedEntry {
                                id,
                                name,
                                explicit_paused: false,
                                policy_paused: false,
                                last_activity: now,
                                last_wanted_done: 0,
                                last_uploaded: 0,
                                last_downloaded: 0,
                            },
                        );
                    }
                    result.torrent_hashes.push(hash);
                    result.files_seeded += present_count;
                }
                Err(error) => {
                    let mapped = engine_failure("cannot add torrent for seeding", error, &hash);
                    self.emit_log(1, format!("seeding {hash} failed: {}", mapped.message));
                    last_error = Some(mapped);
                }
            }
        }

        result.files_unknown = unknown_total;
        result.unknown = unknown;
        result.torrents_added = result.torrent_hashes.len();
        if result.torrents_added == 0 && result.files_seeded == 0 {
            if let Some(error) = last_error {
                return Err(error);
            }
            return Err(Error::new(
                ErrorCode::MetadataUnavailable,
                format!(
                    "the manifest publishes none of the files of {version_id} \
                     ({} missing, {} unknown)",
                    result.files_missing, result.files_unknown
                ),
            )
            .with_phase(ErrorPhase::Parse));
        }
        self.emit_log(
            1,
            format!(
                "version {}: seeding {} files in {} torrents, {} missing, {} unknown",
                result.version_id,
                result.files_seeded,
                result.torrents_added,
                result.files_missing,
                result.files_unknown
            ),
        );
        Ok(result)
    }

    pub fn service_seed(
        &self,
        torrenthash: &str,
        progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<()> {
        let mut capture = ProgressCapture::new(progress);
        let result = {
            let mut emit = |frame: Progress| capture.emit(frame);
            self.service_seed_inner(torrenthash, Some(&mut emit), cancel)
        };
        if result.is_err() {
            capture.ensure_terminal(ProgressScope::Seed);
        }
        result
    }

    fn service_seed_inner(
        &self,
        torrenthash: &str,
        mut progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let hash = torrenthash.trim().to_ascii_lowercase();
        let cancel = self.with_shutdown_cancel(&cancel.unwrap_or_default());
        let (id, torrent_count) = {
            let seeds = self
                .seeds
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = seeds.get(&hash).ok_or_else(|| {
                Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!("torrent is not being seeded: {hash}"),
                )
            })?;
            (entry.id.clone(), seeds.len())
        };
        let session = self.engine()?;
        let stall_limit = seed_stall_limit(&self.current_options());
        loop {
            check_cancel(&cancel)?;
            self.service_upload_budget();
            let status = session
                .torrent_status(&id)
                .map_err(|error| engine_failure("cannot read seed status", error, &hash))?;
            let (state, snapshot) = {
                let mut seeds = self
                    .seeds
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(entry) = seeds.get_mut(&hash) else {
                    return Err(Error::new(
                        ErrorCode::TorrentUnavailable,
                        format!("torrent is not being seeded: {hash}"),
                    ));
                };
                self.sample_seed_upload(entry, &status);
                let state = classify_seed_state(entry, &status, stall_limit);
                let snapshot = seed_progress_from_engine(&status, state, torrent_count);
                (state, snapshot)
            };
            if let Some(callback) = progress.as_deref_mut() {
                callback(snapshot);
            }
            match state {
                SeedState::Seeding | SeedState::Finished => {
                    if let Some(callback) = progress.as_deref_mut() {
                        let mut terminal = snapshot;
                        terminal.terminal = true;
                        callback(terminal);
                    }
                    return Ok(());
                }
                SeedState::Error => {
                    let mut terminal = snapshot;
                    terminal.terminal = true;
                    if let Some(callback) = progress.as_deref_mut() {
                        callback(terminal);
                    }
                    return Err(Error::new(
                        ErrorCode::DownloadFailed,
                        format!(
                            "torrent seeding failed for {hash} (libtorrent error {})",
                            status.errc
                        ),
                    )
                    .with_phase(ErrorPhase::Engine)
                    .with_nsfid(&hash));
                }
                SeedState::Stalled => {
                    let mut terminal = snapshot;
                    terminal.terminal = true;
                    if let Some(callback) = progress.as_deref_mut() {
                        callback(terminal);
                    }
                    return Err(Error::new(
                        ErrorCode::DownloadFailed,
                        format!("torrent seeding stalled for {hash}"),
                    )
                    .with_phase(ErrorPhase::Engine)
                    .with_nsfid(&hash));
                }
                _ => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Pumps one seeded torrent for at most `run_for_ms` and returns its
    /// current status, matching the original `serviceSeed(hash, run_for_ms)`.
    pub fn service_seed_for(
        &self,
        torrenthash: &str,
        run_for_ms: i32,
        mut progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<SeedStatus> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let hash = torrenthash.trim().to_ascii_lowercase();
        let cancel = self.with_shutdown_cancel(&cancel.unwrap_or_default());
        let deadline = Instant::now() + Duration::from_millis(run_for_ms.max(0) as u64);
        let session = self.engine()?;
        let stall_limit = seed_stall_limit(&self.current_options());
        loop {
            check_cancel(&cancel)?;
            self.service_upload_budget();
            let (id, torrent_count, name) = {
                let seeds = self
                    .seeds
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let entry = seeds.get(&hash).ok_or_else(|| {
                    Error::new(
                        ErrorCode::TorrentUnavailable,
                        format!("torrent is not being seeded: {hash}"),
                    )
                })?;
                (entry.id.clone(), seeds.len(), entry.name.clone())
            };
            let status = session
                .torrent_status(&id)
                .map_err(|error| engine_failure("cannot read seed status", error, &hash))?;
            let (state, snapshot) = {
                let mut seeds = self
                    .seeds
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(entry) = seeds.get_mut(&hash) else {
                    return Err(Error::new(
                        ErrorCode::TorrentUnavailable,
                        format!("torrent is not being seeded: {hash}"),
                    ));
                };
                self.sample_seed_upload(entry, &status);
                let state = classify_seed_state(entry, &status, stall_limit);
                let snapshot = seed_progress_from_engine(&status, state, torrent_count);
                (state, snapshot)
            };
            let terminal = matches!(
                state,
                SeedState::Seeding | SeedState::Finished | SeedState::Stalled | SeedState::Error
            );
            let finished_for_now = terminal || Instant::now() >= deadline;
            if let Some(callback) = progress.as_deref_mut() {
                let mut frame = snapshot;
                frame.terminal = finished_for_now;
                callback(frame);
            }
            if finished_for_now {
                return Ok(seed_status_from_engine(hash, name, state, &status));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn seed_state(&self, torrenthash: &str) -> Result<SeedState> {
        let hash = torrenthash.trim().to_ascii_lowercase();
        let statuses = self.seed_status()?;
        statuses
            .into_iter()
            .find(|status| status.torrenthash == hash)
            .map(|status| status.state)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::TorrentUnavailable,
                    format!("torrent is not being seeded: {hash}"),
                )
            })
    }

    pub fn pause_seed(&self, torrenthash: &str) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let hash = torrenthash.trim().to_ascii_lowercase();
        let session = self.engine()?;
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = seeds.get_mut(&hash).ok_or_else(|| {
            Error::new(
                ErrorCode::TorrentUnavailable,
                format!("torrent is not being seeded: {hash}"),
            )
        })?;
        session
            .pause_torrent(&entry.id)
            .map_err(|error| engine_failure("cannot pause seeding", error, &hash))?;
        entry.explicit_paused = true;
        entry.policy_paused = false;
        Ok(())
    }

    pub fn resume_seed(&self, torrenthash: &str) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        self.admit_seed()?;
        let hash = torrenthash.trim().to_ascii_lowercase();
        let session = self.engine()?;
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = seeds.get_mut(&hash).ok_or_else(|| {
            Error::new(
                ErrorCode::TorrentUnavailable,
                format!("torrent is not being seeded: {hash}"),
            )
        })?;
        session
            .resume_torrent(&entry.id)
            .map_err(|error| engine_failure("cannot resume seeding", error, &hash))?;
        entry.explicit_paused = false;
        entry.policy_paused = false;
        Ok(())
    }

    pub fn stop_seed(&self, torrenthash: &str) -> Result<()> {
        let _operation = self.begin_operation();
        self.require_running()?;
        let hash = torrenthash.trim().to_ascii_lowercase();
        // 0.4's stopSeed could also stop a torrent that was still downloading.
        // Signal every in-flight download of this hash to end; the download
        // loop removes its engine torrent and reports `Cancelled`.
        let stopped_download = {
            let downloads = self
                .active_downloads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match downloads.get(&hash) {
                Some(flags) if !flags.is_empty() => {
                    for flag in flags {
                        flag.store(true, Ordering::Release);
                    }
                    true
                }
                _ => false,
            }
        };
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = seeds.remove(&hash) else {
            if stopped_download {
                return Ok(());
            }
            return Err(Error::new(
                ErrorCode::TorrentUnavailable,
                format!("torrent is not being seeded: {hash}"),
            ));
        };
        drop(seeds);
        if let Some(session) = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            let _ = session.remove_torrent(&entry.id, false);
        }
        discard_seed_resume(&self.session_state_dir(), &hash);
        Ok(())
    }

    fn register_download_stop(&self, hash: &str) -> (Arc<AtomicBool>, DownloadStopGuard<'_>) {
        let flag = Arc::new(AtomicBool::new(false));
        self.active_downloads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(hash.to_string())
            .or_default()
            .push(Arc::clone(&flag));
        let guard = DownloadStopGuard {
            client: self,
            hash: hash.to_string(),
            flag: Arc::clone(&flag),
        };
        (flag, guard)
    }

    pub fn cache_size(&self) -> Result<u64> {
        fn size_of(path: &Path) -> u64 {
            let Ok(metadata) = fs::metadata(path) else {
                return 0;
            };
            if metadata.is_file() {
                return metadata.len();
            }
            let Ok(entries) = fs::read_dir(path) else {
                return 0;
            };
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| size_of(&entry.path()))
                .sum()
        }
        Ok(size_of(
            &self.config.cache_dir.join(crate::store::STATE_DIR_NAME),
        ))
    }
}

fn remove_wrong_sized_target(destination: &Path, expected_size: i64) -> std::io::Result<bool> {
    if expected_size <= 0 {
        return Ok(false);
    }
    let metadata = match fs::metadata(destination) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if metadata.len() as i64 == expected_size {
        return Ok(false);
    }
    fs::remove_file(destination)?;
    Ok(true)
}

const TINY_TORRENT_MAX_CONNECTIONS: i32 = 2;
const TINY_TORRENT_MAX_BYTES: i64 = 8 * 1024 * 1024;

/// Per-torrent connection cap for a tiny torrent sharing a batch with at
/// least one other wanted torrent. A tiny snapshot bucket must not open the
/// full web-seed connection budget alongside the main torrent. This is
/// libtorrent's total torrent connection cap, so it also bounds ordinary peer
/// and seeding connections for that tiny torrent.
fn torrent_connection_cap_for_batch(
    pending_buckets: usize,
    expected_total: i64,
    has_wanted: bool,
    effective_max_web_seed_connections: i32,
) -> Option<i32> {
    if pending_buckets > 1
        && has_wanted
        && expected_total > 0
        && expected_total <= TINY_TORRENT_MAX_BYTES
        && effective_max_web_seed_connections >= TINY_TORRENT_MAX_CONNECTIONS
    {
        Some(TINY_TORRENT_MAX_CONNECTIONS)
    } else {
        None
    }
}

fn runtime_settings_for(options: &Options) -> RuntimeSettings {
    let web_seeds = options.effective_max_web_seed_connections() as i64;
    let parallel = match options.effective_max_parallel_torrents() {
        Some(value) if value > 0 => value as i64,
        _ => 32,
    };
    let connections_limit =
        (web_seeds.saturating_mul(parallel).saturating_add(128)).clamp(512, 4096) as u32;
    RuntimeSettings {
        user_agent: Some(options.effective_user_agent()),
        enable_dht: options.dht_enabled(),
        enable_lsd: options.lsd_enabled(),
        download_rate_limit: options.download_rate_limit.max(0) as u64,
        enable_peers: options.enable_peers,
        enable_web_seeds: options.enable_web_seeds,
        enable_trackers: options.enable_trackers,
        upload_blocked: false,
        source_filter: match options.source_filter {
            crate::config::SourceFilter::Both => 0,
            crate::config::SourceFilter::MirrorOnly => 1,
            crate::config::SourceFilter::OriginOnly => 2,
        },
        nat_traversal: match options.effective_nat_traversal() {
            crate::config::NatTraversal::Off => nodestone_engine::NatTraversal::Off,
            crate::config::NatTraversal::Auto => nodestone_engine::NatTraversal::Auto,
            crate::config::NatTraversal::Upnp => nodestone_engine::NatTraversal::Upnp,
            crate::config::NatTraversal::Natpmp => nodestone_engine::NatTraversal::Natpmp,
        },
        max_web_seed_connections: options.effective_max_web_seed_connections(),
        web_seed_stall_timeout_seconds: options.web_seed_stall_timeout_seconds,
        web_seed_stall_rate_bytes: options.web_seed_stall_rate_bytes,
        web_seed_dwell_seconds: options.web_seed_dwell_seconds,
        web_seed_stall_limit: options.web_seed_stall_limit,
        connections_limit,
    }
}

fn validate_options(options: &Options) -> Result<()> {
    if options.upload_limits.rate_limit < 0 || options.upload_limits.daily_limit < 0 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "upload limits cannot be negative",
        ));
    }
    if !(0..=i32::MAX as i64).contains(&options.download_rate_limit) {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "download_rate_limit must be within 0..=2147483647",
        ));
    }
    if options.max_web_seed_connections < 0 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "max_web_seed_connections must not be negative",
        ));
    }
    if options.listen_port_start < 0 || options.listen_port_end < 0 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "listen ports must not be negative",
        ));
    }
    if options.listen_port_start > 65535 || options.listen_port_end > 65535 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "listen ports must not exceed 65535",
        ));
    }
    Ok(())
}

fn validate_provider(provider: &Provider) -> Result<()> {
    if provider.namespace.trim().is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "provider.namespace must not be empty",
        ));
    }
    if provider.namespace != provider.namespace.trim() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "provider.namespace must not have leading or trailing whitespace",
        ));
    }
    if provider.urls.is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!(
                "provider '{}' must list at least one source",
                provider.namespace
            ),
        ));
    }
    let mut urls = HashSet::new();
    for url in &provider.urls {
        if url.trim().is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' contains an empty source URL",
                    provider.namespace
                ),
            ));
        }
        let parsed = reqwest::Url::parse(url).map_err(|error| {
            Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' contains an invalid source URL '{url}': {error}",
                    provider.namespace
                ),
            )
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' source URL '{url}' must use http or https",
                    provider.namespace
                ),
            ));
        }
        if !urls.insert(url.as_str()) {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' lists the source URL '{url}' more than once",
                    provider.namespace
                ),
            ));
        }
    }
    if provider.keys.is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            format!(
                "provider '{}' must list at least one public key",
                provider.namespace
            ),
        ));
    }
    let mut keys = HashSet::new();
    for key in &provider.keys {
        if key.trim().is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' contains an empty public key",
                    provider.namespace
                ),
            ));
        }
        if decode_minisign_public_key(key).is_none() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' contains an invalid minisign public key",
                    provider.namespace
                ),
            ));
        }
        if !keys.insert(key.as_str()) {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "provider '{}' lists the same public key more than once",
                    provider.namespace
                ),
            ));
        }
    }
    Ok(())
}

fn validate_config(config: &Config) -> Result<()> {
    if config.providers.is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "at least one provider must be registered",
        ));
    }
    let mut namespaces = std::collections::HashSet::new();
    for provider in &config.providers {
        validate_provider(provider)?;
        if !namespaces.insert(provider.namespace.as_str()) {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                format!("two providers share the namespace '{}'", provider.namespace),
            ));
        }
    }
    if config.cache_dir.as_os_str().is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "cache_dir must not be empty",
        ));
    }
    if config.download_dir.as_os_str().is_empty() {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "download_dir must not be empty",
        ));
    }
    Ok(())
}

fn nsfid_from_url_or_id(input: &str) -> Result<String> {
    nsfid_from_input(input)
}

fn note_unknown(total: &mut usize, list: &mut Vec<String>, path: &str) {
    *total += 1;
    if list.len() < 32 {
        list.push(path.to_string());
    }
}

fn pick_metadata_root(explicit: &str, game_dir: &Path, name: &str) -> Result<PathBuf> {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        return absolute_path(Path::new(explicit));
    }
    let candidate = game_dir.join(name);
    if candidate.is_dir() {
        return absolute_path(&candidate);
    }
    if let Some(parent) = game_dir.parent() {
        let sibling = parent.join(name);
        if sibling.is_dir() {
            return absolute_path(&sibling);
        }
    }
    absolute_path(&candidate)
}

fn metadata_local_path(
    file: &MetadataFile,
    metadata: &VersionMetadata,
    game_dir: &Path,
    assets_dir: &Path,
    libraries_dir: &Path,
) -> Option<PathBuf> {
    let relative = url_relative_path(&file.url);
    let url_path = relative.split_once('/').map(|(_, path)| path).unwrap_or("");
    match file.kind {
        MetadataKind::AssetIndex => {
            let below = file.path.strip_prefix("assets/").unwrap_or(&file.path);
            safe_join(assets_dir, below)
        }
        MetadataKind::Client => safe_join(game_dir, &format!("{}.jar", metadata.id)),
        MetadataKind::Asset => {
            let path = url_path.trim_start_matches('/');
            if path.is_empty() {
                return None;
            }
            safe_join(assets_dir, &format!("objects/{path}"))
        }
        MetadataKind::Library | MetadataKind::Native => {
            let mut path = url_path.trim_start_matches('/');
            if path.is_empty() {
                return None;
            }
            if let Some(stripped) = path.strip_prefix("libraries/") {
                path = stripped;
            }
            safe_join(libraries_dir, path)
        }
    }
}

fn is_usable_seed_file(path: &Path, expected_size: i64) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    expected_size < 0 || i64::try_from(metadata.len()).ok() == Some(expected_size)
}

fn posix_relative(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_string()
}

fn common_ancestor(paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    let mut prefix: Vec<Component<'_>> = first.components().collect();
    // Case-insensitive component comparison matches the Windows filesystem;
    // on Linux and macOS's case-sensitive volumes `/a/Foo` and `/a/foo` are
    // different directories and must not share an ancestor.
    let ignore_case = cfg!(windows);
    for path in &paths[1..] {
        let mut keep = 0usize;
        for (left, right) in prefix.iter().zip(path.components()) {
            let same = match (left, right) {
                (Component::Prefix(a), Component::Prefix(b)) => {
                    let (a, b) = (
                        a.as_os_str().to_string_lossy(),
                        b.as_os_str().to_string_lossy(),
                    );
                    if ignore_case {
                        a.eq_ignore_ascii_case(&b)
                    } else {
                        a == b
                    }
                }
                (Component::RootDir, Component::RootDir) => true,
                (Component::CurDir, Component::CurDir) => true,
                (Component::ParentDir, Component::ParentDir) => true,
                (Component::Normal(a), Component::Normal(b)) => {
                    let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
                    if ignore_case {
                        a.eq_ignore_ascii_case(&b)
                    } else {
                        a == b
                    }
                }
                _ => false,
            };
            if !same {
                break;
            }
            keep += 1;
        }
        prefix.truncate(keep);
        if prefix.is_empty() {
            return None;
        }
    }
    let mut result = PathBuf::new();
    for component in prefix {
        result.push(component.as_os_str());
    }
    if result.as_os_str().is_empty() {
        None
    } else {
        Some(result)
    }
}

fn check_cancel(cancel: &CancelHandle) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::new(ErrorCode::Cancelled, "download cancelled").with_phase(ErrorPhase::Unknown))
    } else {
        Ok(())
    }
}

fn decode_payload(delivery: &ManifestDelivery) -> Result<Vec<u8>> {
    Ok(delivery.payload.clone())
}

fn integrated_length(delivery: &ManifestDelivery) -> Option<usize> {
    Some(delivery.payload.len())
}

fn direct_expected_bytes(resolved: &ResolvedDirect) -> i64 {
    if resolved.expected_size > 0 {
        resolved.expected_size
    } else {
        integrated_length(&resolved.delivery)
            .map(|length| length as i64)
            .unwrap_or(0)
    }
}

fn classify_seed_state(
    entry: &SeedEntry,
    status: &TorrentStatus,
    stall_limit: Option<Duration>,
) -> SeedState {
    if status.errc != 0 {
        return SeedState::Error;
    }
    if matches!(
        status.state,
        TorrentState::CheckingFiles | TorrentState::CheckingResumeData
    ) {
        return SeedState::Checking;
    }
    let complete = status.is_finished
        || status.is_seeding
        || status.state == TorrentState::Seeding
        || status.state == TorrentState::Finished
        || status.progress >= 1.0
        || (status.total_wanted > 0 && status.total_wanted_done >= status.total_wanted);
    if complete {
        // Completeness alone means the data is on disk; it does not mean a
        // connected peer is being served. `finished` is the complete-but-
        // disconnected state and `seeding` is complete-and-serving.
        let connected = status.num_peers > 0 || status.num_seeds > 0;
        return if connected {
            SeedState::Seeding
        } else {
            SeedState::Finished
        };
    }
    if let Some(limit) = stall_limit {
        let connected = status.num_peers > 0 || status.num_seeds > 0;
        let paused = status.is_paused || entry.explicit_paused || entry.policy_paused;
        if !connected && !paused && entry.last_activity.elapsed() >= limit {
            return SeedState::Stalled;
        }
    }
    SeedState::Downloading
}

fn seed_status_from_engine(
    torrenthash: String,
    name: String,
    state: SeedState,
    status: &TorrentStatus,
) -> SeedStatus {
    let to_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    SeedStatus {
        torrenthash,
        name,
        state,
        progress: status.progress,
        total_size: to_i64(if status.total_wanted > 0 {
            status.total_wanted
        } else {
            status.total
        }),
        total_done: to_i64(status.total_wanted_done),
        total_upload: to_i64(status.total_upload),
        total_download: to_i64(status.total_download),
        upload_rate: status.upload_payload_rate as f64,
        download_rate: status.download_payload_rate as f64,
        num_peers: status.num_peers as i32,
        num_seeds: status.num_seeds as i32,
        num_complete: status.num_complete,
    }
}

fn seed_progress_from_engine(
    status: &TorrentStatus,
    _state: SeedState,
    torrent_count: usize,
) -> Progress {
    let to_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    Progress {
        files_done: 0,
        files_total: 0,
        bytes_done: to_i64(status.total_wanted_done),
        bytes_total: to_i64(status.total_wanted),
        rate: status.download_payload_rate as f64,
        upload_rate: status.upload_payload_rate as f64,
        download_rate: status.download_payload_rate as f64,
        num_peers: status.num_peers as i32,
        num_seeds: status.num_seeds as i32,
        torrent_count: torrent_count as i32,
        total_upload: to_i64(status.total_upload),
        total_download: to_i64(status.total_download),
        scope: ProgressScope::Seed,
        item_index: None,
        terminal: false,
    }
}

fn engine_failure(context: &str, error: EngineError, nsfid: &str) -> Error {
    let message = format!("{context}: {error}");
    let lower = message.to_ascii_lowercase();
    let out_of_space = lower.contains("no space left")
        || lower.contains("not enough space")
        || lower.contains("disk full")
        || lower.contains("enospc");
    let code = match error {
        EngineError::InvalidArgument(_) => ErrorCode::InvalidArgument,
        EngineError::InvalidTorrent(_) => ErrorCode::TorrentInvalid,
        EngineError::NotFound(_) | EngineError::NoMetadata(_) => ErrorCode::TorrentUnavailable,
        EngineError::Io(_) if out_of_space => ErrorCode::DiskFull,
        EngineError::Io(_) => ErrorCode::StorageFailure,
        EngineError::AbiMismatch(_) => ErrorCode::InternalError,
        EngineError::Libtorrent(_) | EngineError::Internal(_) if out_of_space => {
            ErrorCode::DiskFull
        }
        _ => ErrorCode::DownloadFailed,
    };
    Error::new(code, message)
        .with_phase(ErrorPhase::Engine)
        .with_nsfid(nsfid)
}

/// Maps errors from the magnet metadata path. The 0.4 contract reported any
/// swarm/metadata failure as `TorrentUnavailable`; storage and session errors
/// keep their more specific mapping.
fn magnet_failure(context: &str, error: EngineError) -> Error {
    match error {
        EngineError::Io(_) | EngineError::NotRunning(_) => engine_failure(context, error, ""),
        other => Error::new(ErrorCode::TorrentUnavailable, format!("{context}: {other}"))
            .with_phase(ErrorPhase::Engine),
    }
}

/// Maps a libtorrent torrent error code (`TorrentStatus::errc`) to an SDK
/// error: `ENOSPC` (28) means the disk is full; anything else is a generic
/// download failure.
fn torrent_status_failure(errc: i32, nsfid: &str) -> Error {
    const ENOSPC: i32 = 28;
    if errc == ENOSPC {
        Error::new(
            ErrorCode::DiskFull,
            format!("libtorrent reported no space left on device ({errc})"),
        )
        .with_phase(ErrorPhase::Engine)
        .with_nsfid(nsfid)
    } else {
        Error::new(
            ErrorCode::DownloadFailed,
            format!("libtorrent reported torrent error {errc}"),
        )
        .with_phase(ErrorPhase::Engine)
        .with_nsfid(nsfid)
    }
}

fn magnet_display_name(magnet: &str) -> String {
    let query_start = match magnet.find('?') {
        Some(index) => index + 1,
        None => return String::new(),
    };
    for pair in magnet[query_start..].split('&') {
        if let Some(value) = pair.strip_prefix("dn=") {
            let replaced = value.replace('+', " ");
            if let Ok(decoded) = urlencoding_decode(&replaced) {
                return decoded;
            }
            return replaced;
        }
    }
    String::new()
}

fn urlencoding_decode(text: &str) -> Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).map_err(|_| {
        Error::new(
            ErrorCode::InvalidArgument,
            "magnet display name is not UTF-8",
        )
    })
}

/// Adds the per-torrent upload delta since the previous snapshot and prunes
/// torrents that are no longer active. The first sight of a torrent records
/// its counter as a baseline, and a decreased counter resets the baseline
/// without billing.
fn accumulate_torrent_uploads(
    watermarks: &mut HashMap<String, u64>,
    uploads: &[(TorrentId, u64)],
) -> u64 {
    let mut delta = 0_u64;
    let mut active = HashSet::with_capacity(uploads.len());
    for (id, uploaded) in uploads {
        let key = id.as_str().to_owned();
        active.insert(key.clone());
        match watermarks.get_mut(&key) {
            Some(previous) => {
                if *uploaded > *previous {
                    delta = delta.saturating_add(*uploaded - *previous);
                }
                *previous = *uploaded;
            }
            None => {
                watermarks.insert(key, *uploaded);
            }
        }
    }
    watermarks.retain(|id, _| active.contains(id));
    delta
}

/// Per-call version metadata ids extend the client list; empty entries are
/// ignored and duplicates are removed while preserving first-seen order.
fn merge_version_metadata_ids(base: &[String], extra: &[String]) -> Vec<String> {
    let mut merged = Vec::new();
    for id in base.iter().chain(extra.iter()) {
        if !id.is_empty() && !merged.iter().any(|existing| existing == id) {
            merged.push(id.clone());
        }
    }
    merged
}

#[cfg(test)]
mod seed_state_tests {
    use super::*;

    fn seed_entry() -> SeedEntry {
        SeedEntry {
            id: "a".repeat(64).parse().unwrap(),
            name: "fixture".to_owned(),
            explicit_paused: false,
            policy_paused: false,
            last_activity: Instant::now(),
            last_wanted_done: 50,
            last_uploaded: 0,
            last_downloaded: 50,
        }
    }

    fn status() -> TorrentStatus {
        TorrentStatus {
            state: TorrentState::Downloading,
            has_metadata: true,
            is_seeding: false,
            is_finished: false,
            is_paused: false,
            errc: 0,
            progress: 0.5,
            num_peers: 0,
            num_seeds: 0,
            num_complete: 0,
            num_incomplete: 0,
            total: 100,
            total_done: 50,
            total_wanted: 100,
            total_wanted_done: 50,
            total_upload: 0,
            total_download: 50,
            upload_payload_rate: 0,
            download_payload_rate: 0,
        }
    }

    #[test]
    fn complete_states_distinguish_serving_from_no_peers() {
        let entry = seed_entry();
        let mut complete = status();
        complete.progress = 1.0;
        complete.is_finished = true;
        complete.state = TorrentState::Finished;

        assert_eq!(
            classify_seed_state(&entry, &complete, None),
            SeedState::Finished
        );
        complete.is_seeding = true;
        complete.state = TorrentState::Seeding;
        assert_eq!(
            classify_seed_state(&entry, &complete, None),
            SeedState::Finished
        );
        complete.num_peers = 1;
        assert_eq!(
            classify_seed_state(&entry, &complete, None),
            SeedState::Seeding
        );
        complete.num_peers = 0;
        complete.num_seeds = 1;
        assert_eq!(
            classify_seed_state(&entry, &complete, None),
            SeedState::Seeding
        );
    }

    #[test]
    fn stalled_requires_no_peer_and_no_recent_activity() {
        let entry = seed_entry();
        let mut downloading = status();
        let limit = Some(Duration::from_secs(30));

        assert_eq!(
            classify_seed_state(&entry, &downloading, limit),
            SeedState::Downloading
        );

        let mut old = entry;
        old.last_activity = Instant::now() - Duration::from_secs(31);
        assert_eq!(
            classify_seed_state(&old, &downloading, limit),
            SeedState::Stalled
        );

        downloading.num_peers = 1;
        assert_eq!(
            classify_seed_state(&old, &downloading, limit),
            SeedState::Downloading
        );
        downloading.num_peers = 0;
        downloading.num_seeds = 1;
        assert_eq!(
            classify_seed_state(&old, &downloading, limit),
            SeedState::Downloading
        );

        downloading.num_seeds = 0;
        downloading.is_paused = true;
        assert_eq!(
            classify_seed_state(&old, &downloading, limit),
            SeedState::Downloading
        );
    }

    #[test]
    fn checking_and_error_take_precedence() {
        let entry = seed_entry();
        let mut current = status();
        current.state = TorrentState::CheckingFiles;
        assert_eq!(
            classify_seed_state(&entry, &current, None),
            SeedState::Checking
        );
        current.errc = 5;
        assert_eq!(
            classify_seed_state(&entry, &current, None),
            SeedState::Error
        );
    }

    #[test]
    fn upload_watermarks_are_per_torrent() {
        let first: TorrentId = "a".repeat(40).parse().expect("torrent id");
        let second: TorrentId = "b".repeat(40).parse().expect("torrent id");
        let mut watermarks = HashMap::new();
        assert_eq!(
            accumulate_torrent_uploads(
                &mut watermarks,
                &[(first.clone(), 100), (second.clone(), 50)],
            ),
            0
        );
        // Removing the first torrent must not lose the second torrent's
        // increase or lower its watermark.
        assert_eq!(
            accumulate_torrent_uploads(&mut watermarks, &[(second.clone(), 70)]),
            20
        );
        assert!(!watermarks.contains_key(first.as_str()));
        // A decreasing counter (a re-added torrent) starts a new baseline.
        assert_eq!(
            accumulate_torrent_uploads(&mut watermarks, &[(second.clone(), 10)]),
            0
        );
        assert_eq!(
            accumulate_torrent_uploads(&mut watermarks, &[(second, 25)]),
            15
        );
    }

    #[test]
    fn per_call_metadata_ids_extend_and_deduplicate() {
        let base = vec!["1.21.4".to_string(), String::new(), "shared".to_string()];
        let extra = vec!["shared".to_string(), "1.21.5".to_string(), String::new()];
        assert_eq!(
            merge_version_metadata_ids(&base, &extra),
            vec![
                "1.21.4".to_string(),
                "shared".to_string(),
                "1.21.5".to_string()
            ]
        );
        assert_eq!(
            merge_version_metadata_ids(&base, &[]),
            vec!["1.21.4", "shared"]
        );
    }
}

#[cfg(test)]
mod fastresume_tests {
    use super::*;
    use crate::protocol::torrent::TorrentFileInfo;

    struct TempState(PathBuf);

    impl TempState {
        fn new(name: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "nodestone-fastresume-{name}-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            TempState(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn fingerprint_requires_matching_regular_files_and_honours_selection() {
        let temp = TempState::new("files");
        let first = temp.path().join("alpha.bin");
        let second = temp.path().join("beta.bin");
        fs::write(&first, b"abc").unwrap();
        fs::write(&second, b"defg").unwrap();
        let parsed = ParsedTorrent {
            name: "fixture".to_owned(),
            torrenthash: "a".repeat(64),
            total_size: 7,
            piece_length: 16384,
            files: vec![
                TorrentFileInfo {
                    index: 0,
                    rel_path: "dir/alpha.bin".to_owned(),
                    size: 3,
                    pad_file: false,
                    orig_urls: Vec::new(),
                    nsfids: Vec::new(),
                },
                TorrentFileInfo {
                    index: 1,
                    rel_path: "dir/beta.bin".to_owned(),
                    size: 4,
                    pad_file: false,
                    orig_urls: Vec::new(),
                    nsfids: Vec::new(),
                },
                TorrentFileInfo {
                    index: 2,
                    rel_path: "dir/.pad/2".to_owned(),
                    size: 0,
                    pad_file: true,
                    orig_urls: Vec::new(),
                    nsfids: Vec::new(),
                },
            ],
        };
        let renames = vec![
            (0u32, first.clone()),
            (1u32, second.clone()),
            (2u32, temp.path().join("pad")),
        ];
        let full = seed_fingerprint_for(&parsed, &renames, None).unwrap();
        assert_eq!(full.files.len(), 2);
        assert_eq!(full.files[0].relative, "dir/alpha.bin");
        assert_eq!(full.files[0].size, 3);
        let only_first = seed_fingerprint_for(&parsed, &renames, Some(&[0])).unwrap();
        assert_eq!(only_first.files.len(), 1);
        assert_eq!(only_first.files[0].file_index, 0);
        assert!(seed_fingerprint_for(&parsed, &renames, Some(&[9])).is_none());

        fs::write(&first, b"changed-size").unwrap();
        assert!(seed_fingerprint_for(&parsed, &renames, None).is_none());
        fs::remove_file(&second).unwrap();
        assert!(seed_fingerprint_for(&parsed, &renames, None).is_none());
    }

    #[test]
    fn resume_blob_loads_only_with_a_matching_fingerprint_and_cleans_up() {
        let temp = TempState::new("resume");
        let target = temp.path().join("alpha.bin");
        fs::write(&target, b"abc").unwrap();
        let parsed = ParsedTorrent {
            name: "fixture".to_owned(),
            torrenthash: "b".repeat(64),
            total_size: 3,
            piece_length: 16384,
            files: vec![TorrentFileInfo {
                index: 0,
                rel_path: "alpha.bin".to_owned(),
                size: 3,
                pad_file: false,
                orig_urls: Vec::new(),
                nsfids: Vec::new(),
            }],
        };
        let expected = seed_fingerprint_for(&parsed, &[(0u32, target)], None).unwrap();
        let hash = parsed.torrenthash.clone();
        let state_dir = temp.path().join("session");
        fs::create_dir_all(state_dir.join("fastresume")).unwrap();
        fs::write(resume_blob_path(&state_dir, &hash), b"resume-data").unwrap();
        write_seed_fingerprint(&state_dir, &expected).unwrap();
        assert_eq!(
            load_seed_resume(&state_dir, &hash, &expected),
            Some(b"resume-data".to_vec())
        );

        let mut stale = expected.clone();
        stale.files[0].mtime_ns += 1;
        assert!(load_seed_resume(&state_dir, &hash, &stale).is_none());
        assert!(!resume_fingerprint_path(&state_dir, &hash).exists());
        assert!(!resume_blob_path(&state_dir, &hash).exists());

        fs::write(resume_blob_path(&state_dir, &hash), b"").unwrap();
        write_seed_fingerprint(&state_dir, &expected).unwrap();
        assert!(load_seed_resume(&state_dir, &hash, &expected).is_none());
        assert!(!resume_fingerprint_path(&state_dir, &hash).exists());
        assert!(!resume_blob_path(&state_dir, &hash).exists());

        fs::write(resume_blob_path(&state_dir, &hash), b"resume-data").unwrap();
        fs::write(resume_fingerprint_path(&state_dir, &hash), b"not-json").unwrap();
        assert!(load_seed_resume(&state_dir, &hash, &expected).is_none());
        assert!(!resume_blob_path(&state_dir, &hash).exists());
    }

    #[test]
    fn batch_tracker_never_moves_bytes_backwards() {
        let mut tracker = BatchTracker {
            files_total: 2,
            files_done: 0,
            bytes_total: 100,
            bytes_done: 0,
            started: Instant::now(),
        };
        tracker.advance(40);
        assert_eq!(tracker.bytes_done, 40);
        // A retried candidate restarts its local counter at a smaller value;
        // the batch high-water mark must not regress.
        tracker.advance(10);
        assert_eq!(tracker.bytes_done, 40);
        tracker.advance(75);
        assert_eq!(tracker.bytes_done, 75);
        let frame = tracker.progress(Some(0), ProgressScope::File, false);
        assert_eq!(frame.bytes_done, 75);
    }
}

#[cfg(test)]
mod torrent_batch_connection_cap_tests {
    use super::*;

    const MAIN_TOTAL: i64 = 171_549_723;
    const SNAPSHOT_TOTAL: i64 = 121_400;

    #[test]
    fn caps_tiny_bucket_sharing_a_batch_with_a_large_torrent() {
        assert_eq!(
            torrent_connection_cap_for_batch(2, MAIN_TOTAL, true, 64),
            None
        );
        assert_eq!(
            torrent_connection_cap_for_batch(2, SNAPSHOT_TOTAL, true, 64),
            Some(2)
        );
    }

    #[test]
    fn caps_tiny_buckets_up_to_and_including_eight_mib() {
        assert_eq!(torrent_connection_cap_for_batch(2, 1, true, 64), Some(2));
        assert_eq!(
            torrent_connection_cap_for_batch(2, TINY_TORRENT_MAX_BYTES, true, 64),
            Some(2)
        );
        assert_eq!(
            torrent_connection_cap_for_batch(2, TINY_TORRENT_MAX_BYTES + 1, true, 64),
            None
        );
    }

    #[test]
    fn ignores_single_bucket_or_bucket_without_wanted_payload() {
        assert_eq!(
            torrent_connection_cap_for_batch(1, SNAPSHOT_TOTAL, true, 64),
            None
        );
        assert_eq!(
            torrent_connection_cap_for_batch(2, SNAPSHOT_TOTAL, false, 64),
            None
        );
        assert_eq!(torrent_connection_cap_for_batch(2, 0, true, 64), None);
        assert_eq!(torrent_connection_cap_for_batch(2, 0, false, 64), None);
    }

    #[test]
    fn does_not_raise_a_lower_user_connection_limit() {
        assert_eq!(
            torrent_connection_cap_for_batch(2, SNAPSHOT_TOTAL, true, 0),
            None
        );
        assert_eq!(
            torrent_connection_cap_for_batch(2, SNAPSHOT_TOTAL, true, 1),
            None
        );
        assert_eq!(
            torrent_connection_cap_for_batch(2, SNAPSHOT_TOTAL, true, 2),
            Some(2)
        );
    }

    #[test]
    fn caps_each_tiny_bucket_in_a_multi_tiny_batch() {
        let caps: Vec<Option<i32>> = [121_400, 1_048_576, TINY_TORRENT_MAX_BYTES]
            .into_iter()
            .map(|total| torrent_connection_cap_for_batch(3, total, true, 64))
            .collect();
        assert_eq!(caps, vec![Some(2), Some(2), Some(2)]);
    }
}

#[cfg(test)]
mod runtime_settings_tests {
    use super::*;

    #[test]
    fn runtime_settings_match_the_legacy_connection_limit_formula() {
        let default = runtime_settings_for(&Options::default());
        // 64 web seeds x the effective default 8 torrents + 128 = 640.
        assert_eq!(default.connections_limit, 640);
        assert_eq!(default.web_seed_stall_timeout_seconds, 15);

        let explicit = runtime_settings_for(&Options {
            max_web_seed_connections: 50,
            max_parallel_torrents: 10,
            ..Options::default()
        });
        assert_eq!(explicit.connections_limit, 628);

        let unlimited = runtime_settings_for(&Options {
            max_web_seed_connections: 200,
            max_parallel_torrents: 40,
            ..Options::default()
        });
        assert_eq!(unlimited.connections_limit, 4096);

        let single = runtime_settings_for(&Options {
            max_web_seed_connections: 1,
            max_parallel_torrents: 1,
            ..Options::default()
        });
        assert_eq!(single.connections_limit, 512);
    }

    #[test]
    fn magnet_metadata_rejects_empty_invalid_and_timed_out_requests() {
        let root = std::env::temp_dir().join(format!(
            "nodestone-magnet-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("cache");
        let downloads = root.join("downloads");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        let client = Client::open(Config {
            providers: vec![Provider::minecraft()],
            cache_dir: cache,
            download_dir: downloads,
            options: Options {
                enable_dht: Some(false),
                enable_lsd: Some(false),
                request_timeout_seconds: 1,
                ..Options::default()
            },
        })
        .unwrap();
        let cancel = CancelHandle::new();

        let empty = client.fetch_magnet_metadata("   ", &cancel).unwrap_err();
        assert_eq!(empty.code, ErrorCode::TorrentUnavailable);
        assert!(empty.message.contains("magnet link is empty"));

        let invalid = client
            .fetch_magnet_metadata("not a magnet", &cancel)
            .unwrap_err();
        assert_eq!(invalid.code, ErrorCode::TorrentUnavailable);

        let timed_out = client
            .fetch_magnet_metadata(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                &cancel,
            )
            .unwrap_err();
        assert_eq!(timed_out.code, ErrorCode::TorrentUnavailable);
        assert!(timed_out
            .message
            .contains("timed out waiting for torrent metadata"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_directories_are_resolved_once_at_open() {
        let cwd = std::env::current_dir().unwrap();
        let name = format!(
            ".nodestone-relative-path-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let cache = Path::new(&name).join("cache");
        let downloads = Path::new(&name).join("downloads");
        let client = Client::open(Config {
            providers: vec![Provider::minecraft()],
            cache_dir: cache.clone(),
            download_dir: downloads.clone(),
            options: Options::default(),
        })
        .unwrap();

        assert_eq!(client.download_dir(), cwd.join(&downloads));
        assert!(client.download_dir().is_absolute());
        drop(client);
        let _ = fs::remove_dir_all(cwd.join(&name));
    }

    #[test]
    fn upload_while_downloading_blocks_every_network_during_active_downloads() {
        let root = std::env::temp_dir().join(format!(
            "nodestone-upload-policy-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("cache");
        let downloads = root.join("downloads");
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        let client = Client::open(Config {
            providers: vec![Provider::minecraft()],
            cache_dir: cache,
            download_dir: downloads,
            options: Options {
                enable_dht: Some(false),
                enable_lsd: Some(false),
                ..Options::default()
            },
        })
        .unwrap();

        let policy = UploadPolicy {
            upload_while_downloading: false,
            ..UploadPolicy::default()
        };
        client.set_upload_policy(policy).unwrap();
        for cost in [
            NetworkCost::Unmetered,
            NetworkCost::Metered,
            NetworkCost::Unknown,
        ] {
            client.set_network_cost(cost).unwrap();
            let (_flag, guard) = client.register_download_stop("upload-policy-test");
            assert!(
                client.upload_blocked(),
                "upload_while_downloading=false must block while downloading on {cost:?}"
            );
            drop(guard);
            assert!(
                !client.upload_blocked(),
                "the upload block must lift after the download ends on {cost:?}"
            );
        }

        let policy = UploadPolicy {
            upload_while_downloading: true,
            ..policy
        };
        client.set_upload_policy(policy).unwrap();
        let (_flag, guard) = client.register_download_stop("upload-policy-test");
        assert!(!client.upload_blocked());
        drop(guard);
        drop(client);
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tls_bundle_tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nodestone-tls-bundle-{name}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn empty_extra_roots_remove_stale_bundle() {
        let root = temp_dir("empty");
        let state = root.join("session");
        fs::create_dir_all(&state).unwrap();
        let stale = state.join("extra-root-cas.pem");
        fs::write(&stale, b"stale").unwrap();
        assert!(prepare_extra_root_bundle(&[], &state).unwrap().is_none());
        assert!(!stale.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extra_root_files_are_concatenated_in_order() {
        let root = temp_dir("concat");
        let first = root.join("first.pem");
        let second = root.join("second.pem");
        fs::write(&first, b"first\n").unwrap();
        fs::write(&second, b"second").unwrap();
        let state = root.join("session");
        let bundle = prepare_extra_root_bundle(&[first, second], &state)
            .unwrap()
            .expect("bundle path");
        assert_eq!(bundle, state.join("extra-root-cas.pem"));
        assert_eq!(fs::read_to_string(&bundle).unwrap(), "first\nsecond\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn missing_extra_root_file_is_invalid_argument() {
        let root = temp_dir("missing");
        let error = prepare_extra_root_bundle(&[root.join("missing.pem")], &root.join("session"))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        let _ = fs::remove_dir_all(root);
    }
}
