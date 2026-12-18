//! JSON wire schemas and conversions for the C ABI.

use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use nodestone_core::{
    BatchItem, BatchOutcome, Delivery, Error, ErrorCode, ErrorPhase, NetworkCost, Options,
    Progress, ProgressScope, Provider, ProxyConfig, ProxyMode, SourceFilter, TlsConfig,
    UploadLimits, UploadPolicy,
};

pub(crate) const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const OP_SCHEMA_VERSION: u32 = 1;
pub(crate) const INTERNAL_ERROR_JSON: &str = r#"{"code":99,"code_name":"InternalError","message":"failed to encode JSON","phase":"unknown","orig_url":null,"nsfid":null,"retryable":false}"#;

const FALLBACK_PROGRESS_JSON: &str = r#"{"files_done":0,"files_total":0,"bytes_done":0,"bytes_total":0,"rate":0.0,"upload_rate":0.0,"download_rate":0.0,"num_peers":0,"num_seeds":0,"torrent_count":0,"total_upload":0,"total_download":0,"scope":"batch","item_index":null,"terminal":true}"#;

pub(crate) fn parse_err(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message).with_phase(ErrorPhase::Parse)
}

pub(crate) fn unsupported(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message).with_phase(ErrorPhase::Unknown)
}

pub(crate) fn internal_panic(boundary: &str) -> Error {
    Error::new(
        ErrorCode::InternalError,
        format!("panic caught at {boundary}"),
    )
    .with_phase(ErrorPhase::Unknown)
}

pub(crate) fn internal_serialize(error: serde_json::Error) -> Error {
    Error::new(
        ErrorCode::InternalError,
        format!("failed to encode JSON result: {error}"),
    )
    .with_phase(ErrorPhase::Unknown)
}

pub(crate) fn value_to_json(value: &Value) -> Result<String, Error> {
    serde_json::to_string(value).map_err(internal_serialize)
}

pub(crate) fn error_to_json(error: &Error) -> String {
    let value = json!({
        "code": error.code.as_i32(),
        "code_name": error.code.name(),
        "message": error.message,
        "phase": error.phase.name(),
        "orig_url": error.orig_url,
        "nsfid": error.nsfid,
        "retryable": error.retryable,
    });
    value_to_json(&value).unwrap_or_else(|_| INTERNAL_ERROR_JSON.to_string())
}

pub(crate) fn phase_from_name(name: &str) -> ErrorPhase {
    match name {
        "parse" => ErrorPhase::Parse,
        "http" => ErrorPhase::Http,
        "io" => ErrorPhase::Io,
        "engine" => ErrorPhase::Engine,
        "verify" => ErrorPhase::Verify,
        _ => ErrorPhase::Unknown,
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpEnvelope {
    pub(crate) op: String,
    #[serde(default)]
    pub(crate) args: Value,
    #[serde(default)]
    pub(crate) schema_version: Option<u32>,
}

pub(crate) fn parse_op_envelope(text: &str) -> Result<OpEnvelope, Error> {
    let envelope: OpEnvelope = serde_json::from_str(text)
        .map_err(|error| parse_err(format!("invalid operation JSON: {error}")))?;
    if envelope.op.is_empty() {
        return Err(parse_err("operation name is empty"));
    }
    if envelope.op.len() > 128 {
        return Err(parse_err("operation name exceeds 128 bytes"));
    }
    if let Some(version) = envelope.schema_version {
        if version != OP_SCHEMA_VERSION {
            return Err(parse_err(format!(
                "unsupported schema_version {version}; expected {OP_SCHEMA_VERSION}"
            )));
        }
    }
    Ok(envelope)
}

pub(crate) fn parse_args<T: DeserializeOwned>(op: &str, args: Value) -> Result<T, Error> {
    let args = if args.is_null() {
        Value::Object(Map::new())
    } else {
        args
    };
    serde_json::from_value(args)
        .map_err(|error| parse_err(format!("invalid arguments for operation '{op}': {error}")))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigWire {
    cache_dir: PathBuf,
    download_dir: PathBuf,
    #[serde(default)]
    providers: Vec<ProviderWire>,
    #[serde(default)]
    options: Option<OptionsWire>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderWire {
    pub(crate) namespace: String,
    pub(crate) urls: Vec<String>,
    pub(crate) keys: Vec<String>,
    #[serde(default)]
    pub(crate) allow_legacy_signatures: bool,
}

impl ProviderWire {
    pub(crate) fn into_provider(self) -> Provider {
        Provider {
            namespace: self.namespace,
            urls: self.urls,
            keys: self.keys,
            allow_legacy_signatures: self.allow_legacy_signatures,
        }
    }

    fn from_provider(provider: &Provider) -> Self {
        ProviderWire {
            namespace: provider.namespace.clone(),
            urls: provider.urls.clone(),
            keys: provider.keys.clone(),
            allow_legacy_signatures: provider.allow_legacy_signatures,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceFilterWire {
    Both,
    Mirror,
    Origin,
}

impl From<SourceFilterWire> for SourceFilter {
    fn from(value: SourceFilterWire) -> Self {
        match value {
            SourceFilterWire::Both => SourceFilter::Both,
            SourceFilterWire::Mirror => SourceFilter::MirrorOnly,
            SourceFilterWire::Origin => SourceFilter::OriginOnly,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UploadLimitsWire {
    rate_limit: i64,
    daily_limit: i64,
}

impl UploadLimitsWire {
    fn into_limits(self) -> Result<UploadLimits, Error> {
        if self.rate_limit < 0 || self.daily_limit < 0 {
            return Err(parse_err("upload limits must not be negative"));
        }
        Ok(UploadLimits {
            rate_limit: self.rate_limit,
            daily_limit: self.daily_limit,
        })
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProxyModeWire {
    Auto,
    Disabled,
    Explicit,
}

impl From<ProxyModeWire> for ProxyMode {
    fn from(value: ProxyModeWire) -> Self {
        match value {
            ProxyModeWire::Auto => ProxyMode::Auto,
            ProxyModeWire::Disabled => ProxyMode::Disabled,
            ProxyModeWire::Explicit => ProxyMode::Explicit,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProxyConfigWire {
    mode: Option<ProxyModeWire>,
    url: Option<String>,
    no_proxy: Option<String>,
}

impl ProxyConfigWire {
    fn into_proxy_config(self) -> ProxyConfig {
        ProxyConfig {
            mode: self.mode.map(ProxyMode::from).unwrap_or(ProxyMode::Auto),
            url: self.url,
            no_proxy: self.no_proxy,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TlsConfigWire {
    extra_root_certificates: Vec<PathBuf>,
}

impl TlsConfigWire {
    fn into_tls_config(self) -> TlsConfig {
        TlsConfig {
            extra_root_certificates: self.extra_root_certificates,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OptionsWire {
    enable_dht: Option<bool>,
    enable_lsd: Option<bool>,
    fail_fast: Option<bool>,
    listen_port_start: i32,
    listen_port_end: i32,
    extra_trackers: Vec<String>,
    user_agent: Option<String>,
    session_state_path: Option<PathBuf>,
    client_id: Option<String>,
    max_web_seed_connections: i32,
    source_filter: Option<SourceFilterWire>,
    stall_timeout_seconds: i32,
    max_parallel_torrents: i32,
    upload_limits: Option<UploadLimitsWire>,
    upload_policy: Option<UploadPolicy>,
    proxy: Option<ProxyConfigWire>,
    tls: Option<TlsConfigWire>,
}

impl OptionsWire {
    fn into_options(self) -> Result<Options, Error> {
        let upload_limits = match self.upload_limits {
            Some(limits) => limits.into_limits()?,
            None => UploadLimits::default(),
        };
        if self.max_web_seed_connections < 0 {
            return Err(parse_err("max_web_seed_connections must not be negative"));
        }
        Ok(Options {
            enable_dht: self.enable_dht,
            enable_lsd: self.enable_lsd,
            fail_fast: self.fail_fast,
            listen_port_start: self.listen_port_start,
            listen_port_end: self.listen_port_end,
            extra_trackers: self.extra_trackers,
            user_agent: self.user_agent,
            session_state_path: self.session_state_path,
            client_id: self.client_id,
            max_web_seed_connections: self.max_web_seed_connections,
            source_filter: self
                .source_filter
                .map(SourceFilter::from)
                .unwrap_or(SourceFilter::Both),
            stall_timeout_seconds: self.stall_timeout_seconds,
            max_parallel_torrents: self.max_parallel_torrents,
            upload_limits,
            upload_policy: self.upload_policy.unwrap_or_default(),
            proxy: self
                .proxy
                .map(ProxyConfigWire::into_proxy_config)
                .unwrap_or_default(),
            tls: self
                .tls
                .map(TlsConfigWire::into_tls_config)
                .unwrap_or_default(),
        })
    }
}

fn validate_path(label: &str, path: &Path) -> Result<(), Error> {
    if path.as_os_str().is_empty() {
        return Err(parse_err(format!("{label} must not be empty")));
    }
    if path.to_string_lossy().contains('\0') {
        return Err(parse_err(format!("{label} must not contain a NUL byte")));
    }
    Ok(())
}

fn validate_provider(provider: &Provider) -> Result<(), Error> {
    if provider.namespace.trim().is_empty() {
        return Err(parse_err("provider namespace is empty"));
    }
    if provider.urls.is_empty() {
        return Err(parse_err(format!(
            "provider '{}' has no manifest URL",
            provider.namespace
        )));
    }
    if provider.keys.is_empty() {
        return Err(parse_err(format!(
            "provider '{}' has no verification key",
            provider.namespace
        )));
    }
    Ok(())
}

pub(crate) fn parse_config(text: &str) -> Result<nodestone_core::Config, Error> {
    let wire: ConfigWire = serde_json::from_str(text)
        .map_err(|error| parse_err(format!("invalid config JSON: {error}")))?;
    validate_path("cache_dir", &wire.cache_dir)?;
    validate_path("download_dir", &wire.download_dir)?;
    let options = match wire.options {
        Some(options) => options.into_options()?,
        None => Options::default(),
    };
    let mut providers = Vec::with_capacity(wire.providers.len());
    for provider in wire.providers {
        let provider = provider.into_provider();
        validate_provider(&provider)?;
        providers.push(provider);
    }
    Ok(nodestone_core::Config {
        providers,
        cache_dir: wire.cache_dir,
        download_dir: wire.download_dir,
        options,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmptyArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRequestWire {
    pub(crate) nsfid_or_url: String,
    #[serde(default)]
    pub(crate) target_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DownloadFilesArgs {
    pub(crate) requests: Vec<FileRequestWire>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FetchFilesArgs {
    pub(crate) urls: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetFileArgs {
    pub(crate) nsfid_or_url: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetFilesArgs {
    pub(crate) inputs: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetTorrentArgs {
    pub(crate) torrenthash: String,
    #[serde(default)]
    pub(crate) target_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetTorrentForUrlArgs {
    pub(crate) orig_url: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeedTorrentArgs {
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) content_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeedVersionArgs {
    pub(crate) version_json: String,
    #[serde(default)]
    pub(crate) seed_dir: Option<String>,
    #[serde(default)]
    pub(crate) assets_dir: Option<String>,
    #[serde(default)]
    pub(crate) libraries_dir: Option<String>,
    #[serde(default)]
    pub(crate) fetch_missing_metadata: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TorrentHashArgs {
    pub(crate) torrenthash: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetUploadLimitsArgs {
    pub(crate) rate_limit: i64,
    pub(crate) daily_limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkCostArgs {
    pub(crate) network_cost: NetworkCost,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderAtArgs {
    pub(crate) index: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderRevisionArgs {
    pub(crate) namespace: String,
}

pub(crate) fn batch_outcome_json(outcome: BatchOutcome) -> Result<Value, Error> {
    let mut results = Vec::with_capacity(outcome.results.len());
    for item in outcome.results {
        match item {
            BatchItem::File(file) => {
                let mut value = serde_json::to_value(&file).map_err(internal_serialize)?;
                if let Some(object) = value.as_object_mut() {
                    object.insert("ok".to_string(), Value::Bool(true));
                }
                results.push(value);
            }
            BatchItem::Failure(failure) => {
                let mut value = serde_json::to_value(&failure).map_err(internal_serialize)?;
                if let Some(object) = value.as_object_mut() {
                    object.insert("ok".to_string(), Value::Bool(false));
                }
                results.push(value);
            }
        }
    }
    Ok(json!({ "results": results }))
}

pub(crate) fn provider_json(provider: &Provider) -> Result<Value, Error> {
    serde_json::to_value(ProviderWire::from_provider(provider)).map_err(internal_serialize)
}

pub(crate) fn delivery_json(delivery: &Delivery) -> Value {
    let meta = serde_json::to_value(&delivery.meta).unwrap_or(Value::Null);
    json!({
        "kind": if delivery.local_path.is_some() { "direct_file" } else { "torrent" },
        "meta": meta,
        "local_path": delivery.local_path,
    })
}

#[derive(Debug, Serialize)]
struct ProgressWire {
    files_done: i32,
    files_total: i32,
    bytes_done: i64,
    bytes_total: i64,
    rate: f64,
    upload_rate: f64,
    download_rate: f64,
    num_peers: i32,
    num_seeds: i32,
    torrent_count: i32,
    total_upload: i64,
    total_download: i64,
    scope: ProgressScope,
    item_index: Option<usize>,
    terminal: bool,
}

impl From<Progress> for ProgressWire {
    fn from(progress: Progress) -> Self {
        ProgressWire {
            files_done: progress.files_done,
            files_total: progress.files_total,
            bytes_done: progress.bytes_done,
            bytes_total: progress.bytes_total,
            rate: progress.rate,
            upload_rate: progress.upload_rate,
            download_rate: progress.download_rate,
            num_peers: progress.num_peers,
            num_seeds: progress.num_seeds,
            torrent_count: progress.torrent_count,
            total_upload: progress.total_upload,
            total_download: progress.total_download,
            scope: progress.scope,
            item_index: progress.item_index,
            terminal: progress.terminal,
        }
    }
}

/// Wraps the C progress callback and guarantees exactly one terminal frame.
pub(crate) struct ProgressEmitter {
    callback: Option<extern "C" fn(user: *mut c_void, progress_json: *const c_char)>,
    user: *mut c_void,
    fallback_scope: ProgressScope,
    last: Option<Progress>,
    terminal_sent: bool,
}

impl ProgressEmitter {
    pub(crate) fn new(
        callback: Option<extern "C" fn(user: *mut c_void, progress_json: *const c_char)>,
        user: *mut c_void,
        fallback_scope: ProgressScope,
    ) -> Self {
        ProgressEmitter {
            callback,
            user,
            fallback_scope,
            last: None,
            terminal_sent: false,
        }
    }

    pub(crate) fn emit(&mut self, progress: Progress) {
        let Some(callback) = self.callback else {
            return;
        };
        if self.terminal_sent {
            return;
        }
        if progress.terminal {
            self.terminal_sent = true;
        }
        self.last = Some(progress);
        let payload = serde_json::to_string(&ProgressWire::from(progress))
            .unwrap_or_else(|_| FALLBACK_PROGRESS_JSON.to_owned());
        if let Ok(text) = CString::new(payload) {
            callback(self.user, text.as_ptr());
        } else {
            let fallback =
                CString::new(FALLBACK_PROGRESS_JSON).unwrap_or_else(|_| CString::default());
            self.terminal_sent = true;
            callback(self.user, fallback.as_ptr());
        }
    }

    pub(crate) fn finish(&mut self) {
        if self.callback.is_none() || self.terminal_sent {
            return;
        }
        let mut progress = self.last.unwrap_or(Progress {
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
            scope: self.fallback_scope,
            item_index: None,
            terminal: false,
        });
        progress.scope = self.fallback_scope;
        progress.item_index = None;
        progress.terminal = true;
        self.emit(progress);
    }
}

impl Drop for ProgressEmitter {
    fn drop(&mut self) {
        // If a core panic unwinds past the explicit finish() call, still make
        // a best-effort attempt to deliver the terminal progress frame.
        self.finish();
    }
}

/// Reads a NUL-terminated C string during a callback. Kept here for callers
/// that want to validate callback payloads in Rust tests.
#[allow(dead_code)]
pub(crate) unsafe fn c_str_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(str::to_owned)
}
