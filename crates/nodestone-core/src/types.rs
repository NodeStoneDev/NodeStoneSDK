//! Owned public result and event types.

use serde::{Deserialize, Serialize};

/// How a torrent's bytes are delivered from the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    /// The manifest publishes a whole file inline (legacy `raw_file`).
    RawFile,
    /// The manifest inlines a torrent.
    Integrated,
    /// The torrent (or file) is fetched from a URL.
    Url,
    /// Only a magnet link is published.
    Magnetic,
    Other,
}

impl DeliveryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeliveryKind::RawFile => "raw_file",
            DeliveryKind::Integrated => "integrated",
            DeliveryKind::Url => "url",
            DeliveryKind::Magnetic => "magnetic",
            DeliveryKind::Other => "unknown",
        }
    }
}

/// One file inside a torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentFile {
    pub index: i32,
    pub size: i64,
    pub pad_file: bool,
    pub rel_path: String,
    pub orig_url: Option<String>,
    pub nsfid: Option<String>,
}

/// Metadata for a resolved torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentMeta {
    pub torrenthash: String,
    pub name: String,
    pub torrent_file: String,
    pub delivery_kind: DeliveryKind,
    pub file_count: i32,
    pub real_file_count: i32,
    pub total_size: i64,
    pub from_cache: bool,
    pub files: Vec<TorrentFile>,
}

impl TorrentMeta {
    pub fn real_files(&self) -> impl Iterator<Item = &TorrentFile> {
        self.files.iter().filter(|f| !f.pad_file)
    }

    /// Sum of the real (non-pad) file sizes. This is the payload a download
    /// actually writes, unlike `total_size`, which also includes BitTorrent
    /// padding files and can exceed the on-disk payload.
    pub fn payload_size(&self) -> i64 {
        self.real_files().map(|file| file.size.max(0)).sum()
    }
}

/// A resolved delivery: torrent metadata and, when materialized, its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub meta: TorrentMeta,
    pub local_path: Option<String>,
}

/// One file requested for download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequest {
    /// nsfid or original URL identifying the file.
    pub nsfid_or_url: String,
    /// Optional target path overriding the default download-dir layout.
    pub target_path: Option<String>,
}

/// A single downloaded file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOutcome {
    pub nsfid: String,
    pub local_path: String,
    pub orig_url: Option<String>,
    pub torrenthash: Option<String>,
}

/// A failed item within a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFailure {
    /// Original input text, preserved even when it is not a valid identifier.
    pub input: String,
    pub nsfid_or_url: String,
    pub code: i32,
    pub code_name: String,
    pub message: String,
    pub phase: String,
}

/// One slot of a batch result, in the same order as the request items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchItem {
    File(FileOutcome),
    Failure(FileFailure),
}

/// Aggregate result of a batch. `results` has one entry per requested item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchOutcome {
    pub results: Vec<BatchItem>,
    /// Files whose SHA-1/SHA-256 matched Minecraft version metadata.
    pub files_verified: i32,
    /// Files covered by version metadata whose hash was not published.
    pub files_unverifiable: i32,
}

impl BatchOutcome {
    pub fn files(&self) -> impl Iterator<Item = &FileOutcome> {
        self.results.iter().filter_map(|r| match r {
            BatchItem::File(f) => Some(f),
            _ => None,
        })
    }

    pub fn failures(&self) -> impl Iterator<Item = &FileFailure> {
        self.results.iter().filter_map(|r| match r {
            BatchItem::Failure(f) => Some(f),
            _ => None,
        })
    }

    pub fn ok_count(&self) -> usize {
        self.files().count()
    }

    pub fn failure_count(&self) -> usize {
        self.failures().count()
    }

    pub fn is_total_success(&self) -> bool {
        self.failure_count() == 0
    }
}

/// Seed lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedState {
    Checking,
    Downloading,
    Seeding,
    Finished,
    Stalled,
    Error,
    Unknown,
}

impl SeedState {
    pub fn as_str(self) -> &'static str {
        match self {
            SeedState::Checking => "checking",
            SeedState::Downloading => "downloading",
            SeedState::Seeding => "seeding",
            SeedState::Finished => "finished",
            SeedState::Stalled => "stalled",
            SeedState::Error => "error",
            SeedState::Unknown => "unknown",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, SeedState::Seeding | SeedState::Finished)
    }
}

/// Live status of a seeding torrent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeedStatus {
    pub torrenthash: String,
    pub name: String,
    pub state: SeedState,
    pub progress: f32,
    pub total_size: i64,
    pub total_done: i64,
    pub total_upload: i64,
    pub total_download: i64,
    pub upload_rate: f64,
    pub download_rate: f64,
    pub num_peers: i32,
    pub num_seeds: i32,
    pub num_complete: i32,
}

/// A torrent advertised by the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentListing {
    /// The provider namespace that published the torrent, e.g. `minecraft`
    /// or `modloader_fabric`.
    pub namespace: String,
    pub torrenthash: String,
    pub name: String,
    pub delivery_kind: String,
    pub torrent_url: Option<String>,
    pub magnet: Option<String>,
    pub total_size: i64,
}

/// Which part of an operation a progress event describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressScope {
    File,
    Batch,
    Seed,
}

/// A progress snapshot emitted during downloads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub files_done: i32,
    pub files_total: i32,
    pub bytes_done: i64,
    pub bytes_total: i64,
    pub rate: f64,
    pub upload_rate: f64,
    pub download_rate: f64,
    pub num_peers: i32,
    pub num_seeds: i32,
    pub torrent_count: i32,
    pub total_upload: i64,
    pub total_download: i64,
    pub scope: ProgressScope,
    pub item_index: Option<usize>,
    pub terminal: bool,
}

impl Progress {
    pub fn fraction(&self) -> f64 {
        if self.bytes_total > 0 {
            (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// One log event belonging to an operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEvent {
    pub level: u8,
    pub message: String,
}

/// One structured diagnostic event belonging to an operation.
///
/// The client's diagnostic sink receives these only while a sink is attached.
/// The event names and fields are part of the internal diagnostic schema used
/// by the bundled `nodestone` client; they are not a public C ABI promise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticEvent {
    /// Stable event name, for example `http_request_start`.
    pub name: String,
    /// Event-specific fields. URLs in this payload are already stripped of
    /// credentials, query strings and fragments.
    pub detail: serde_json::Value,
}

/// Where a launcher keeps one Minecraft version, for
/// [`Client::seed_version`](crate::Client::seed_version).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedVersionOptions {
    /// Path to the version's `<version_id>.json` document. Required.
    pub version_json: String,
    /// Version directory holding the client JAR, libraries and natives. Empty
    /// means the directory containing `version_json`.
    pub seed_dir: String,
    /// Assets root (the directory containing `indexes/` and `objects/`). Empty
    /// means `<seed_dir>/../assets` if it exists, else `<seed_dir>/assets`.
    pub assets_dir: String,
    /// Libraries root. Empty means `<seed_dir>/libraries`.
    pub libraries_dir: String,
    /// Fetch the version document's asset index when no local copy exists.
    pub fetch_missing_metadata: bool,
}

impl Default for SeedVersionOptions {
    fn default() -> Self {
        SeedVersionOptions {
            version_json: String::new(),
            seed_dir: String::new(),
            assets_dir: String::new(),
            libraries_dir: String::new(),
            fetch_missing_metadata: true,
        }
    }
}

/// What seeding a whole version managed to advertise in place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedVersionResult {
    /// Version id taken from the version document.
    pub version_id: String,
    /// Number of torrents added to the session.
    pub torrents_added: usize,
    /// Number of installed files matched to the manifest.
    pub files_seeded: usize,
    /// Number of manifest-covered files that are absent or malformed locally.
    pub files_missing: usize,
    /// Number of files that could not be matched to a manifest entry or path.
    pub files_unknown: usize,
    /// v2 info-hashes of the torrents added, in the order added.
    pub torrent_hashes: Vec<String>,
    /// Up to 32 torrent-relative paths of covered but absent files.
    pub missing: Vec<String>,
    /// Up to 32 paths that exist or are named but not covered by the manifest.
    pub unknown: Vec<String>,
}

/// One file of a seed plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedFilePlan {
    /// Index in the torrent's file storage (pad files consume an index).
    pub file_index: i32,
    /// Torrent-relative path (host plus path for NCP torrents).
    pub rel_path: String,
    /// Absolute path the SDK expects the file at.
    pub expected_path: String,
    /// Size declared by the torrent.
    pub size: i64,
    /// Size on disk, or `-1` when the file is absent.
    pub actual_size: i64,
    /// `true` when a regular file exists with exactly the declared size.
    pub present: bool,
}

/// What seeding a cached torrent would serve, before it is added.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedPlan {
    pub torrenthash: String,
    /// `info["name"]`.
    pub name: String,
    /// Directory the files are served from.
    pub content_path: String,
    pub files: Vec<SeedFilePlan>,
    /// Indices of files that do not exist.
    pub missing: Vec<i32>,
    /// Indices of files that exist with the wrong size.
    pub size_mismatch: Vec<i32>,
}

impl SeedPlan {
    /// `true` when every planned file is present with the declared size.
    pub fn complete(&self) -> bool {
        self.missing.is_empty() && self.size_mismatch.is_empty()
    }
}

/// Snapshot of the client's diagnostic state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostics {
    pub sdk_version: String,
    pub ncp_version: String,
    pub libtorrent_version: String,
    pub proxy_mode: String,
    /// Where the effective HTTP proxy selection comes from: `disabled`,
    /// `explicit`, `auto-environment` or `auto-system`.
    pub proxy_source: String,
    /// Explicit proxy URL with any credentials removed (empty unless
    /// `proxy_mode` is `explicit`).
    pub proxy_url: String,
    /// `no_proxy` exemptions in effect: the explicit list, or the names of
    /// proxy environment variables that may carry `NO_PROXY` in auto mode.
    pub proxy_no_proxy: String,
    pub tls_extra_root_certificates: usize,
    /// Whether the platform's native root certificate store is trusted.
    pub tls_system_roots: bool,
    /// Trust sources in effect in addition to the native store: `extra-root:<path>`,
    /// `NODESTONE_CA_BUNDLE`, `SSL_CERT_FILE`.
    pub tls_trust_sources: Vec<String>,
    /// Effective router port-mapping mode: `off`, `auto`, `upnp` or `natpmp`.
    pub nat_traversal: String,
    /// Whether libtorrent has reported a successful TCP port mapping.
    pub port_mapping_mapped: bool,
    /// Port-mapping transport of the last mapping alert: `none`, `natpmp` or `upnp`.
    pub port_mapping_transport: String,
    /// External TCP port of the mapping (0 when unknown).
    pub port_mapping_external_port: u16,
    /// External IP reported by libtorrent (empty when unknown).
    pub port_mapping_external_address: String,
    /// Last port-mapping error text (empty when none).
    pub port_mapping_last_error: String,
    /// Manual port-forwarding hint when mapping is enabled but not established.
    pub nat_hint: String,
    /// Seconds until an automatic manifest refresh may retry after the last
    /// recorded failure; 0 when no retry backoff is active.
    pub refresh_retry_in_seconds: i64,
    /// Last manifest refresh error recorded for the implicit retry backoff.
    pub refresh_last_error: String,
    pub source_filter: String,
    pub max_web_seed_connections: i32,
    pub stall_timeout_seconds: i32,
    pub max_parallel_torrents: i32,
    pub seed_on_metered: bool,
    pub upload_while_downloading: bool,
    pub detect_network_cost: bool,
    pub cache_dir: String,
    pub download_dir: String,
    pub revision: String,
    pub manifest_ttl_seconds: i64,
    pub manifest_generated_by: String,
    pub manifest_generate_date: String,
    pub manifest_nsci: String,
    pub metadata_verification: String,
    pub providers: Vec<String>,
    pub torrents: Vec<String>,
    pub direct_files: Vec<String>,
    pub entries: i64,
    pub uploaded_today: i64,
    pub rate_limit: i64,
    pub daily_limit: i64,
    pub network_cost: String,
    pub shut_down: bool,
}

impl std::fmt::Display for Diagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "sdk {} (NCP {})", self.sdk_version, self.ncp_version)?;
        writeln!(f, "libtorrent {}", self.libtorrent_version)?;
        writeln!(f, "proxy mode {}", self.proxy_mode)?;
        if !self.proxy_source.is_empty() {
            writeln!(f, "proxy source {}", self.proxy_source)?;
        }
        if !self.proxy_url.is_empty() {
            writeln!(f, "proxy url {}", self.proxy_url)?;
        }
        if !self.proxy_no_proxy.is_empty() {
            writeln!(f, "proxy no_proxy {}", self.proxy_no_proxy)?;
        }
        writeln!(
            f,
            "tls extra root certificates {}",
            self.tls_extra_root_certificates
        )?;
        writeln!(f, "tls system roots {}", self.tls_system_roots)?;
        if !self.tls_trust_sources.is_empty() {
            writeln!(f, "tls trust sources {}", self.tls_trust_sources.join(", "))?;
        }
        writeln!(f, "nat traversal {}", self.nat_traversal)?;
        writeln!(
            f,
            "port mapping {} via {} external port {}",
            if self.port_mapping_mapped {
                "mapped"
            } else {
                "not mapped"
            },
            self.port_mapping_transport,
            self.port_mapping_external_port
        )?;
        if !self.port_mapping_external_address.is_empty() {
            writeln!(
                f,
                "port mapping external address {}",
                self.port_mapping_external_address
            )?;
        }
        if !self.port_mapping_last_error.is_empty() {
            writeln!(
                f,
                "port mapping last error {}",
                self.port_mapping_last_error
            )?;
        }
        if !self.nat_hint.is_empty() {
            writeln!(f, "nat hint {}", self.nat_hint)?;
        }
        writeln!(
            f,
            "web seeds {} connection(s) per torrent",
            self.max_web_seed_connections
        )?;
        writeln!(f, "source filter {}", self.source_filter)?;
        writeln!(f, "stall timeout {} s", self.stall_timeout_seconds)?;
        writeln!(f, "parallel torrents {}", self.max_parallel_torrents)?;
        writeln!(
            f,
            "upload policy: seed_on_metered={} upload_while_downloading={} detect_network_cost={}",
            self.seed_on_metered, self.upload_while_downloading, self.detect_network_cost
        )?;
        writeln!(f, "cache {}", self.cache_dir)?;
        writeln!(f, "download {}", self.download_dir)?;
        writeln!(f, "revision {}", self.revision)?;
        writeln!(f, "manifest ttl {} s", self.manifest_ttl_seconds)?;
        if self.refresh_retry_in_seconds > 0 {
            writeln!(f, "refresh retry in {} s", self.refresh_retry_in_seconds)?;
        }
        if !self.refresh_last_error.is_empty() {
            writeln!(f, "refresh last error {}", self.refresh_last_error)?;
        }
        if !self.manifest_generated_by.is_empty()
            || !self.manifest_generate_date.is_empty()
            || !self.manifest_nsci.is_empty()
        {
            writeln!(
                f,
                "manifest generated by {} at {} (nsci {})",
                self.manifest_generated_by, self.manifest_generate_date, self.manifest_nsci
            )?;
        }
        writeln!(f, "metadata verification {}", self.metadata_verification)?;
        writeln!(f, "providers {}", self.providers.len())?;
        for provider in &self.providers {
            writeln!(f, "  {provider}")?;
        }
        writeln!(f, "torrents {}", self.torrents.len())?;
        for line in &self.torrents {
            writeln!(f, "  {line}")?;
        }
        writeln!(f, "direct files {}", self.direct_files.len())?;
        for line in &self.direct_files {
            writeln!(f, "  {line}")?;
        }
        writeln!(
            f,
            "upload today {} bytes (rate limit {}, daily limit {})",
            self.uploaded_today, self.rate_limit, self.daily_limit
        )?;
        writeln!(f, "network {}", self.network_cost)?;
        if self.shut_down {
            writeln!(f, "state shut down")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_size_excludes_padding_files() {
        let meta = TorrentMeta {
            torrenthash: "0".repeat(64),
            name: "sample".to_string(),
            torrent_file: String::new(),
            delivery_kind: DeliveryKind::Url,
            file_count: 3,
            real_file_count: 2,
            total_size: 200,
            from_cache: false,
            files: vec![
                TorrentFile {
                    index: 0,
                    size: 100,
                    pad_file: false,
                    rel_path: "a.bin".to_string(),
                    orig_url: None,
                    nsfid: None,
                },
                TorrentFile {
                    index: 1,
                    size: 50,
                    pad_file: true,
                    rel_path: ".pad/50".to_string(),
                    orig_url: None,
                    nsfid: None,
                },
                TorrentFile {
                    index: 2,
                    size: 50,
                    pad_file: false,
                    rel_path: "b.bin".to_string(),
                    orig_url: None,
                    nsfid: None,
                },
            ],
        };
        assert_eq!(meta.total_size, 200);
        assert_eq!(meta.payload_size(), 150);
        assert_eq!(meta.real_files().count(), 2);
    }
}
