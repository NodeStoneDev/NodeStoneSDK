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
        Self::official_provider("minecraft")
    }

    /// The Fabric loader provider served by the public Compass endpoint.
    ///
    /// The namespace is `modloader_fabric`; its seeds are the Fabric loader
    /// profile, libraries and intermediary for the current stable loader of
    /// each stable Minecraft version.
    pub fn modloader_fabric() -> Self {
        Self::official_provider("modloader_fabric")
    }

    /// The Forge provider served by the public Compass endpoint.
    ///
    /// The namespace is `modloader_forge`; its seeds hold the Forge installer
    /// and the libraries that version needs.
    pub fn modloader_forge() -> Self {
        Self::official_provider("modloader_forge")
    }

    /// The NeoForge provider served by the public Compass endpoint.
    ///
    /// The namespace is `modloader_neoforge`; its seeds hold the NeoForge
    /// installer and the libraries that version needs.
    pub fn modloader_neoforge() -> Self {
        Self::official_provider("modloader_neoforge")
    }

    /// All providers served by the public Compass endpoint: `minecraft` and
    /// the three modloader namespaces, in that order.
    pub fn official() -> Vec<Provider> {
        vec![
            Provider::minecraft(),
            Provider::modloader_fabric(),
            Provider::modloader_forge(),
            Provider::modloader_neoforge(),
        ]
    }

    fn official_provider(namespace: &str) -> Self {
        Provider {
            namespace: namespace.to_string(),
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
    /// Allow piece uploads while a torrent download is running. When false,
    /// piece payload uploads are hard-blocked on every network type for the
    /// duration of the download; downloads are never rate-limited by this.
    /// This does not disable explicit seeding after the download finishes.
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

/// Router port-mapping selection for the libtorrent listening socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NatTraversal {
    /// Do not attempt router port mapping.
    Off,
    /// Try UPnP and NAT-PMP (the default).
    #[default]
    Auto,
    /// UPnP IGD only.
    Upnp,
    /// NAT-PMP only.
    Natpmp,
}

impl NatTraversal {
    pub fn as_str(self) -> &'static str {
        match self {
            NatTraversal::Off => "off",
            NatTraversal::Auto => "auto",
            NatTraversal::Upnp => "upnp",
            NatTraversal::Natpmp => "natpmp",
        }
    }

    pub fn is_enabled(self) -> bool {
        !matches!(self, NatTraversal::Off)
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
    /// `socks5` and `socks5h` are accepted. Required for `Explicit` and
    /// rejected for other modes.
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

/// TLS trust configuration for outgoing HTTPS requests and libtorrent's TLS
/// connections (trackers and web seeds).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsConfig {
    /// Extra PEM-encoded root certificate files trusted in addition to the
    /// native root store. Each path must exist and contain at least one
    /// valid PEM certificate; a file may hold several certificate blocks and
    /// every one of them is trusted. Client construction fails with
    /// `InvalidArgument` otherwise, and the list is fixed when the client is
    /// created (`set_options` cannot change it). Compatibility CA sources —
    /// `NODESTONE_CA_BUNDLE`, `nodestone-ca.pem` beside the Windows SDK
    /// module, and `SSL_CERT_FILE` — are also loaded additively and
    /// best-effort, without affecting this strict validation.
    pub extra_root_certificates: Vec<PathBuf>,
}

/// How downloaded Minecraft files are verified against version metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataVerification {
    /// Never fetch or check version metadata.
    Disabled,
    /// Use Mojang's metadata endpoints only.
    Mojang,
    /// Use BMCLAPI's metadata mirror only.
    Bmclapi,
    /// Try Mojang first and BMCLAPI as the fallback.
    #[default]
    Auto,
}

impl MetadataVerification {
    pub fn as_str(self) -> &'static str {
        match self {
            MetadataVerification::Disabled => "disabled",
            MetadataVerification::Mojang => "mojang",
            MetadataVerification::Bmclapi => "bmclapi",
            MetadataVerification::Auto => "auto",
        }
    }
}

/// Tunables passed to the SDK. Where a value disables a check (0 for the
/// stall windows, 0 for the parallel limit), that is the meaning and not
/// "use the default".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Enable the DHT for trackerless peer discovery.
    pub enable_dht: Option<bool>,
    /// Enable local service discovery.
    pub enable_lsd: Option<bool>,
    /// Stop at the first usable source instead of racing all of them.
    pub fail_fast: Option<bool>,
    /// Resume interrupted direct downloads from a stable partial file
    /// (default `true`; `NODESTONE_RESUME=off` disables it).
    pub resume: Option<bool>,
    /// First port to try for the libtorrent listen socket (0 = OS assigned).
    pub listen_port_start: i32,
    /// Last port to try for the libtorrent listen socket (0 = no range).
    pub listen_port_end: i32,
    /// Extra trackers appended to every torrent.
    pub extra_trackers: Vec<String>,
    /// HTTP user agent for manifest/torrent/webseed requests.
    pub user_agent: Option<String>,
    /// Path to persist the libtorrent session resume data between runs.
    pub session_state_path: Option<PathBuf>,
    /// Optional client id string forwarded to the SDK.
    pub client_id: Option<String>,
    /// Max concurrent HTTP web-seed connections per torrent. Values <= 0 select
    /// the documented default of 64. In a download batch with more than one
    /// wanted torrent, a tiny torrent (known total 1 B..=8 MiB) is capped at 2
    /// total per-torrent connections (HTTP web seeds, ordinary peers and
    /// seeding alike) when this effective limit is at least 2; a lower user
    /// limit is never raised.
    pub max_web_seed_connections: i32,
    /// Session-wide download rate limit in bytes per second for libtorrent
    /// peer and web-seed transfers. 0 means unlimited. Direct HTTP downloads
    /// are not affected.
    pub download_rate_limit: i64,
    /// Allow BitTorrent peer transport (default `true`). When false, no peer
    /// connections are opened or accepted. Tracker, DHT and LSD discovery keep
    /// their own settings.
    pub enable_peers: bool,
    /// Allow HTTP web seeds, including both the torrent's url-list and the
    /// NS-injected web seeds (default `true`). Does not affect direct HTTP
    /// downloads or metadata.
    pub enable_web_seeds: bool,
    /// Allow tracker announces and scrapes (default `true`). When false,
    /// tracker timers and explicit re-announce/scrape paths are suppressed.
    pub enable_trackers: bool,
    /// Which delivery paths torrents may use.
    pub source_filter: SourceFilter,
    /// Router port mapping for the libtorrent listening socket (default
    /// [`NatTraversal::Auto`]).
    pub nat_traversal: NatTraversal,
    /// Payload-byte-progress window in seconds. Zero or negative disables the
    /// check; the default is 30.
    pub stall_timeout_seconds: i32,
    /// Max torrents downloaded at once within one batch. Zero or negative means
    /// no limit; the default is 8.
    pub max_parallel_torrents: i32,
    /// Upload budget applied when the client is created.
    pub upload_limits: UploadLimits,
    /// Upload/seeding policy applied when the client is created.
    pub upload_policy: UploadPolicy,
    /// HTTP proxy selection applied when the client is opened.
    pub proxy: ProxyConfig,
    /// Extra TLS root certificates applied when the client is opened.
    pub tls: TlsConfig,
    /// Manifest cache lifetime in seconds.
    pub manifest_ttl_seconds: i64,
    /// HTTP connect timeout in seconds.
    pub connect_timeout_seconds: i32,
    /// HTTP request timeout in seconds.
    pub request_timeout_seconds: i32,
    /// Largest accepted manifest document in bytes.
    pub max_manifest_bytes: i64,
    /// Largest accepted torrent file in bytes.
    pub max_torrent_bytes: i64,
    /// Maximum number of manifest sources tried per refresh.
    pub max_sources_to_try: i32,
    /// Web-seed stall timeout in seconds.
    pub web_seed_stall_timeout_seconds: i32,
    /// Minimum payload-bytes progress per stall window (see
    /// `web_seed_stall_timeout_seconds`) before a web seed is considered
    /// stalled.
    pub web_seed_stall_rate_bytes: i32,
    /// Seconds a web seed must stay productive before it is kept.
    pub web_seed_dwell_seconds: i32,
    /// Maximum number of stalled web-seed switches per torrent.
    pub web_seed_stall_limit: i32,
    /// Version metadata verification mode.
    pub metadata_verification: MetadataVerification,
    /// Override base URL for version metadata (empty = built-in mirrors).
    pub metadata_base_url: String,
    /// Timeout in seconds for metadata requests.
    pub metadata_timeout_seconds: i32,
    /// Extra Minecraft version ids whose metadata files are verified on
    /// download.
    pub version_metadata_ids: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            enable_dht: None,
            enable_lsd: None,
            fail_fast: None,
            resume: None,
            listen_port_start: 6881,
            listen_port_end: 6891,
            extra_trackers: Vec::new(),
            user_agent: None,
            session_state_path: None,
            client_id: None,
            max_web_seed_connections: 64,
            download_rate_limit: 0,
            enable_peers: true,
            enable_web_seeds: true,
            enable_trackers: true,
            source_filter: SourceFilter::Both,
            nat_traversal: NatTraversal::Auto,
            stall_timeout_seconds: 30,
            max_parallel_torrents: 8,
            upload_limits: UploadLimits::UNLIMITED,
            upload_policy: UploadPolicy::default(),
            proxy: ProxyConfig::default(),
            tls: TlsConfig::default(),
            manifest_ttl_seconds: 60,
            connect_timeout_seconds: 10,
            request_timeout_seconds: 60,
            max_manifest_bytes: 32 * 1024 * 1024,
            max_torrent_bytes: 32 * 1024 * 1024,
            max_sources_to_try: 4,
            web_seed_stall_timeout_seconds: 15,
            web_seed_stall_rate_bytes: 1,
            web_seed_dwell_seconds: 8,
            web_seed_stall_limit: 24,
            metadata_verification: MetadataVerification::Auto,
            metadata_base_url: String::new(),
            metadata_timeout_seconds: 15,
            version_metadata_ids: Vec::new(),
        }
    }
}

impl Options {
    /// Whether DHT is enabled, applying the documented default of `true`.
    pub fn dht_enabled(&self) -> bool {
        self.enable_dht.unwrap_or(true)
    }

    /// Whether local service discovery is enabled (default `false`).
    pub fn lsd_enabled(&self) -> bool {
        self.enable_lsd.unwrap_or(false)
    }

    /// Whether download batches stop at the first failure (default `false`,
    /// matching the documented batch contract: per-item failures stay in the
    /// results and only whole-operation failures are returned as errors).
    pub fn fail_fast_enabled(&self) -> bool {
        self.fail_fast.unwrap_or(false)
    }

    /// Whether interrupted direct downloads resume from their partial file
    /// (default `true`). `NODESTONE_RESUME=off` (or `0`/`false`) disables
    /// resuming regardless of the option.
    pub fn resume_enabled(&self) -> bool {
        let disabled = std::env::var("NODESTONE_RESUME")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "off" | "0" | "false" | "no"
                )
            })
            .unwrap_or(false);
        !disabled && self.resume.unwrap_or(true)
    }

    /// Effective router port-mapping mode. `NODESTONE_NAT=off` (or
    /// `0`/`false`/`no`) forces mapping off regardless of the option.
    pub fn effective_nat_traversal(&self) -> NatTraversal {
        let disabled = std::env::var("NODESTONE_NAT")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "off" | "0" | "false" | "no"
                )
            })
            .unwrap_or(false);
        if disabled {
            NatTraversal::Off
        } else {
            self.nat_traversal
        }
    }

    /// The configured stall timeout (the default is 30 seconds). Values <= 0
    /// disable the check.
    pub fn effective_stall_timeout_seconds(&self) -> i32 {
        self.stall_timeout_seconds
    }

    /// Effective user agent, deriving `NodestoneSDK/<version>` when unset.
    pub fn effective_user_agent(&self) -> String {
        self.user_agent
            .clone()
            .filter(|agent| !agent.trim().is_empty())
            .unwrap_or_else(default_user_agent)
    }

    /// Effective web-seed connection limit (values <= 0 select the 64 default).
    pub fn effective_max_web_seed_connections(&self) -> i32 {
        if self.max_web_seed_connections <= 0 {
            64
        } else {
            self.max_web_seed_connections
        }
    }

    /// Effective parallel torrent limit (values <= 0 mean no limit).
    pub fn effective_max_parallel_torrents(&self) -> Option<i32> {
        if self.max_parallel_torrents > 0 {
            Some(self.max_parallel_torrents)
        } else {
            None
        }
    }
}

/// The default user agent (`NodestoneSDK/<SDK version>`).
pub fn default_user_agent() -> String {
    format!("NodestoneSDK/{}", crate::SDK_VERSION)
}

/// Everything needed to construct a [`Client`](crate::Client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Manifest providers, consulted in order.
    pub providers: Vec<Provider>,
    /// Directory the client owns; its state lives under
    /// `<cache_dir>/.nodestone/` (SQLite database, manifests, metadata cache,
    /// torrent cache and default session state). A relative path is resolved
    /// against the process working directory when the client is opened.
    pub cache_dir: PathBuf,
    /// Directory files are written into. A relative path is resolved against
    /// the process working directory when the client is opened.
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

    /// A config for every public Compass provider: `minecraft` and the three
    /// modloader namespaces (`modloader_fabric`, `modloader_forge`,
    /// `modloader_neoforge`).
    ///
    /// One [`Client`](crate::Client) opened with this config serves original
    /// game files and modloader files alike; listings carry the namespace
    /// they came from.
    pub fn official(cache_dir: impl Into<PathBuf>, download_dir: impl Into<PathBuf>) -> Self {
        Config {
            providers: Provider::official(),
            cache_dir: cache_dir.into(),
            download_dir: download_dir.into(),
            options: Options::default(),
        }
    }

    pub fn primary_provider(&self) -> Option<&Provider> {
        self.providers.first()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_providers_cover_minecraft_and_the_modloader_namespaces() {
        let providers = Provider::official();
        let namespaces: Vec<&str> = providers.iter().map(|p| p.namespace.as_str()).collect();
        assert_eq!(
            namespaces,
            vec![
                "minecraft",
                "modloader_fabric",
                "modloader_forge",
                "modloader_neoforge"
            ]
        );
        for provider in &providers {
            assert_eq!(provider.urls, vec!["https://compass.nodest.one"]);
            assert_eq!(
                provider.keys,
                vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]
            );
            assert!(!provider.allow_legacy_signatures);
        }
    }

    #[test]
    fn modloader_presets_match_the_official_namespaces() {
        assert_eq!(Provider::modloader_fabric().namespace, "modloader_fabric");
        assert_eq!(Provider::modloader_forge().namespace, "modloader_forge");
        assert_eq!(
            Provider::modloader_neoforge().namespace,
            "modloader_neoforge"
        );
        assert_eq!(Provider::modloader_fabric(), Provider::official()[1]);
        assert_eq!(Provider::modloader_forge(), Provider::official()[2]);
        assert_eq!(Provider::modloader_neoforge(), Provider::official()[3]);
    }

    #[test]
    fn official_config_registers_all_four_providers() {
        let config = Config::official("/tmp/nodestone-cache", "/tmp/nodestone-downloads");
        assert_eq!(config.providers, Provider::official());
        assert_eq!(
            config.primary_provider().map(|p| p.namespace.as_str()),
            Some("minecraft")
        );
    }

    #[test]
    fn minecraft_config_still_registers_only_minecraft() {
        let config = Config::minecraft("/tmp/nodestone-cache", "/tmp/nodestone-downloads");
        assert_eq!(config.providers, vec![Provider::minecraft()]);
    }
}
