//! Configuration for a Nodestone [`Client`](crate::Client).

use std::path::PathBuf;

/// A manifest provider: a namespace, the HTTPS endpoints serving its signed
/// manifest, and the minisign public keys that must verify it.
#[derive(Debug, Clone)]
pub struct Provider {
    /// Namespace id, e.g. `"minecraft"`.
    pub namespace: String,
    /// Manifest source URLs, tried in order.
    pub urls: Vec<String>,
    /// Base64 minisign public keys; a manifest is accepted only if one verifies.
    pub keys: Vec<String>,
    /// Also accept legacy `Ed` signatures over the raw manifest bytes.
    ///
    /// NCP v0.11 signs the prehashed `ED` form only. This exists for the window
    /// in which a provider is still migrating its signing pipeline; leaving it
    /// off is the safer default, because the legacy form does not bind the
    /// manifest through a prehash and is what an attacker with a stale key
    /// would produce.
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

/// An upload budget, in the same units the SDK counts in.
///
/// The SDK keeps one counter per UTC day and reports it back through
/// [`Client::uploaded_today`](crate::Client::uploaded_today). Launchers should
/// display that number rather than tallying uploads themselves: two counters
/// always drift, and the SDK's is the one that actually gates the transfer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UploadLimits {
    /// Aggregate upload payload cap in bytes per second (0 = unlimited).
    pub rate_limit: i64,
    /// Maximum payload bytes uploaded per UTC day (0 = unlimited).
    pub daily_limit: i64,
}

impl UploadLimits {
    /// No cap at all, which is what the SDK does by default.
    pub const UNLIMITED: UploadLimits = UploadLimits {
        rate_limit: 0,
        daily_limit: 0,
    };

    /// True when neither field caps anything.
    pub fn is_unlimited(&self) -> bool {
        self.rate_limit == 0 && self.daily_limit == 0
    }

    pub(crate) fn to_abi(self) -> nodestone_sys::NodestoneUploadLimits {
        nodestone_sys::NodestoneUploadLimits {
            rate_limit: self.rate_limit,
            daily_limit: self.daily_limit,
        }
    }

    pub(crate) fn from_abi(raw: nodestone_sys::NodestoneUploadLimits) -> UploadLimits {
        UploadLimits {
            rate_limit: raw.rate_limit,
            daily_limit: raw.daily_limit,
        }
    }
}

/// Which HTTP sources a torrent may use as web seeds.
///
/// A Nodestone torrent maps every file to its origin URL and, through the
/// torrent's `ns-mirrors` metadata, to mirror prefixes serving the same bytes.
/// Pinning the filter is how a caller prefers one delivery path without making
/// the other one unreachable at the network layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SourceFilter {
    /// Origin and mirrors both compete, which is what a normal download wants.
    #[default]
    Both,
    /// Only the mirror prefixes; origin hosts are never contacted.
    MirrorOnly,
    /// Only origin hosts; mirror prefixes are never contacted.
    OriginOnly,
}

impl SourceFilter {
    /// The value the SDK's C ABI expects.
    ///
    /// 0.4.0 uses 1-based values where 0 means "unset / keep the default":
    /// origin and mirrors = 1, mirrors only = 2, origin only = 3.
    pub fn as_abi(self) -> i32 {
        match self {
            SourceFilter::Both => nodestone_sys::NODESTONE_SOURCE_ORIGIN_AND_MIRRORS,
            SourceFilter::MirrorOnly => nodestone_sys::NODESTONE_SOURCE_MIRRORS_ONLY,
            SourceFilter::OriginOnly => nodestone_sys::NODESTONE_SOURCE_ORIGIN_ONLY,
        }
    }

    /// A short label used in reports and logs.
    pub fn label(self) -> &'static str {
        match self {
            SourceFilter::Both => "both",
            SourceFilter::MirrorOnly => "mirror",
            SourceFilter::OriginOnly => "origin",
        }
    }
}

/// Tunables passed to the SDK. Unset fields keep the SDK defaults.
///
/// The three tri-state switches (`enable_dht`, `enable_lsd`, `fail_fast`) default
/// to `None`, meaning "let the SDK decide" (its own default). `Some(true)` forces
/// the feature on and `Some(false)` forces it off.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Enable the DHT for trackerless peer discovery (magnet links).
    pub enable_dht: Option<bool>,
    /// Enable local service discovery (LAN peers).
    pub enable_lsd: Option<bool>,
    /// Stop at the first usable source instead of racing all of them.
    pub fail_fast: Option<bool>,
    /// First port to try for the libtorrent listen socket (0 = SDK default).
    pub listen_port_start: i32,
    /// Last port to try for the libtorrent listen socket (0 = SDK default).
    pub listen_port_end: i32,
    /// Extra trackers appended to every torrent (e.g. the Nodestone tracker).
    pub extra_trackers: Vec<String>,
    /// HTTP user agent for manifest/torrent/webseed requests.
    pub user_agent: Option<String>,
    /// Path to persist the libtorrent session resume data between runs.
    pub session_state_path: Option<PathBuf>,
    /// Optional client id string forwarded to the SDK.
    pub client_id: Option<String>,
    /// Max concurrent HTTP web-seed connections per torrent (0 = SDK default).
    ///
    /// Nodestone torrents are pure HTTP and expose one URL seed per host,
    /// scheme and mirror, so this is the main lever on download throughput.
    pub max_web_seed_connections: i32,
    /// Which delivery paths torrents may use.
    pub source_filter: SourceFilter,
    /// Payload-byte-progress window in seconds (0 = SDK default, 30; a negative
    /// value disables the check).
    pub stall_timeout_seconds: i32,
    /// Max torrents downloaded at once within one batch (0 = SDK default, 8;
    /// a negative value means no limit).
    pub max_parallel_torrents: i32,
    /// Upload budget applied when the client is created. Most callers leave this
    /// unlimited and call [`Client::set_upload_limits`](crate::Client::set_upload_limits)
    /// once the user's settings are known.
    pub upload_limits: UploadLimits,
}

/// Everything needed to construct a [`Client`](crate::Client).
#[derive(Debug, Clone)]
pub struct Config {
    /// Manifest providers, consulted in order. The first one is the primary.
    pub providers: Vec<Provider>,
    /// Directory for cached manifests, torrent verdicts, and metadata.
    pub cache_dir: PathBuf,
    /// Directory files are written into (per-file relative paths preserved).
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

    /// The provider a URL is resolved against first, or `None` for an empty list.
    pub fn primary_provider(&self) -> Option<&Provider> {
        self.providers.first()
    }
}

#[cfg(test)]
mod tests {
    use super::SourceFilter;

    #[test]
    fn source_filter_uses_the_0_4_0_abi_values() {
        assert_eq!(SourceFilter::Both.as_abi(), 1);
        assert_eq!(SourceFilter::MirrorOnly.as_abi(), 2);
        assert_eq!(SourceFilter::OriginOnly.as_abi(), 3);
    }
}
