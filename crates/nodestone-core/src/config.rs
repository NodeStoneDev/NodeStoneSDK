//! Client configuration.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A manifest provider: a namespace, the HTTPS endpoints serving its signed
/// manifest, and the minisign public keys that must verify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    /// Namespace id, e.g. `"minecraft"`.
    pub namespace: String,
    /// Manifest source URLs, tried in order.
    pub urls: Vec<String>,
    /// Base64 minisign public keys; a manifest is accepted only if one verifies.
    pub keys: Vec<String>,
    /// Also accept legacy `Ed` signatures over the raw manifest bytes.
    pub allow_legacy_signatures: bool,
}

impl Provider {
    /// The canonical Minecraft provider served by the public Compass endpoint.
    pub fn minecraft() -> Self {
        Provider {
            namespace: "minecraft".to_string(),
            urls: vec!["https://compass.nodest.one".to_string()],
            keys: vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk".to_string()],
            allow_legacy_signatures: false,
        }
    }
}

/// An upload budget in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UploadLimits {
    /// Aggregate upload payload cap in bytes per second (0 = unlimited).
    pub rate_limit: i64,
    /// Maximum payload bytes uploaded per UTC day (0 = unlimited).
    pub daily_limit: i64,
}

impl UploadLimits {
    pub const UNLIMITED: UploadLimits = UploadLimits {
        rate_limit: 0,
        daily_limit: 0,
    };

    pub fn is_unlimited(&self) -> bool {
        self.rate_limit == 0 && self.daily_limit == 0
    }
}

/// What the current network link costs the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkCost {
    /// Not known; callers decide through the upload policy.
    #[default]
    Unknown,
    /// The link is not billed per byte.
    Unmetered,
    /// The link is metered, capped or roaming.
    Metered,
}

impl NetworkCost {
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkCost::Unknown => "unknown",
            NetworkCost::Unmetered => "unmetered",
            NetworkCost::Metered => "metered",
        }
    }
}

/// When seeding and uploading are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadPolicy {
    /// Allow seeding while the link is metered.
    pub seed_on_metered: bool,
    /// Keep uploading while a download is running on a metered link.
    pub upload_while_downloading: bool,
    /// Ask the platform for the link cost when available.
    pub detect_network_cost: bool,
}

impl Default for UploadPolicy {
    fn default() -> Self {
        UploadPolicy {
            seed_on_metered: false,
            upload_while_downloading: true,
            detect_network_cost: true,
        }
    }
}

/// Which HTTP sources a torrent may use as web seeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SourceFilter {
    /// Origin and mirrors both compete.
    #[default]
    Both,
    /// Only mirror prefixes; origin hosts are never contacted.
    MirrorOnly,
    /// Only origin hosts; mirror prefixes are never contacted.
    OriginOnly,
}

impl SourceFilter {
    pub fn label(self) -> &'static str {
        match self {
            SourceFilter::Both => "both",
            SourceFilter::MirrorOnly => "mirror",
            SourceFilter::OriginOnly => "origin",
        }
    }
}

/// How the HTTP client chooses a proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// Use the system proxy configuration discovered by reqwest: proxy
    /// environment variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
    /// `NO_PROXY`) plus the operating system proxy settings (the Windows
    /// registry and macOS system configuration where supported).
    #[default]
    Auto,
    /// Never use a proxy, ignoring all proxy settings.
    Disabled,
    /// Always use [`ProxyConfig::url`], without consulting environment or
    /// system proxy settings.
    Explicit,
}

/// HTTP proxy configuration applied when a client is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    /// Proxy selection mode (default [`ProxyMode::Auto`]).
    pub mode: ProxyMode,
    /// Explicit proxy URL for [`ProxyMode::Explicit`]. Schemes `http`,
    /// `https`, `socks5` and `socks5h` are accepted. Required for `Explicit`
    /// and rejected for other modes.
    pub url: Option<String>,
    /// Comma-separated `no_proxy` exemptions applied to the explicit proxy.
    /// Only accepted with [`ProxyMode::Explicit`]; `Auto` uses the
    /// environment's `NO_PROXY` list instead.
    pub no_proxy: Option<String>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        ProxyConfig {
            mode: ProxyMode::Auto,
            url: None,
            no_proxy: None,
        }
    }
}

/// TLS trust configuration for outgoing HTTPS requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsConfig {
    /// Extra PEM-encoded root certificate files trusted in addition to the
    /// native root store. Each path must exist and contain at least one
    /// valid PEM certificate; client construction fails with
    /// `InvalidArgument` otherwise.
    pub extra_root_certificates: Vec<PathBuf>,
}

/// Tunables passed to the SDK. Zero or unset fields keep the documented
/// defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Enable the DHT for trackerless peer discovery.
    pub enable_dht: Option<bool>,
    /// Enable local service discovery.
    pub enable_lsd: Option<bool>,
    /// Stop at the first usable source instead of racing all of them.
    pub fail_fast: Option<bool>,
    /// First port to try for the libtorrent listen socket (0 = default).
    pub listen_port_start: i32,
    /// Last port to try for the libtorrent listen socket (0 = default).
    pub listen_port_end: i32,
    /// Extra trackers appended to every torrent.
    pub extra_trackers: Vec<String>,
    /// HTTP user agent for manifest/torrent/webseed requests.
    pub user_agent: Option<String>,
    /// Path to persist the libtorrent session resume data between runs.
    pub session_state_path: Option<PathBuf>,
    /// Optional client id string forwarded to the SDK.
    pub client_id: Option<String>,
    /// Max concurrent HTTP web-seed connections per torrent (0 = default 32).
    pub max_web_seed_connections: i32,
    /// Which delivery paths torrents may use.
    pub source_filter: SourceFilter,
    /// Payload-byte-progress window in seconds (0 = default 30; negative
    /// disables the check).
    pub stall_timeout_seconds: i32,
    /// Max torrents downloaded at once within one batch (0 = default 8;
    /// negative means no limit).
    pub max_parallel_torrents: i32,
    /// Upload budget applied when the client is created.
    pub upload_limits: UploadLimits,
    /// Upload/seeding policy applied when the client is created.
    pub upload_policy: UploadPolicy,
    /// HTTP proxy selection applied when the client is opened.
    pub proxy: ProxyConfig,
    /// Extra TLS root certificates applied when the client is opened.
    pub tls: TlsConfig,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            enable_dht: None,
            enable_lsd: None,
            fail_fast: None,
            listen_port_start: 0,
            listen_port_end: 0,
            extra_trackers: Vec::new(),
            user_agent: None,
            session_state_path: None,
            client_id: None,
            max_web_seed_connections: 0,
            source_filter: SourceFilter::Both,
            stall_timeout_seconds: 0,
            max_parallel_torrents: 0,
            upload_limits: UploadLimits::UNLIMITED,
            upload_policy: UploadPolicy::default(),
            proxy: ProxyConfig::default(),
            tls: TlsConfig::default(),
        }
    }
}

/// Everything needed to construct a [`Client`](crate::Client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Manifest providers, consulted in order.
    pub providers: Vec<Provider>,
    /// Directory for cached manifests, torrent metadata and state.
    pub cache_dir: PathBuf,
    /// Directory files are written into.
    pub download_dir: PathBuf,
    /// Session/engine tunables.
    pub options: Options,
}

impl Config {
    /// A config for the public Minecraft provider with the given directories.
    pub fn minecraft(cache_dir: impl Into<PathBuf>, download_dir: impl Into<PathBuf>) -> Self {
        Config {
            providers: vec![Provider::minecraft()],
            cache_dir: cache_dir.into(),
            download_dir: download_dir.into(),
            options: Options::default(),
        }
    }

    pub fn primary_provider(&self) -> Option<&Provider> {
        self.providers.first()
    }
}
