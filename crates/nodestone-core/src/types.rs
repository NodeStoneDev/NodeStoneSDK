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
