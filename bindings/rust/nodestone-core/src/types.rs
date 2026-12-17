//! Owned, `Send`-safe data types produced from SDK results.
//!
//! Raw FFI structs borrow C strings owned by a freed-on-drop result. Every type
//! here copies those strings into `String`s first, so the value outlives the SDK
//! call that produced it and can cross threads.

use serde::{Deserialize, Serialize};

/// How a torrent's bytes are delivered from the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    /// The manifest inlines the torrent/raw file (raw_file integrated type).
    RawFile,
    /// The manifest inlines a torrent (integrated delivery).
    Integrated,
    /// The torrent is fetched from a URL.
    Url,
    /// Only a magnet link is published; peers/trackers supply the metainfo.
    Magnetic,
    /// Anything the SDK reports that is not yet modelled here.
    Other,
}

impl DeliveryKind {
    pub(crate) fn from_ffi(raw: &str) -> DeliveryKind {
        match raw {
            "raw_file" => DeliveryKind::RawFile,
            "integrated" => DeliveryKind::Integrated,
            "url" => DeliveryKind::Url,
            "magnetic" => DeliveryKind::Magnetic,
            _ => DeliveryKind::Other,
        }
    }

    /// Stable lowercase name matching the SDK's `delivery_kind` strings.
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentFile {
    /// Index within the torrent.
    pub index: i32,
    /// Declared size in bytes.
    pub size: i64,
    /// True for padding files (not real content).
    pub pad_file: bool,
    /// Path relative to the download root, e.g. `libraries.minecraft.net/.../x.jar`.
    pub rel_path: String,
    /// The original upstream URL this file was mirrored from, when known.
    pub orig_url: Option<String>,
    /// Nodestone file id (nsfid) for this file, when known.
    pub nsfid: Option<String>,
}

/// Metadata for a resolved torrent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentMeta {
    /// BitTorrent v2 info-hash (64 hex chars).
    pub torrenthash: String,
    /// Human-facing name, e.g. `minecraft-1.21-full`.
    pub name: String,
    /// On-disk path of the cached `.torrent` file.
    pub torrent_file: String,
    /// Delivery kind reported by the SDK.
    pub delivery_kind: DeliveryKind,
    /// Total file entries (including padding).
    pub file_count: i32,
    /// Real file entries (excluding padding).
    pub real_file_count: i32,
    /// Total content size in bytes.
    pub total_size: i64,
    /// True when the result came from cache.
    pub from_cache: bool,
    /// The individual files (padding entries included).
    pub files: Vec<TorrentFile>,
}

impl TorrentMeta {
    /// Iterate the real (non-padding) files.
    pub fn real_files(&self) -> impl Iterator<Item = &TorrentFile> {
        self.files.iter().filter(|f| !f.pad_file)
    }
}

/// A resolved delivery: which torrent, and where its torrent file landed.
#[derive(Debug, Clone)]
pub struct Delivery {
    /// Torrent metadata.
    pub meta: TorrentMeta,
    /// Local path of the materialized torrent/raw file, if the SDK returned one.
    pub local_path: Option<String>,
}

/// One file requested for download and where it should be written.
#[derive(Debug, Clone)]
pub struct FileRequest {
    /// nsfid or original URL identifying the file.
    pub nsfid_or_url: String,
    /// Optional target path overriding the default download-dir layout.
    pub target_path: Option<String>,
}

/// A single downloaded file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileOutcome {
    pub nsfid: String,
    pub local_path: String,
    pub orig_url: Option<String>,
    pub torrenthash: Option<String>,
}

/// A failed file within a batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFailure {
    pub nsfid_or_url: String,
    pub code: i32,
    pub code_name: String,
}

/// Aggregate result of downloading a batch of files.
#[derive(Debug, Clone)]
pub struct BatchOutcome {
    /// Successfully downloaded files.
    pub files: Vec<FileOutcome>,
    /// Files that failed, with their SDK error code.
    pub failures: Vec<FileFailure>,
}

impl BatchOutcome {
    pub fn ok_count(&self) -> usize {
        self.files.len()
    }
    pub fn failure_count(&self) -> usize {
        self.failures.len()
    }
    pub fn is_total_success(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Seed lifecycle state, mapped from the SDK's string form.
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
    pub(crate) fn from_ffi(raw: &str) -> SeedState {
        match raw {
            "checking" => SeedState::Checking,
            "downloading" => SeedState::Downloading,
            "seeding" => SeedState::Seeding,
            "finished" => SeedState::Finished,
            "stalled" => SeedState::Stalled,
            "error" => SeedState::Error,
            _ => SeedState::Unknown,
        }
    }

    /// Stable lowercase name matching the SDK's `state` strings.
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

    /// True once the torrent is actively serving (or ready to serve) peers.
    pub fn is_active(self) -> bool {
        matches!(self, SeedState::Seeding | SeedState::Finished)
    }
}

/// Live status of a seeding torrent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeedStatus {
    pub torrenthash: String,
    pub name: String,
    pub state: SeedState,
    /// Fraction complete, 0.0..=1.0.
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

/// A torrent advertised by the manifest (from `list_torrents`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentListing {
    pub torrenthash: String,
    pub name: String,
    pub delivery_kind: String,
    pub torrent_url: Option<String>,
    pub magnet: Option<String>,
    pub total_size: i64,
}

/// A progress snapshot emitted during downloads.
#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub files_done: i32,
    pub files_total: i32,
    pub bytes_done: i64,
    pub bytes_total: i64,
    /// Bytes per second, when the SDK can estimate it.
    pub rate: f64,
    /// Upload rate across the whole session, in bytes per second.
    pub upload_rate: f64,
    /// Download rate across the whole session, in bytes per second.
    pub download_rate: f64,
    pub num_peers: i32,
    pub num_seeds: i32,
    /// Torrents currently in the session, including seeds.
    pub torrent_count: i32,
    /// Lifetime payload bytes uploaded by the session.
    pub total_upload: i64,
    /// Lifetime payload bytes downloaded by the session.
    pub total_download: i64,
}

impl Progress {
    /// Fraction complete 0.0..=1.0 (byte-based when totals are known).
    pub fn fraction(&self) -> f64 {
        if self.bytes_total > 0 {
            (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}
