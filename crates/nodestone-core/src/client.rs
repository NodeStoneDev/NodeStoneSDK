//! High-level client facade.
//!
//! Blocking calls perform one operation and invoke progress on the caller's
//! thread. The first vertical slice implements manifest refresh, direct-file
//! download and torrent listing; torrent engine operations are added in later
//! slices without changing the callback contract.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nodestone_engine::{
    AddTorrentOptions, EngineError, Session, SessionConfig, TorrentId, TorrentState, TorrentStatus,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cancel::CancelHandle;
use crate::config::{Config, NetworkCost, Options, Provider, UploadLimits, UploadPolicy};
use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::http::{DownloadSpec, HttpClient};
use crate::protocol::manifest::{
    Delivery as ManifestDelivery, DeliveryKind as ManifestDeliveryKind, Manifest,
};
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
    FileFailure, FileOutcome, FileRequest, LogEvent, Progress, ProgressScope, SeedState,
    SeedStatus, SeedVersionOptions, SeedVersionResult, TorrentFile, TorrentListing, TorrentMeta,
};
use crate::util::{base64_decode, to_hex};

/// Manifest freshness window. A cached manifest is used for this long before
/// a resolve triggers a refresh.
const MANIFEST_TTL_SECONDS: i64 = 900;
fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

type LogSink = Arc<dyn Fn(LogEvent) + Send + Sync>;
type ProviderFetchResult = Result<(Manifest, Vec<u8>)>;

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
    if options.stall_timeout_seconds < 0 {
        None
    } else {
        let seconds = if options.stall_timeout_seconds == 0 {
            30
        } else {
            options.stall_timeout_seconds as u64
        };
        Some(Duration::from_secs(seconds))
    }
}

fn storage_error(context: &str, error: std::io::Error) -> Error {
    let code = match error.kind() {
        std::io::ErrorKind::StorageFull => ErrorCode::DiskFull,
        _ => ErrorCode::StorageFailure,
    };
    Error::new(code, format!("{context}: {error}")).with_phase(ErrorPhase::Io)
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
        .map(|meta| meta.is_file() && meta.len() > 0 && meta.len() <= 32 * 1024 * 1024)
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
    if destination.exists() {
        if let Err(error) = fs::remove_file(destination) {
            let _ = fs::remove_file(&temporary);
            return Err(storage_error("cannot replace the destination file", error));
        }
    }
    if let Err(error) = fs::rename(&temporary, destination) {
        let _ = fs::remove_file(&temporary);
        return Err(storage_error(
            "cannot move the completed file into place",
            error,
        ));
    }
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
            Component::Normal(part) => result.push(part),
            _ => return None,
        }
    }
    Some(result)
}

fn url_file_name(url: &str) -> String {
    let before_query = url.split(['?', '#']).next().unwrap_or(url);
    let segment = before_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let safe = make_portable_segment(segment.as_bytes());
    String::from_utf8_lossy(&safe).into_owned()
}

fn orig_url_from_url_nsfid(nsfid: &str) -> Option<String> {
    let encoded = nsfid.strip_prefix("url:")?;
    let bytes = base64_decode(encoded)?;
    String::from_utf8(bytes).ok()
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

struct BatchTracker {
    files_total: i32,
    files_done: i32,
    bytes_total: i64,
    bytes_done: i64,
    started: Instant,
}

impl BatchTracker {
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
}

struct ResolvedTorrent {
    row: NsciRow,
    meta: TorrentMeta,
    file_index: u32,
    relative: String,
    expected_size: i64,
    orig_url: Option<String>,
}

enum PreparedFile {
    Direct(ResolvedDirect),
    Torrent(ResolvedTorrent),
}

struct RegistryState {
    providers: Vec<ProviderState>,
    manifest: Option<Manifest>,
}

struct SeedEntry {
    id: TorrentId,
    name: String,
    explicit_paused: bool,
    policy_paused: bool,
    last_activity: Instant,
    last_wanted_done: u64,
    last_uploaded: u64,
    last_downloaded: u64,
    accounted_upload: u64,
}

/// One SDK client bound to a cache directory, download directory and provider
/// list. Calls take `&self`; the SQLite connection, provider registry and
/// upload budget have their own short-lived locks, and no lock is held while
/// a network transfer or user callback runs. Callbacks run inline on the
/// caller's thread.
pub struct Client {
    config: Config,
    options: Options,
    store: Store,
    http: HttpClient,
    registry: Mutex<RegistryState>,
    refresh_gate: Mutex<()>,
    upload_limits: Mutex<UploadLimits>,
    engine: Mutex<Option<Arc<Session>>>,
    seeds: Mutex<BTreeMap<String, SeedEntry>>,
    network_cost: Mutex<NetworkCost>,
    upload_policy: Mutex<UploadPolicy>,
    log_sink: Mutex<Option<LogSink>>,
}

impl Client {
    /// Opens a client, creating the cache directories and replaying cached
    /// manifests. Cached state is used without network access during open.
    pub fn open(config: Config) -> Result<Client> {
        validate_options(&config.options)?;
        let store = Store::open(&config.cache_dir)?;
        let user_agent = config.options.user_agent.as_deref();
        // Any negative value disables the HTTP read-stall timeout. Zero
        // selects the documented 30 second default, matching the seeding
        // stall detector.
        let stall = if config.options.stall_timeout_seconds < 0 {
            None
        } else {
            let seconds = if config.options.stall_timeout_seconds == 0 {
                30
            } else {
                config.options.stall_timeout_seconds as u64
            };
            Some(std::time::Duration::from_secs(seconds))
        };
        let http = HttpClient::with_config(
            user_agent,
            stall,
            &config.options.proxy,
            &config.options.tls,
        )?;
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
        let manifest = union_manifest(&providers);
        if let Some(manifest) = &manifest {
            let _ = store.apply_manifest(manifest);
        }
        Ok(Client {
            config,
            options,
            store,
            http,
            registry: Mutex::new(RegistryState {
                providers,
                manifest,
            }),
            refresh_gate: Mutex::new(()),
            upload_limits: Mutex::new(upload_limits),
            engine: Mutex::new(None),
            seeds: Mutex::new(BTreeMap::new()),
            network_cost: Mutex::new(NetworkCost::Unknown),
            upload_policy: Mutex::new(upload_policy),
            log_sink: Mutex::new(None),
        })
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

    pub fn options(&self) -> &Options {
        &self.options
    }

    pub fn provider_count(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .len()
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
        if provider.namespace.trim().is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "provider namespace is empty",
            ));
        }
        if provider.urls.is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "provider has no manifest URL",
            ));
        }
        if provider.keys.is_empty() {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "provider has no verification key",
            ));
        }
        let mut state = ProviderState::new(provider.clone());
        load_cached(&self.store, &self.http, &mut state);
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
        let manifest = union_manifest(&registry.providers);
        if let Some(manifest) = &manifest {
            self.store.apply_manifest(manifest)?;
        }
        registry.manifest = manifest;
        Ok(())
    }

    pub fn provider_revision(&self, namespace: &str) -> Result<i64> {
        self.registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .iter()
            .find(|state| state.provider.namespace == namespace)
            .map(|state| state.revision)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "provider namespace is not configured"))
    }

    pub fn local_revision(&self) -> i64 {
        let registry = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .manifest
            .as_ref()
            .map(|manifest| manifest.revision)
            .or_else(|| registry.providers.iter().map(|state| state.revision).max())
            .unwrap_or(-1)
    }

    pub fn set_upload_limits(&self, limits: UploadLimits) -> Result<()> {
        if limits.rate_limit < 0 || limits.daily_limit < 0 {
            return Err(Error::new(
                ErrorCode::InvalidArgument,
                "upload limits must not be negative",
            ));
        }
        *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = limits;
        self.sync_upload_rate()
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
        *self
            .upload_policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = policy;
        self.apply_upload_policy();
        self.sync_upload_rate()
    }

    pub fn network_cost(&self) -> NetworkCost {
        *self
            .network_cost
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_network_cost(&self, cost: NetworkCost) -> Result<()> {
        *self
            .network_cost
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = cost;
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

    fn effective_upload_rate(&self) -> u64 {
        let limits = *self
            .upload_limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let spent = limits.daily_limit > 0 && self.uploaded_today() >= limits.daily_limit;
        if spent {
            return 1;
        }
        let cost = self.network_cost();
        let policy = self.upload_policy();
        if cost == NetworkCost::Metered && !policy.upload_while_downloading {
            return 1;
        }
        limits.rate_limit.max(0) as u64
    }

    fn sync_upload_rate(&self) -> Result<()> {
        let session = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(session) = session {
            let rate = self.effective_upload_rate();
            session
                .set_upload_rate_limit(rate)
                .map_err(|error| engine_failure("cannot apply the upload rate limit", error, ""))?;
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
        // Only refresh operations contend with each other. A long refresh
        // still never blocks an unrelated direct download or metadata read.
        let _refresh_guard = self
            .refresh_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .providers
            .clone();
        let mut any_ok = false;
        let mut last_error: Option<Error> = None;
        let mut results: Vec<(usize, ProviderFetchResult)> = Vec::new();
        for (index, state) in snapshot.iter().enumerate() {
            let local_revision = state.revision;
            let fetched = fetch_provider(
                &self.http,
                &self.store,
                &state.provider,
                local_revision,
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
            return Err(last_error.unwrap_or_else(|| {
                Error::new(
                    ErrorCode::NoUsableSource,
                    "no manifest provider is configured",
                )
            }));
        }
        let merged = union_manifest(&registry.providers);
        if let Some(manifest) = merged {
            self.store.apply_manifest(&manifest)?;
            registry.manifest = Some(manifest);
        }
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
        Ok(revision)
    }

    fn ensure_manifest_fresh(&self, cancel: &CancelHandle) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(Error::new(ErrorCode::Cancelled, "download cancelled"));
        }
        let fetched_at = self.store.get_revision_fetched_at().unwrap_or(0);
        let was_empty = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .manifest
            .is_none();
        let stale = was_empty || now_secs().saturating_sub(fetched_at) >= MANIFEST_TTL_SECONDS;
        if !stale {
            return Ok(());
        }
        match self.refresh_manifest_with_cancel(cancel) {
            Ok(_) => Ok(()),
            Err(error) if error.code == ErrorCode::Cancelled => Err(error),
            Err(error) if was_empty => Err(error),
            Err(_) => Ok(()),
        }
    }

    /// Lists every torrent advertised by the active manifest union.
    pub fn list_torrents(&self) -> Result<Vec<TorrentListing>> {
        let manifest = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .manifest
            .clone();
        let Some(manifest) = manifest else {
            return Ok(Vec::new());
        };
        let mut listings = Vec::with_capacity(manifest.torrents.len());
        for (hash, entry) in &manifest.torrents {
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
        Ok(listings)
    }

    /// Resolves a file identifier or URL to its cache row, refreshing the
    /// manifest when the identifier is not yet known.
    fn resolve(&self, nsfid: &str, cancel: &CancelHandle) -> Result<NsciRow> {
        if let Some(row) = self.store.lookup(nsfid)? {
            let _ = self.ensure_manifest_fresh(cancel);
            if let Some(fresh) = self.store.lookup(nsfid)? {
                return Ok(fresh);
            }
            return Ok(row);
        }

        let mut direct_hash: Option<String> = None;
        if let Some(hash) = nsfid.strip_prefix("sha256:") {
            if hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                direct_hash = Some(hash.to_ascii_lowercase());
            }
        }
        self.ensure_manifest_fresh(cancel)?;
        if let Some(row) = self.store.lookup(nsfid)? {
            return Ok(row);
        }
        if let Some(hash) = direct_hash {
            if self.direct_source(&hash, None).is_some() {
                return Ok(NsciRow {
                    nsfid: nsfid.to_string(),
                    torrenthash: hash,
                    rel_path: None,
                    orig_url: None,
                });
            }
        }
        Err(Error::new(
            ErrorCode::NotFound,
            "no cached or published file matches the identifier",
        )
        .with_nsfid(nsfid))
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
                    format!(
                        "file {} is published as a torrent; torrent downloads are not enabled in this pre-release yet",
                        row.torrenthash
                    ),
                )
                .with_nsfid(&row.nsfid)
            })?;
        Ok(ResolvedDirect {
            row,
            delivery,
            expected_size,
            orig_url,
        })
    }

    fn resolve_torrent(&self, row: &NsciRow, cancel: &CancelHandle) -> Result<ResolvedTorrent> {
        check_cancel(cancel)?;
        let orig_url = row
            .orig_url
            .clone()
            .or_else(|| orig_url_from_url_nsfid(&row.nsfid));
        let delivery = self.get_torrent_internal(&row.torrenthash, "", Some(row), cancel)?;
        let file = row
            .rel_path
            .as_deref()
            .and_then(|relative| {
                delivery
                    .meta
                    .files
                    .iter()
                    .find(|file| !file.pad_file && file.rel_path == relative)
            })
            .or_else(|| {
                delivery.meta.files.iter().find(|file| {
                    !file.pad_file && file.nsfid.as_deref() == Some(row.nsfid.as_str())
                })
            })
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
            meta: delivery.meta,
            file_index,
            relative,
            expected_size,
            orig_url,
        })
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
        mut progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<BatchOutcome> {
        let cancel = cancel.unwrap_or_default();
        let mut finished_count = 0usize;
        let mut total_count = 0usize;
        let mut prepared: Vec<Option<PreparedFile>> = Vec::with_capacity(requests.len());
        let mut failures_at: Vec<Option<FileFailure>> = vec![None; requests.len()];
        let mut bytes_total = 0i64;

        for (index, request) in requests.iter().enumerate() {
            check_cancel(&cancel)?;
            total_count += 1;
            let input = request.nsfid_or_url.trim();
            let nsfid = match nsfid_from_url_or_id(input) {
                Ok(value) => value,
                Err(error) => {
                    failures_at[index] = Some(failure_from_error(input, input, &error));
                    finished_count += 1;
                    prepared.push(None);
                    continue;
                }
            };
            let row = match self.resolve(&nsfid, &cancel) {
                Ok(row) => row,
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => {
                    failures_at[index] = Some(failure_from_error(input, &nsfid, &error));
                    finished_count += 1;
                    prepared.push(None);
                    continue;
                }
            };
            match self.resolve_direct(row.clone(), input, &cancel) {
                Ok(resolved) => {
                    bytes_total = bytes_total.saturating_add(direct_expected_bytes(&resolved));
                    prepared.push(Some(PreparedFile::Direct(resolved)));
                }
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) if error.code == ErrorCode::TorrentUnavailable => {
                    match self.resolve_torrent(&row, &cancel) {
                        Ok(resolved) => {
                            bytes_total = bytes_total.saturating_add(resolved.expected_size);
                            prepared.push(Some(PreparedFile::Torrent(resolved)));
                        }
                        Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                        Err(error) => {
                            failures_at[index] = Some(failure_from_error(input, &nsfid, &error));
                            finished_count += 1;
                            prepared.push(None);
                        }
                    }
                }
                Err(error) => {
                    failures_at[index] = Some(failure_from_error(input, &nsfid, &error));
                    finished_count += 1;
                    prepared.push(None);
                }
            }
        }

        let mut tracker = BatchTracker {
            files_total: total_count as i32,
            files_done: finished_count as i32,
            bytes_total,
            bytes_done: 0,
            started: Instant::now(),
        };
        let mut results: Vec<BatchItem> = Vec::with_capacity(requests.len());
        for (index, request) in requests.iter().enumerate() {
            check_cancel(&cancel)?;
            if let Some(error) = failures_at[index].take() {
                results.push(BatchItem::Failure(error));
                if let Some(callback) = progress.as_deref_mut() {
                    callback(tracker.progress(Some(index), ProgressScope::File, false));
                }
                continue;
            }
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
            let downloaded = match resolved {
                PreparedFile::Direct(resolved) => self.download_one(
                    request,
                    resolved,
                    index,
                    &mut tracker,
                    &mut progress,
                    &cancel,
                ),
                PreparedFile::Torrent(resolved) => self.download_torrent_file(
                    request,
                    resolved,
                    index,
                    &mut tracker,
                    &mut progress,
                    &cancel,
                ),
            };
            match downloaded {
                Ok(outcome) => {
                    tracker.files_done += 1;
                    results.push(BatchItem::File(outcome));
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
                        callback(tracker.progress(Some(index), ProgressScope::File, false));
                    }
                }
            }
        }

        if let Some(callback) = progress {
            callback(tracker.progress(None, ProgressScope::Batch, true));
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
        Ok(BatchOutcome { results })
    }

    fn download_one(
        &self,
        request: &FileRequest,
        resolved: ResolvedDirect,
        index: usize,
        tracker: &mut BatchTracker,
        progress: &mut Option<&mut dyn FnMut(Progress)>,
        cancel: &CancelHandle,
    ) -> Result<FileOutcome> {
        check_cancel(cancel)?;
        let destination = self.direct_target_path(&resolved.row, request.target_path.as_deref())?;
        let hash = resolved.row.torrenthash.to_ascii_lowercase();
        let base_bytes = tracker.bytes_done;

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
                        tracker.bytes_done = tracker.bytes_done.saturating_add(size);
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
                save_atomic(&destination, &payload)?;
                let size = payload.len() as i64;
                self.record_direct(&hash, size, &destination)?;
                tracker.bytes_done = base_bytes.saturating_add(size);
                if let Some(callback) = progress.as_deref_mut() {
                    callback(tracker.progress(Some(index), ProgressScope::File, false));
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
                let spec = DownloadSpec {
                    max_bytes: None,
                    exact_size: (resolved.expected_size >= 0)
                        .then_some(resolved.expected_size as u64),
                    sha256: Some(hash.clone()),
                };
                let mut last_error: Option<Error> = None;
                let mut succeeded: Option<u64> = None;
                for candidate in &resolved.delivery.urls {
                    check_cancel(cancel)?;
                    let mut callback = progress.as_deref_mut();
                    let http_result = self.http.download_to_file(
                        candidate,
                        &destination,
                        &spec,
                        cancel,
                        |done, _total| {
                            tracker.bytes_done = base_bytes.saturating_add(done as i64);
                            if let Some(callback) = callback.as_deref_mut() {
                                callback(tracker.progress(Some(index), ProgressScope::File, false));
                            }
                        },
                    );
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
                let size = match succeeded {
                    Some(size) => size,
                    None => {
                        return Err(last_error.unwrap_or_else(|| {
                            Error::new(
                                ErrorCode::DownloadFailed,
                                "all direct URL candidates failed",
                            )
                            .with_phase(ErrorPhase::Http)
                            .with_nsfid(&resolved.row.nsfid)
                        }))
                    }
                };
                self.record_direct(&hash, size as i64, &destination)?;
                tracker.bytes_done = base_bytes.saturating_add(size as i64);
            }
            ManifestDeliveryKind::Magnetic => {
                return Err(Error::new(
                    ErrorCode::TorrentUnavailable,
                    "file is delivered as a torrent magnet; torrent downloads are not enabled in this pre-release yet",
                )
                .with_phase(ErrorPhase::Engine)
                .with_nsfid(&resolved.row.nsfid));
            }
        }

        Ok(FileOutcome {
            nsfid: resolved.row.nsfid,
            local_path: destination.to_string_lossy().into_owned(),
            orig_url: resolved.orig_url,
            torrenthash: Some(hash),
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
        let _ = request;
        check_cancel(cancel)?;
        let destination = self.torrent_target_path(
            &resolved.row,
            &resolved.relative,
            request.target_path.as_deref(),
        )?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                storage_error("cannot create the torrent download directory", error)
            })?;
        }
        let session = self.engine()?;
        let torrent_bytes = fs::read(&resolved.meta.torrent_file).map_err(|error| {
            Error::new(
                ErrorCode::StorageFailure,
                format!(
                    "cannot read cached torrent {}: {error}",
                    resolved.meta.torrent_file
                ),
            )
            .with_phase(ErrorPhase::Engine)
            .with_nsfid(&resolved.row.nsfid)
        })?;
        let mut options = AddTorrentOptions::new(&self.config.download_dir);
        options.selected_files = Some(vec![resolved.file_index]);
        options.force_recheck = true;
        options.renames = vec![(resolved.file_index, destination.clone())];
        let id: TorrentId = session
            .add_torrent(&torrent_bytes, &options)
            .map_err(|error| {
                engine_failure(
                    "cannot add torrent to the engine",
                    error,
                    &resolved.row.nsfid,
                )
            })?;

        let base_bytes = tracker.bytes_done;
        let expected = resolved.expected_size;
        let stall_limit = if self.options.stall_timeout_seconds < 0 {
            None
        } else {
            let seconds = if self.options.stall_timeout_seconds == 0 {
                30
            } else {
                self.options.stall_timeout_seconds as u64
            };
            Some(Duration::from_secs(seconds))
        };
        let mut last_emit: Option<Instant> = None;
        let mut last_activity = Instant::now();
        let mut last_wanted_done = 0u64;

        let outcome = (|| -> Result<()> {
            loop {
                check_cancel(cancel)?;
                let status = session.torrent_status(&id).map_err(|error| {
                    engine_failure("cannot read torrent status", error, &resolved.row.nsfid)
                })?;
                if status.errc != 0 {
                    return Err(Error::new(
                        ErrorCode::DownloadFailed,
                        format!("libtorrent reported torrent error {}", status.errc),
                    )
                    .with_phase(ErrorPhase::Engine)
                    .with_nsfid(&resolved.row.nsfid));
                }
                let wanted_done = status.total_wanted_done.min(status.total_wanted);
                let completed = status.is_finished
                    || status.is_seeding
                    || (status.total_wanted > 0 && wanted_done >= status.total_wanted);
                let fraction = if status.total_wanted > 0 {
                    wanted_done as f64 / status.total_wanted as f64
                } else if completed {
                    1.0
                } else {
                    0.0
                };
                let estimated = if completed {
                    expected
                } else if expected > 0 {
                    (expected as f64 * fraction).round() as i64
                } else {
                    0
                };
                let clamped = if expected >= 0 {
                    estimated.clamp(0, expected)
                } else {
                    estimated.max(0)
                };
                let bytes_done = base_bytes.saturating_add(clamped);
                if bytes_done != tracker.bytes_done {
                    tracker.bytes_done = bytes_done;
                    if let Some(callback) = progress.as_deref_mut() {
                        let due = last_emit
                            .map(|at| at.elapsed() >= Duration::from_millis(100))
                            .unwrap_or(true);
                        if due || completed {
                            callback(tracker.progress(Some(index), ProgressScope::File, false));
                            last_emit = Some(Instant::now());
                        }
                    }
                }

                let downloading = matches!(
                    status.state,
                    TorrentState::Downloading | TorrentState::DownloadingMetadata
                );
                if !downloading {
                    last_activity = Instant::now();
                    last_wanted_done = status.total_wanted_done;
                } else if status.total_wanted_done > last_wanted_done {
                    last_wanted_done = status.total_wanted_done;
                    last_activity = Instant::now();
                } else if let Some(limit) = stall_limit {
                    if last_activity.elapsed() >= limit {
                        return Err(Error::new(
                            ErrorCode::DownloadFailed,
                            format!(
                                "torrent download stalled without payload progress for {} seconds",
                                limit.as_secs()
                            ),
                        )
                        .with_phase(ErrorPhase::Engine)
                        .with_nsfid(&resolved.row.nsfid));
                    }
                }

                if completed {
                    // libtorrent can report a finished torrent just before the disk
                    // thread materialises/renames the final file.
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        if let Ok(metadata) = fs::metadata(&destination) {
                            if expected < 0 || metadata.len() as i64 == expected {
                                break;
                            }
                        }
                        if Instant::now() >= deadline {
                            return Err(Error::new(
                                ErrorCode::DownloadFailed,
                                format!(
                                    "torrent finished but did not write {} bytes to {}",
                                    expected,
                                    destination.display()
                                ),
                            )
                            .with_phase(ErrorPhase::Verify)
                            .with_nsfid(&resolved.row.nsfid));
                        }
                        check_cancel(cancel)?;
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        })();
        let _ = session.remove_torrent(&id, false);
        outcome?;

        let metadata = fs::metadata(&destination).map_err(|error| {
            Error::new(
                ErrorCode::DownloadFailed,
                format!(
                    "torrent completed without creating {}: {error}",
                    destination.display()
                ),
            )
            .with_phase(ErrorPhase::Verify)
            .with_nsfid(&resolved.row.nsfid)
        })?;
        let size = metadata.len() as i64;
        if expected >= 0 && size != expected {
            return Err(Error::new(
                ErrorCode::IntegrityFailure,
                format!("torrent file is {size} bytes, expected {expected} bytes"),
            )
            .with_phase(ErrorPhase::Verify)
            .with_nsfid(&resolved.row.nsfid));
        }
        tracker.bytes_done = base_bytes.saturating_add(size.max(0));
        if let Some(callback) = progress.as_deref_mut() {
            callback(tracker.progress(Some(index), ProgressScope::File, false));
        }
        Ok(FileOutcome {
            nsfid: resolved.row.nsfid,
            local_path: destination.to_string_lossy().into_owned(),
            orig_url: resolved.orig_url,
            torrenthash: Some(resolved.row.torrenthash.to_ascii_lowercase()),
        })
    }

    /// Fetches files by URL or identifier.
    pub fn fetch_files(
        &self,
        urls: &[String],
        progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<BatchOutcome> {
        let requests: Vec<FileRequest> = urls
            .iter()
            .map(|url| FileRequest {
                nsfid_or_url: url.clone(),
                target_path: None,
            })
            .collect();
        self.download_files(&requests, progress, cancel)
    }

    /// Returns the local path for one file, downloading it when it is not
    /// already present. Torrent-only files currently return an explicit
    /// unsupported error.
    pub fn get_file(&self, nsfid_or_url: &str) -> Result<String> {
        let request = FileRequest {
            nsfid_or_url: nsfid_or_url.to_string(),
            target_path: None,
        };
        let outcome = self.download_files(&[request], None, None)?;
        match outcome.results.into_iter().next() {
            Some(BatchItem::File(file)) => Ok(file.local_path),
            Some(BatchItem::Failure(error)) => Err(Error::new(
                ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::InternalError),
                error.message,
            )
            .with_nsfid(&error.nsfid_or_url)),
            None => Err(Error::new(
                ErrorCode::InternalError,
                "download returned no result",
            )),
        }
    }

    pub fn get_files(&self, inputs: &[String]) -> Result<BatchOutcome> {
        self.fetch_files(inputs, None, None)
    }

    fn engine(&self) -> Result<Arc<Session>> {
        let mut guard = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = guard.as_ref() {
            return Ok(Arc::clone(session));
        }
        let config = SessionConfig {
            download_dir: self.config.download_dir.clone(),
            state_dir: Some(self.session_state_dir()),
            user_agent: self.options.user_agent.clone(),
            extra_trackers: self.options.extra_trackers.clone(),
            listen_port_start: self.options.listen_port_start.max(0) as u16,
            listen_port_end: self.options.listen_port_end.max(0) as u16,
            enable_dht: self.options.enable_dht.unwrap_or(true),
            enable_lsd: self.options.enable_lsd.unwrap_or(false),
            upload_rate_limit: self.effective_upload_rate(),
            source_filter: match self.options.source_filter {
                crate::config::SourceFilter::Both => 0,
                crate::config::SourceFilter::MirrorOnly => 1,
                crate::config::SourceFilter::OriginOnly => 2,
            },
            max_web_seed_connections: self.options.max_web_seed_connections,
        };
        let session = Session::new(&config)
            .map_err(|error| Error::new(ErrorCode::InternalError, error.to_string()))?;
        let session = Arc::new(session);
        *guard = Some(Arc::clone(&session));
        Ok(session)
    }

    fn session_state_dir(&self) -> PathBuf {
        self.options
            .session_state_path
            .clone()
            .unwrap_or_else(|| self.config.cache_dir.join("session"))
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
                for url in &delivery.urls {
                    check_cancel(cancel)?;
                    match self.http.get(url, 32 * 1024 * 1024, cancel) {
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
                return Err(Error::new(
                    ErrorCode::TorrentUnavailable,
                    "torrent is magnet-only; metadata is not available yet",
                ))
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

    fn get_torrent_internal(
        &self,
        torrenthash: &str,
        target: &str,
        row_hint: Option<&NsciRow>,
        cancel: &CancelHandle,
    ) -> Result<PublicDelivery> {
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
        self.get_torrent_internal(torrenthash, "", None, &CancelHandle::new())
    }

    pub fn get_torrent_with_target(
        &self,
        torrenthash: &str,
        target: &str,
    ) -> Result<PublicDelivery> {
        self.get_torrent_internal(torrenthash, target, None, &CancelHandle::new())
    }

    pub fn get_torrent_for_url(&self, orig_url: &str) -> Result<PublicDelivery> {
        let nsfid = nsfid_from_url(orig_url)?;
        let row = self.resolve(&nsfid, &CancelHandle::new())?;
        self.get_torrent_internal(&row.torrenthash, "", Some(&row), &CancelHandle::new())
    }

    pub fn seed_status(&self) -> Result<Vec<SeedStatus>> {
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
        let stall_limit = seed_stall_limit(&self.options);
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

    /// Snapshot one seeded torrent. Compatibility helper for callers that
    /// track a specific hash (the 0.4 wrapper returned one `SeedStatus`).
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

        let save_path = absolute_path(&self.config.download_dir)?;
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
        if status.total_upload >= entry.accounted_upload {
            let delta = status.total_upload - entry.accounted_upload;
            if delta > 0 {
                let day = utc_day_now();
                let _ = self.store.add_uploaded_bytes(day, delta);
                let _ = self.sync_upload_rate();
            }
            entry.accounted_upload = status.total_upload;
        } else {
            entry.accounted_upload = status.total_upload;
        }
    }

    pub fn seed_torrent(&self, path: &str, content_path: Option<&str>) -> Result<String> {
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
        let session = self.engine()?;
        let (save_path, renames) = self.seed_targets(&parsed, content_path)?;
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
        let id = session
            .add_torrent(&bytes, &options)
            .map_err(|error| engine_failure("cannot add torrent for seeding", error, &hash))?;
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
                accounted_upload: 0,
            },
        );
        drop(seeds);
        self.emit_log(0, format!("seeding {} ({})", parsed.name, hash));
        Ok(hash)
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
        let cancel = cancel.unwrap_or_default();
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
            match self
                .http
                .get(&metadata.asset_index_url, 16 * 1024 * 1024, &cancel)
            {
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
                                accounted_upload: 0,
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
        mut progress: Option<&mut dyn FnMut(Progress)>,
        cancel: Option<CancelHandle>,
    ) -> Result<()> {
        let hash = torrenthash.trim().to_ascii_lowercase();
        let cancel = cancel.unwrap_or_default();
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
        let stall_limit = seed_stall_limit(&self.options);
        loop {
            check_cancel(&cancel)?;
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
        let hash = torrenthash.trim().to_ascii_lowercase();
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = seeds.remove(&hash) else {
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
        Ok(())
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
        Ok(size_of(&self.config.cache_dir))
    }
}

fn validate_options(options: &Options) -> Result<()> {
    if options.listen_port_start < 0 || options.listen_port_end < 0 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "listen ports must not be negative",
        ));
    }
    if options.listen_port_start > 0
        && options.listen_port_end > 0
        && options.listen_port_start > options.listen_port_end
    {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "listen_port_start must not exceed listen_port_end",
        ));
    }
    if options.max_web_seed_connections < 0 {
        return Err(Error::new(
            ErrorCode::InvalidArgument,
            "max_web_seed_connections must not be negative",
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
    for path in &paths[1..] {
        let mut keep = 0usize;
        for (left, right) in prefix.iter().zip(path.components()) {
            let same = match (left, right) {
                (Component::Prefix(a), Component::Prefix(b)) => a
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()),
                (Component::RootDir, Component::RootDir) => true,
                (Component::CurDir, Component::CurDir) => true,
                (Component::ParentDir, Component::ParentDir) => true,
                (Component::Normal(a), Component::Normal(b)) => a
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.to_string_lossy()),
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
    let code = match error {
        EngineError::InvalidArgument(_) => ErrorCode::InvalidArgument,
        EngineError::InvalidTorrent(_) => ErrorCode::TorrentInvalid,
        EngineError::NotFound(_) => ErrorCode::TorrentUnavailable,
        _ => ErrorCode::DownloadFailed,
    };
    Error::new(code, format!("{context}: {error}"))
        .with_phase(ErrorPhase::Engine)
        .with_nsfid(nsfid)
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
            accounted_upload: 0,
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
}
