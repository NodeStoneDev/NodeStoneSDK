//! JSON wire schemas and conversions for the C ABI.

use std::collections::HashSet;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use nodestone_core::{
    BatchItem, BatchOutcome, Delivery, Error, ErrorCode, ErrorPhase, MetadataVerification,
    NatTraversal, NetworkCost, Options, Progress, ProgressScope, Provider, ProxyConfig, ProxyMode,
    SourceFilter, TlsConfig, UploadLimits, UploadPolicy,
};

pub(crate) const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const OP_SCHEMA_VERSION: u32 = 1;
pub(crate) const INTERNAL_ERROR_JSON: &str = r#"{"code":99,"code_name":"InternalError","message":"failed to encode JSON","phase":"unknown","orig_url":null,"nsfid":null,"retryable":false,"local_revision":-1}"#;

const FALLBACK_PROGRESS_JSON: &str = r#"{"files_done":0,"files_total":0,"bytes_done":0,"bytes_total":0,"rate":0.0,"upload_rate":0.0,"download_rate":0.0,"num_peers":0,"num_seeds":0,"torrent_count":0,"total_upload":0,"total_download":0,"scope":"batch","item_index":null,"current_nsfid":null,"terminal":true}"#;

pub(crate) fn parse_err(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message).with_phase(ErrorPhase::Parse)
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

pub(crate) fn error_to_json(error: &Error, local_revision: i64) -> String {
    let value = json!({
        "code": error.code.as_i32(),
        "code_name": error.code.name(),
        "message": error.message,
        "phase": error.phase.name(),
        "orig_url": error.orig_url,
        "nsfid": error.nsfid,
        "retryable": error.retryable,
        "local_revision": local_revision,
    });
    value_to_json(&value).unwrap_or_else(|_| INTERNAL_ERROR_JSON.to_string())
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

#[derive(Debug, Clone, Copy)]
enum SourceFilterWire {
    Both,
    Mirror,
    Origin,
}

impl<'de> Deserialize<'de> for SourceFilterWire {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "both" | "origin_and_mirrors" | "originandmirrors" | "all" => Ok(Self::Both),
                "mirror" | "mirror_only" | "mirrors_only" | "mirrorsonly" => Ok(Self::Mirror),
                "origin" | "origin_only" | "originonly" => Ok(Self::Origin),
                other => Err(serde::de::Error::custom(format!(
                    "unknown source_filter '{other}'; expected both, mirror or origin"
                ))),
            },
            Value::Number(number) => match number.as_i64() {
                Some(0 | 1) => Ok(Self::Both),
                Some(2) => Ok(Self::Mirror),
                Some(3) => Ok(Self::Origin),
                _ => Err(serde::de::Error::custom(format!(
                    "unknown source_filter {number}; expected 1 (both), 2 (mirror) or 3 (origin)"
                ))),
            },
            other => Err(serde::de::Error::custom(format!(
                "source_filter must be a string or numeric enum value, got {other}"
            ))),
        }
    }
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

impl SourceFilterWire {
    fn wire_value(value: SourceFilter) -> i32 {
        match value {
            SourceFilter::Both => 1,
            SourceFilter::MirrorOnly => 2,
            SourceFilter::OriginOnly => 3,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum MetadataVerificationWire {
    Disabled,
    Mojang,
    Bmclapi,
    Auto,
}

impl<'de> Deserialize<'de> for MetadataVerificationWire {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
                "disabled" | "off" | "none" => Ok(Self::Disabled),
                "mojang" => Ok(Self::Mojang),
                "bmclapi" => Ok(Self::Bmclapi),
                "auto" => Ok(Self::Auto),
                other => Err(serde::de::Error::custom(format!(
                    "unknown metadata_verification '{other}'; expected disabled, mojang, bmclapi or auto"
                ))),
            },
            Value::Number(number) => match number.as_i64() {
                Some(0 | 4) => Ok(Self::Auto),
                Some(1) => Ok(Self::Disabled),
                Some(2) => Ok(Self::Mojang),
                Some(3) => Ok(Self::Bmclapi),
                _ => Err(serde::de::Error::custom(format!(
                    "unknown metadata_verification {number}; expected 1 (disabled), 2 (mojang), 3 (bmclapi) or 4 (auto)"
                ))),
            },
            other => Err(serde::de::Error::custom(format!(
                "metadata_verification must be a string or numeric enum value, got {other}"
            ))),
        }
    }
}

impl From<MetadataVerificationWire> for MetadataVerification {
    fn from(value: MetadataVerificationWire) -> Self {
        match value {
            MetadataVerificationWire::Disabled => MetadataVerification::Disabled,
            MetadataVerificationWire::Mojang => MetadataVerification::Mojang,
            MetadataVerificationWire::Bmclapi => MetadataVerification::Bmclapi,
            MetadataVerificationWire::Auto => MetadataVerification::Auto,
        }
    }
}

impl MetadataVerificationWire {
    fn wire_value(value: MetadataVerification) -> i32 {
        match value {
            MetadataVerification::Disabled => 1,
            MetadataVerification::Mojang => 2,
            MetadataVerification::Bmclapi => 3,
            MetadataVerification::Auto => 4,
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
    resume: Option<bool>,
    listen_port_start: Option<i32>,
    listen_port_end: Option<i32>,
    extra_trackers: Option<Vec<String>>,
    user_agent: Option<String>,
    session_state_path: Option<PathBuf>,
    client_id: Option<String>,
    max_web_seed_connections: Option<i32>,
    download_rate_limit: Option<i64>,
    enable_peers: Option<bool>,
    enable_web_seeds: Option<bool>,
    enable_trackers: Option<bool>,
    source_filter: Option<SourceFilterWire>,
    nat_traversal: Option<NatTraversal>,
    stall_timeout_seconds: Option<i32>,
    max_parallel_torrents: Option<i32>,
    upload_limits: Option<UploadLimitsWire>,
    upload_policy: Option<UploadPolicy>,
    proxy: Option<ProxyConfigWire>,
    tls: Option<TlsConfigWire>,
    manifest_ttl_seconds: Option<i64>,
    connect_timeout_seconds: Option<i32>,
    request_timeout_seconds: Option<i32>,
    max_manifest_bytes: Option<i64>,
    max_torrent_bytes: Option<i64>,
    max_sources_to_try: Option<i32>,
    web_seed_stall_timeout_seconds: Option<i32>,
    web_seed_stall_rate_bytes: Option<i32>,
    web_seed_dwell_seconds: Option<i32>,
    web_seed_stall_limit: Option<i32>,
    metadata_verification: Option<MetadataVerificationWire>,
    metadata_base_url: Option<String>,
    metadata_timeout_seconds: Option<i32>,
    version_metadata_ids: Option<Vec<String>>,
}

impl OptionsWire {
    fn apply_to(self, base: Options) -> Result<Options, Error> {
        let mut options = base;
        if let Some(value) = self.enable_dht {
            options.enable_dht = Some(value);
        }
        if let Some(value) = self.enable_lsd {
            options.enable_lsd = Some(value);
        }
        if let Some(value) = self.fail_fast {
            options.fail_fast = Some(value);
        }
        if let Some(value) = self.resume {
            options.resume = Some(value);
        }
        if let Some(value) = self.listen_port_start {
            options.listen_port_start = value;
        }
        if let Some(value) = self.listen_port_end {
            options.listen_port_end = value;
        }
        if let Some(value) = self.extra_trackers {
            options.extra_trackers = value;
        }
        if let Some(value) = self.user_agent {
            options.user_agent = Some(value);
        }
        if let Some(value) = self.session_state_path {
            options.session_state_path = Some(value);
        }
        if let Some(value) = self.client_id {
            options.client_id = Some(value);
        }
        if let Some(value) = self.max_web_seed_connections {
            options.max_web_seed_connections = value;
        }
        if let Some(value) = self.download_rate_limit {
            options.download_rate_limit = value;
        }
        if let Some(value) = self.enable_peers {
            options.enable_peers = value;
        }
        if let Some(value) = self.enable_web_seeds {
            options.enable_web_seeds = value;
        }
        if let Some(value) = self.enable_trackers {
            options.enable_trackers = value;
        }
        if let Some(value) = self.source_filter {
            options.source_filter = SourceFilter::from(value);
        }
        if let Some(value) = self.nat_traversal {
            options.nat_traversal = value;
        }
        if let Some(value) = self.stall_timeout_seconds {
            options.stall_timeout_seconds = value;
        }
        if let Some(value) = self.max_parallel_torrents {
            options.max_parallel_torrents = value;
        }
        if let Some(limits) = self.upload_limits {
            options.upload_limits = limits.into_limits()?;
        }
        if let Some(policy) = self.upload_policy {
            options.upload_policy = policy;
        }
        if let Some(proxy) = self.proxy {
            options.proxy = proxy.into_proxy_config();
        }
        if let Some(tls) = self.tls {
            options.tls = tls.into_tls_config();
        }
        if let Some(value) = self.manifest_ttl_seconds {
            options.manifest_ttl_seconds = value;
        }
        if let Some(value) = self.connect_timeout_seconds {
            options.connect_timeout_seconds = value;
        }
        if let Some(value) = self.request_timeout_seconds {
            options.request_timeout_seconds = value;
        }
        if let Some(value) = self.max_manifest_bytes {
            options.max_manifest_bytes = value;
        }
        if let Some(value) = self.max_torrent_bytes {
            options.max_torrent_bytes = value;
        }
        if let Some(value) = self.max_sources_to_try {
            options.max_sources_to_try = value;
        }
        if let Some(value) = self.web_seed_stall_timeout_seconds {
            // 0 keeps the current/default value, a negative value disables
            // the stall switch, and positive values are bounded so a caller
            // passing milliseconds cannot effectively disable the guard.
            if value > 0 {
                options.web_seed_stall_timeout_seconds = value.min(3600);
            } else if value < 0 {
                options.web_seed_stall_timeout_seconds = 0;
            }
        }
        if let Some(value) = self.web_seed_stall_rate_bytes {
            if value > 0 {
                options.web_seed_stall_rate_bytes = value.min(1024 * 1024);
            }
        }
        if let Some(value) = self.web_seed_dwell_seconds {
            if value > 0 {
                options.web_seed_dwell_seconds = value.min(3600);
            }
        }
        if let Some(value) = self.web_seed_stall_limit {
            if value > 0 {
                options.web_seed_stall_limit = value.min(256);
            }
        }
        if let Some(value) = self.metadata_verification {
            options.metadata_verification = MetadataVerification::from(value);
        }
        if let Some(value) = self.metadata_base_url {
            options.metadata_base_url = value;
        }
        if let Some(value) = self.metadata_timeout_seconds {
            options.metadata_timeout_seconds = value;
        }
        if let Some(value) = self.version_metadata_ids {
            options.version_metadata_ids = value;
        }

        if options.max_web_seed_connections < 0 {
            return Err(parse_err("max_web_seed_connections must not be negative"));
        }
        if !(0..=i32::MAX as i64).contains(&options.download_rate_limit) {
            return Err(parse_err(
                "download_rate_limit must be within 0..=2147483647",
            ));
        }
        // C ABI callers use zero for "default" on these numeric knobs, while
        // core treats non-positive values as disabled/unlimited. Normalize
        // before handing options to core; negative values keep their meaning.
        if options.max_web_seed_connections == 0 {
            options.max_web_seed_connections = 64;
        }
        if options.stall_timeout_seconds == 0 {
            options.stall_timeout_seconds = 30;
        }
        if options.max_parallel_torrents == 0 {
            options.max_parallel_torrents = 8;
        }
        // Zero means "use the default port" on the wire. Normalize before the
        // range check so a start above the defaulted end is rejected instead
        // of slipping through as an unset value.
        if options.listen_port_start == 0 {
            options.listen_port_start = 6881;
        }
        if options.listen_port_end == 0 {
            options.listen_port_end = 6891;
        }
        if options.listen_port_start < 0 || options.listen_port_end < 0 {
            return Err(parse_err("listen ports must not be negative"));
        }
        if options.listen_port_start > 0
            && options.listen_port_end > 0
            && options.listen_port_start > options.listen_port_end
        {
            return Err(parse_err(
                "listen_port_start must not exceed listen_port_end",
            ));
        }
        Ok(options)
    }

    fn into_options(self) -> Result<Options, Error> {
        self.apply_to(Options::default())
    }
}

/// Applies an already-parsed options object to `base`.
pub(crate) fn apply_options_patch(value: Value, base: Options) -> Result<Options, Error> {
    let wire: OptionsWire = serde_json::from_value(value)
        .map_err(|error| parse_err(format!("invalid options JSON: {error}")))?;
    wire.apply_to(base)
}

fn path_json(path: &Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

fn optional_string_json(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::String(text.clone()),
        None => Value::Null,
    }
}

/// Emits every option field back in the same vocabulary `options_json` accepts.
pub(crate) fn options_to_json(options: &Options) -> Value {
    let upload_policy = serde_json::to_value(options.upload_policy).unwrap_or(Value::Null);
    json!({
        "manifest_ttl_seconds": options.manifest_ttl_seconds,
        "connect_timeout_seconds": options.connect_timeout_seconds,
        "request_timeout_seconds": options.request_timeout_seconds,
        "max_manifest_bytes": options.max_manifest_bytes,
        "max_torrent_bytes": options.max_torrent_bytes,
        "max_sources_to_try": options.max_sources_to_try,
        "session_state_path": options.session_state_path.as_deref().map(path_json).unwrap_or(Value::Null),
        "listen_port_start": options.listen_port_start,
        "listen_port_end": options.listen_port_end,
        "extra_trackers": options.extra_trackers,
        "enable_dht": options.dht_enabled(),
        "enable_lsd": options.lsd_enabled(),
        "download_rate_limit": options.download_rate_limit,
        "enable_peers": options.enable_peers,
        "enable_web_seeds": options.enable_web_seeds,
        "enable_trackers": options.enable_trackers,
        "max_web_seed_connections": options.effective_max_web_seed_connections(),
        "source_filter": SourceFilterWire::wire_value(options.source_filter),
        "nat_traversal": options.nat_traversal.as_str(),
        "stall_timeout_seconds": options.effective_stall_timeout_seconds(),
        "max_parallel_torrents": options.effective_max_parallel_torrents().unwrap_or(-1),
        "upload_limits": {
            "rate_limit": options.upload_limits.rate_limit,
            "daily_limit": options.upload_limits.daily_limit,
        },
        "upload_policy": upload_policy,
        "fail_fast": options.fail_fast_enabled(),
        "user_agent": options.effective_user_agent(),
        "client_id": optional_string_json(&options.client_id),
        "metadata_verification": MetadataVerificationWire::wire_value(options.metadata_verification),
        "metadata_base_url": options.metadata_base_url,
        "metadata_timeout_seconds": options.metadata_timeout_seconds,
        "version_metadata_ids": options.version_metadata_ids,
        "web_seed_stall_timeout_seconds": options.web_seed_stall_timeout_seconds,
        "web_seed_stall_rate_bytes": options.web_seed_stall_rate_bytes,
        "web_seed_dwell_seconds": options.web_seed_dwell_seconds,
        "web_seed_stall_limit": options.web_seed_stall_limit,
        "proxy": {
            "mode": match options.proxy.mode {
                ProxyMode::Auto => "auto",
                ProxyMode::Disabled => "disabled",
                ProxyMode::Explicit => "explicit",
            },
            "url": optional_string_json(&options.proxy.url),
            "no_proxy": optional_string_json(&options.proxy.no_proxy),
        },
        "tls": {
            "extra_root_certificates": options
                .tls
                .extra_root_certificates
                .iter()
                .map(|path| path_json(path))
                .collect::<Vec<_>>(),
        },
    })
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
    if wire.providers.is_empty() {
        return Err(parse_err("at least one provider must be registered"));
    }
    let mut namespaces = HashSet::new();
    for provider in wire.providers {
        let provider = provider.into_provider();
        validate_provider(&provider)?;
        if !namespaces.insert(provider.namespace.clone()) {
            return Err(parse_err(format!(
                "two providers share the namespace '{}'",
                provider.namespace
            )));
        }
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
pub(crate) struct DownloadRateLimitArgs {
    pub(crate) rate_limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DownloadThreadsArgs {
    pub(crate) threads: i32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SwitchArgs {
    pub(crate) enabled: bool,
}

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
    #[serde(default)]
    pub(crate) version_metadata_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FetchFilesArgs {
    pub(crate) urls: Vec<String>,
    #[serde(default)]
    pub(crate) version_metadata_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetFileArgs {
    pub(crate) nsfid_or_url: String,
    #[serde(default)]
    pub(crate) target_path: Option<String>,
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
    pub(crate) save_path: Option<String>,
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
pub(crate) struct ServiceSeedArgs {
    pub(crate) torrenthash: String,
    #[serde(default)]
    pub(crate) run_for_ms: Option<i32>,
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
    let BatchOutcome {
        results: items,
        files_verified,
        files_unverifiable,
    } = outcome;
    let mut results = Vec::with_capacity(items.len());
    for item in items {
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
    Ok(json!({
        "results": results,
        "files_verified": files_verified,
        "files_unverifiable": files_unverifiable,
    }))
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
    current_nsfid: Option<String>,
    terminal: bool,
}

impl ProgressWire {
    fn from_progress(progress: Progress, current_nsfid: Option<String>) -> Self {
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
            current_nsfid,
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
    item_nsfids: Vec<Option<String>>,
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
            item_nsfids: Vec::new(),
            terminal_sent: false,
        }
    }

    pub(crate) fn set_item_nsfids(&mut self, inputs: Vec<String>) {
        self.item_nsfids = inputs
            .into_iter()
            .map(|input| progress_nsfid_for_input(&input))
            .collect();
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
        let current_nsfid = if progress.terminal {
            None
        } else {
            progress
                .item_index
                .and_then(|index| self.item_nsfids.get(index).cloned().flatten())
        };
        let payload = serde_json::to_string(&ProgressWire::from_progress(progress, current_nsfid))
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

fn progress_nsfid_for_input(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = trimmed.strip_prefix("url:").unwrap_or(trimmed);
    if url.starts_with("http://") || url.starts_with("https://") {
        return nodestone_core::protocol::url::nsfid_from_url(url).ok();
    }
    if let Some(nsfid) = trimmed.strip_prefix("nsfid:") {
        return (!nsfid.is_empty()).then(|| nsfid.to_owned());
    }
    Some(trimmed.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listen_ports_normalize_zero_before_validation() {
        let options = apply_options_patch(
            json!({"listen_port_start": 0, "listen_port_end": 0}),
            Options::default(),
        )
        .expect("default ports");
        assert_eq!(options.listen_port_start, 6881);
        assert_eq!(options.listen_port_end, 6891);

        let options = apply_options_patch(
            json!({"listen_port_start": 0, "listen_port_end": 7000}),
            Options::default(),
        )
        .expect("start falls back to 6881");
        assert_eq!(options.listen_port_start, 6881);
        assert_eq!(options.listen_port_end, 7000);

        let result = apply_options_patch(
            json!({"listen_port_start": 7000, "listen_port_end": 0}),
            Options::default(),
        );
        assert!(
            result.is_err(),
            "a start above the defaulted end must be rejected"
        );
    }

    #[test]
    fn nat_traversal_defaults_to_auto_and_roundtrips() {
        let options = Options::default();
        assert_eq!(options.nat_traversal, NatTraversal::Auto);
        let json = options_to_json(&options);
        assert_eq!(json["nat_traversal"], "auto");
        let patched = apply_options_patch(json!({"nat_traversal": "upnp"}), Options::default())
            .expect("nat_traversal is a valid option");
        assert_eq!(patched.nat_traversal, NatTraversal::Upnp);
        assert!(
            apply_options_patch(json!({"nat_traversal": "bogus"}), Options::default()).is_err()
        );
    }

    #[test]
    fn batch_outcome_json_carries_verification_tallies() {
        let value = batch_outcome_json(BatchOutcome {
            results: Vec::new(),
            files_verified: 4,
            files_unverifiable: 2,
        })
        .expect("batch outcome json");
        assert_eq!(
            value,
            json!({
                "results": [],
                "files_verified": 4,
                "files_unverifiable": 2,
            })
        );
    }
}
