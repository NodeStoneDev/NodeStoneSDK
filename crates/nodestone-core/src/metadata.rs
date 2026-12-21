//! Minecraft version metadata verification.
//!
//! Version documents are fetched from Mojang's `piston-meta` host, BMCLAPI,
//! or an explicit base URL and cached under
//! `<store root>/metadata/<host>/`. Downloaded files are then checked against
//! the SHA-256 or SHA-1 digest the document publishes for the original URL.
//! A SHA-1 result is cached in `<download dir>/.nsverify.json` keyed by path,
//! size and mtime so a warm launcher does not re-hash every installed file.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::cancel::CancelHandle;
use crate::config::{MetadataVerification, Options};
use crate::error::{Error, ErrorCode, Result};
use crate::http::HttpClient;
use crate::protocol::version::{
    apply_asset_index, parse_version_document, MetadataFile, VersionMetadata,
};

pub const MOJANG_METADATA_BASE: &str = "https://piston-meta.mojang.com";
pub const BMCLAPI_METADATA_BASE: &str = "https://bmclapi2.bangbang93.com";
/// Version documents and manifests are re-fetched after 24 hours.
pub const METADATA_TTL_SECONDS: i64 = 24 * 60 * 60;
/// Upper bound for a single metadata document.
pub const METADATA_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Outcome of checking one file against version metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyVerdict {
    /// Verification is disabled or no version id was supplied.
    Skipped,
    /// The file matched the published digest.
    Match,
    /// The file did not match the published digest.
    Mismatch,
    /// The metadata does not name the URL or could not be fetched.
    Unknown,
}

/// Details of one verification attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub verdict: Option<VerifyVerdict>,
    /// The digest the metadata publishes.
    pub expected: String,
    /// The digest the file hashes to.
    pub actual: String,
    /// Version id that named the file, or the reason it could not be checked.
    pub source: String,
}

impl VerifyOutcome {
    fn new(verdict: VerifyVerdict, source: String) -> Self {
        VerifyOutcome {
            verdict: Some(verdict),
            expected: String::new(),
            actual: String::new(),
            source,
        }
    }

    pub fn verdict(&self) -> VerifyVerdict {
        self.verdict.unwrap_or(VerifyVerdict::Unknown)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VerificationCacheEntry {
    size: i64,
    mtime: i64,
    sha1: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct VerificationCacheDocument {
    version: u32,
    files: BTreeMap<String, VerificationCacheEntry>,
}

#[derive(Debug, Clone)]
struct CachedMetadata {
    fetched_at: i64,
    metadata: VersionMetadata,
}

/// Per-client metadata documents and verification cache state. Kept behind a
/// mutex on the client; only one batch runs at a time.
#[derive(Debug, Default)]
pub struct MetadataState {
    verification_loaded: bool,
    verification_dirty: bool,
    cache: BTreeMap<String, VerificationCacheEntry>,
    documents: HashMap<String, CachedMetadata>,
    manifests: HashMap<String, BTreeMap<String, String>>,
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn file_mtime_nanos(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| {
            i64::try_from(duration.as_nanos()).ok().or_else(|| {
                i64::try_from(duration.as_secs())
                    .ok()
                    .map(|s| s.saturating_mul(1_000_000_000))
            })
        })
        .unwrap_or(-1)
}

fn file_age_seconds(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|age| now_seconds() - age.as_secs() as i64)
        .unwrap_or(-1)
}

/// Trims trailing slashes from a metadata base URL.
pub fn normalized_base(base: &str) -> String {
    base.trim_end_matches('/').to_string()
}

/// The base URLs consulted for the configured mode, in order. An explicit
/// `metadata_base_url` replaces the built-in list entirely.
pub fn metadata_bases(options: &Options) -> Vec<String> {
    if !options.metadata_base_url.trim().is_empty() {
        return vec![normalized_base(options.metadata_base_url.trim())];
    }
    match options.metadata_verification {
        MetadataVerification::Disabled => Vec::new(),
        MetadataVerification::Mojang => vec![MOJANG_METADATA_BASE.to_string()],
        MetadataVerification::Bmclapi => vec![BMCLAPI_METADATA_BASE.to_string()],
        MetadataVerification::Auto => vec![
            MOJANG_METADATA_BASE.to_string(),
            BMCLAPI_METADATA_BASE.to_string(),
        ],
    }
}

/// Splits a URL into lowercase host, optional explicit port and the raw path.
fn split_url(url: &str) -> Option<(String, Option<u16>, String)> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], rest[index..].to_string()),
        None => (rest, String::new()),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => (host, port.parse::<u16>().ok()),
        _ => (authority, None),
    };
    if host.is_empty() {
        return None;
    }
    Some((host.to_ascii_lowercase(), port, path))
}

/// Cache directory name for one base URL: its host, plus the explicit port.
pub fn metadata_dir_name(base: &str) -> String {
    match split_url(base) {
        Some((host, Some(port), _)) => format!("{host}_{port}"),
        Some((host, None, _)) => host,
        None => "custom".to_string(),
    }
}

/// Rewrites a metadata URL to the configured mirror: when the document lives
/// on another host, the mirror's scheme and authority replace its own while
/// the path is preserved. A URL already on the base host is returned unchanged.
pub fn mirror_url(base: &str, url: &str) -> String {
    let Some((want_host, want_port, _)) = split_url(base) else {
        return url.to_string();
    };
    let Some((have_host, have_port, have_path)) = split_url(url) else {
        return url.to_string();
    };
    if want_host == have_host && want_port == have_port {
        return url.to_string();
    }
    let base = normalized_base(base);
    let path = if have_path.is_empty() {
        "/"
    } else {
        &have_path
    };
    format!("{base}{path}")
}

fn valid_metadata_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains(':')
}

fn parse_version_manifest(text: &str) -> Result<BTreeMap<String, String>> {
    let doc: serde_json::Value = serde_json::from_str(text).map_err(|error| {
        Error::new(
            ErrorCode::ManifestRejected,
            format!("version manifest is not valid JSON ({error})"),
        )
    })?;
    let object = doc.as_object().ok_or_else(|| {
        Error::new(
            ErrorCode::ManifestRejected,
            "version manifest is not a JSON object",
        )
    })?;
    let versions = object
        .get("versions")
        .and_then(|value| value.as_array())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::ManifestRejected,
                "version manifest has no \"versions\" array",
            )
        })?;
    let mut out = BTreeMap::new();
    for entry in versions {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let id = entry
            .get("id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let url = entry
            .get("url")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if id.is_empty() || url.is_empty() {
            continue;
        }
        // A manifest sometimes lists one id twice (release plus snapshot); the
        // first entry wins, matching the launcher's own resolver.
        out.entry(id.to_string()).or_insert_with(|| url.to_string());
    }
    Ok(out)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!(
        "{}.tmp-{}",
        path.extension()
            .and_then(|value| value.to_str())
            .unwrap_or("tmp"),
        std::process::id()
    ));
    {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        // Durability before the rename: a crash after this point must not
        // leave a renamed-but-empty metadata document behind.
        file.sync_all()?;
    }
    // Rust's `fs::rename` replaces an existing destination on both Unix and
    // Windows (MoveFileExW with MOVEFILE_REPLACE_EXISTING), so never delete the
    // previous valid file before the new one is in place.
    let result = fs::rename(&temporary, path);
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    if result.is_ok() {
        // Best effort: persist the directory entry as well on platforms where
        // a directory can be fsynced.
        #[cfg(not(windows))]
        if let Some(parent) = path.parent() {
            if let Ok(directory) = fs::File::open(parent) {
                let _ = directory.sync_all();
            }
        }
    }
    result
}

fn find_url_path(url: &str) -> Option<String> {
    let (_, _, path) = split_url(url)?;
    let path = path.trim_start_matches('/').to_ascii_lowercase();
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Finds the metadata entry for a file URL. Mirrors may serve the same file
/// from another host, so the fallback compares trailing URL path segments
/// against the metadata file's declared install path.
pub fn find_by_url<'a>(metadata: &'a VersionMetadata, url: &str) -> Option<&'a MetadataFile> {
    if url.is_empty() {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if let Some(file) = metadata
        .files
        .iter()
        .find(|file| !file.url.is_empty() && file.url.to_ascii_lowercase() == lower)
    {
        return Some(file);
    }
    let want = find_url_path(url)?;
    let name = basename(&want).to_string();
    for file in &metadata.files {
        let have = file
            .path
            .trim_start_matches('/')
            .replace('\\', "/")
            .to_ascii_lowercase();
        if have.is_empty() || basename(&have) != name {
            continue;
        }
        if want == have || want.ends_with(&format!("/{have}")) {
            return Some(file);
        }
    }
    None
}

impl MetadataState {
    pub fn new() -> Self {
        Self::default()
    }

    fn load_verification_cache(&mut self, download_dir: &Path) {
        if self.verification_loaded {
            return;
        }
        self.verification_loaded = true;
        let path = download_dir.join(".nsverify.json");
        let Ok(bytes) = fs::read(&path) else {
            return;
        };
        let Ok(doc) = serde_json::from_slice::<VerificationCacheDocument>(&bytes) else {
            return;
        };
        if doc.version != 1 {
            return;
        }
        for (key, entry) in doc.files {
            if entry.size >= 0 && !entry.sha1.is_empty() {
                self.cache.insert(key, entry);
            }
        }
    }

    /// Persists the verification cache when it changed. Called at the end of
    /// every batch, including failed batches.
    pub fn flush(&mut self, download_dir: &Path, log: &mut dyn FnMut(u8, String)) {
        if !self.verification_loaded || !self.verification_dirty {
            return;
        }
        self.verification_dirty = false;
        let doc = VerificationCacheDocument {
            version: 1,
            files: self.cache.clone(),
        };
        let result = serde_json::to_vec(&doc)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomic(&download_dir.join(".nsverify.json"), &bytes));
        if let Err(error) = result {
            log(1, format!("cannot save verification cache: {error}"));
        }
    }

    fn metadata_get(
        &self,
        http: &HttpClient,
        url: &str,
        cancel: &CancelHandle,
    ) -> Result<Option<Vec<u8>>> {
        match http.get(url, METADATA_MAX_BYTES, cancel) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.code == ErrorCode::Cancelled => Err(error),
            Err(_) => Ok(None),
        }
    }

    fn version_url(
        &mut self,
        base: &str,
        id: &str,
        http: &HttpClient,
        cache_dir: &Path,
        cancel: &CancelHandle,
    ) -> Result<String> {
        let dir = cache_dir.join(metadata_dir_name(base));
        let cached_path = dir.join("version_manifest_v2.json");
        if let Some(index) = self.manifests.get(base) {
            if let Some(url) = index.get(id) {
                return Ok(url.clone());
            }
        }
        let load_cached = |path: &Path| -> Option<BTreeMap<String, String>> {
            fs::read_to_string(path)
                .ok()
                .and_then(|text| parse_version_manifest(&text).ok())
        };
        let mut index: Option<BTreeMap<String, String>> = None;
        if cached_path.exists() {
            let age = file_age_seconds(&cached_path);
            if (0..METADATA_TTL_SECONDS).contains(&age) {
                index = load_cached(&cached_path);
            }
        }
        let url = format!("{}/mc/game/version_manifest_v2.json", normalized_base(base));
        if index.is_none() {
            if let Some(body) = self.metadata_get(http, &url, cancel)? {
                if let Ok(text) = std::str::from_utf8(&body) {
                    if let Ok(parsed) = parse_version_manifest(text) {
                        let _ = write_atomic(&cached_path, &body);
                        index = Some(parsed);
                    }
                }
            }
            if index.is_none() && cached_path.exists() {
                index = load_cached(&cached_path);
            }
        }
        let index = index.unwrap_or_default();
        let found = index.get(id).cloned();
        self.manifests.insert(base.to_string(), index);
        found.ok_or_else(|| {
            Error::new(
                ErrorCode::SourceUnreachable,
                format!("version metadata: {base} does not list version {id}"),
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn metadata_for(
        &mut self,
        id: &str,
        bases: &[String],
        http: &HttpClient,
        cache_dir: &Path,
        cancel: &CancelHandle,
    ) -> Result<VersionMetadata> {
        let mut last_error = String::new();
        for base in bases {
            let key = format!("{base}|{id}");
            if let Some(cached) = self.documents.get(&key) {
                if now_seconds() - cached.fetched_at < METADATA_TTL_SECONDS {
                    return Ok(cached.metadata.clone());
                }
            }
            let dir = cache_dir.join(metadata_dir_name(base));
            if !valid_metadata_id(id) {
                last_error = format!("metadata id {id} is not a plain file name");
                continue;
            }
            let doc_path = dir.join(format!("{id}.json"));
            let assets_path = dir.join(format!("{id}.assets.json"));
            let fresh = |path: &Path| {
                if !path.exists() {
                    return false;
                }
                let age = file_age_seconds(path);
                (0..METADATA_TTL_SECONDS).contains(&age)
            };
            let try_read = |path: &Path| -> Option<Vec<u8>> { fs::read(path).ok() };

            let mut doc: Option<Vec<u8>> = if fresh(&doc_path) {
                try_read(&doc_path)
            } else {
                None
            };

            if doc.is_none() {
                match self.version_url(base, id, http, cache_dir, cancel) {
                    Ok(document_url) => {
                        let url = mirror_url(base, &document_url);
                        match self.metadata_get(http, &url, cancel)? {
                            Some(body) if !body.is_empty() => {
                                let _ = write_atomic(&doc_path, &body);
                                doc = Some(body);
                            }
                            _ => {}
                        }
                    }
                    Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                    Err(error) => last_error = error.to_string(),
                }
                // A stale document beats no document: an offline launcher still
                // verifies versions it has installed once.
                if doc.is_none() && doc_path.exists() {
                    doc = try_read(&doc_path);
                }
            }

            let Some(doc) = doc else {
                if last_error.is_empty() {
                    last_error = format!("no cached document for version {id}");
                }
                continue;
            };
            let Ok(text) = std::str::from_utf8(&doc) else {
                last_error = format!("version metadata for {id} is not UTF-8");
                continue;
            };
            let mut metadata = match parse_version_document(text) {
                Ok(metadata) => metadata,
                Err(error) => {
                    last_error = error.to_string();
                    continue;
                }
            };

            let mut assets_json: Option<Vec<u8>> = if fresh(&assets_path) {
                try_read(&assets_path)
            } else {
                None
            };
            if assets_json.is_none() && !metadata.asset_index_url.is_empty() {
                let url = mirror_url(base, &metadata.asset_index_url);
                match self.metadata_get(http, &url, cancel)? {
                    Some(body) if !body.is_empty() => {
                        let _ = write_atomic(&assets_path, &body);
                        assets_json = Some(body);
                    }
                    _ => {
                        if assets_path.exists() {
                            assets_json = try_read(&assets_path);
                        }
                    }
                }
            }
            if let Some(bytes) = assets_json {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    let _ = apply_asset_index(&mut metadata, text);
                }
            }
            self.documents.insert(
                key,
                CachedMetadata {
                    fetched_at: now_seconds(),
                    metadata: metadata.clone(),
                },
            );
            return Ok(metadata);
        }
        let mut message = format!("version metadata for {id} is unavailable");
        if !bases.is_empty() {
            message.push_str(&format!(" ({})", bases.join(", ")));
        }
        if !last_error.is_empty() {
            message.push_str(&format!(": {last_error}"));
        }
        Err(Error::new(ErrorCode::SourceUnreachable, message))
    }

    /// Checks one downloaded file against every supplied version id, in order,
    /// returning the first verdict the metadata can give. SHA-256 wins when a
    /// document carries both digests.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_file(
        &mut self,
        options: &Options,
        store_root: &Path,
        download_dir: &Path,
        http: &HttpClient,
        ids: &[String],
        orig_url: &str,
        path: &Path,
        cancel: &CancelHandle,
    ) -> Result<VerifyOutcome> {
        if options.metadata_verification == MetadataVerification::Disabled || ids.is_empty() {
            return Ok(VerifyOutcome::new(VerifyVerdict::Skipped, String::new()));
        }
        let bases = metadata_bases(options);
        let cache_dir = store_root.join("metadata");
        let mut last_error = String::new();
        let mut sha1_hex: Option<String> = None;
        let mut sha256_hex: Option<String> = None;

        for id in ids {
            let metadata = match self.metadata_for(id, &bases, http, &cache_dir, cancel) {
                Ok(metadata) => metadata,
                Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
                Err(error) => {
                    if last_error.is_empty() {
                        last_error = error.to_string();
                    }
                    continue;
                }
            };
            let Some(file) = find_by_url(&metadata, orig_url) else {
                continue;
            };
            let use_sha256 = file.sha256.is_some();
            if !use_sha256 && file.sha1.is_none() {
                continue;
            }
            let expected = if use_sha256 {
                file.sha256.clone().unwrap_or_default().to_ascii_lowercase()
            } else {
                file.sha1.clone().unwrap_or_default().to_ascii_lowercase()
            };
            let mut outcome = VerifyOutcome {
                verdict: None,
                expected: expected.clone(),
                actual: String::new(),
                source: id.clone(),
            };
            let generic_path = path.to_string_lossy().replace('\\', "/");
            let cached_size = fs::metadata(path).map(|meta| meta.len() as i64).ok();
            let cached_mtime = fs::metadata(path).map(|meta| file_mtime_nanos(&meta)).ok();
            if !use_sha256 {
                self.load_verification_cache(download_dir);
                if let (Some(size), Some(mtime)) = (cached_size, cached_mtime) {
                    if let Some(entry) = self.cache.get(&generic_path) {
                        if entry.size == size && entry.mtime == mtime && entry.sha1 == expected {
                            outcome.actual = expected;
                            outcome.verdict = Some(VerifyVerdict::Match);
                            return Ok(outcome);
                        }
                    }
                }
            }
            let actual = if use_sha256 {
                if sha256_hex.is_none() {
                    sha256_hex = sha256_file_hex(path).ok();
                }
                sha256_hex.clone()
            } else {
                if sha1_hex.is_none() {
                    sha1_hex = sha1_file(path).ok();
                }
                sha1_hex.clone()
            };
            let Some(actual) = actual else {
                outcome.verdict = Some(VerifyVerdict::Unknown);
                outcome.source = "the file could not be read".to_string();
                return Ok(outcome);
            };
            outcome.actual = actual.clone();
            let matched = actual.eq_ignore_ascii_case(&expected);
            outcome.verdict = Some(if matched {
                VerifyVerdict::Match
            } else {
                VerifyVerdict::Mismatch
            });
            if !use_sha256 {
                if matched {
                    if let (Some(size), Some(mtime)) = (cached_size, cached_mtime) {
                        self.cache.insert(
                            generic_path,
                            VerificationCacheEntry {
                                size,
                                mtime,
                                sha1: actual,
                            },
                        );
                        self.verification_dirty = true;
                    }
                } else if self.cache.remove(&generic_path).is_some() {
                    self.verification_dirty = true;
                }
            }
            return Ok(outcome);
        }
        Ok(VerifyOutcome {
            verdict: Some(VerifyVerdict::Unknown),
            expected: String::new(),
            actual: String::new(),
            source: if last_error.is_empty() {
                "no metadata names this URL".to_string()
            } else {
                last_error
            },
        })
    }
}

/// Lowercase hex SHA-256 of a file.
pub fn sha256_file_hex(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        use sha2::Digest;
        hasher.update(&buffer[..read]);
    }
    use sha2::Digest;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Lowercase hex SHA-1 of a file.
pub fn sha1_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.hex())
}

/// Minimal SHA-1 (FIPS 180-4) used for version metadata digests. SHA-1 is not
/// used for security here: it is the digest Minecraft's metadata publishes.
#[derive(Debug, Clone)]
pub struct Sha1 {
    state: [u32; 5],
    length: u64,
    buffer: [u8; 64],
    buffered: usize,
}

impl Default for Sha1 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha1 {
    pub fn new() -> Self {
        Sha1 {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            length: 0,
            buffer: [0u8; 64],
            buffered: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffered = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffered = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; 20] {
        let bit_length = self.length.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffered != 56 {
            self.update(&[0x00]);
        }
        let mut block = self.buffer;
        block[56..].copy_from_slice(&bit_length.to_be_bytes());
        self.compress(&block);
        let mut out = [0u8; 20];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn hex(self) -> String {
        self.finish()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (index, chunk) in block.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_known_vectors() {
        assert_eq!(
            Sha1::new().hex(),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        let mut hasher = Sha1::new();
        hasher.update(b"abc");
        assert_eq!(hasher.hex(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let mut hasher = Sha1::new();
        hasher.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(hasher.hex(), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        // Long input crossing many blocks.
        let mut hasher = Sha1::new();
        hasher.update(&vec![b'a'; 1_000_000]);
        assert_eq!(hasher.hex(), "34aa973cd4c4daa4f61eeb2bdbad27316534016f");
    }

    #[test]
    fn mirror_url_rewrites_foreign_hosts_only() {
        assert_eq!(
            mirror_url(
                "https://bmclapi2.bangbang93.com/",
                "https://piston-meta.mojang.com/v1/packages/abc/1.20.json"
            ),
            "https://bmclapi2.bangbang93.com/v1/packages/abc/1.20.json"
        );
        assert_eq!(
            mirror_url(
                "https://piston-meta.mojang.com",
                "https://piston-meta.mojang.com/v1/packages/abc/1.20.json"
            ),
            "https://piston-meta.mojang.com/v1/packages/abc/1.20.json"
        );
        assert_eq!(
            metadata_dir_name("https://piston-meta.mojang.com"),
            "piston-meta.mojang.com"
        );
        assert_eq!(
            metadata_dir_name("http://127.0.0.1:8080/x"),
            "127.0.0.1_8080"
        );
    }

    #[test]
    fn find_by_url_is_exact_then_tail_matching() {
        use crate::protocol::version::{MetadataFile, MetadataKind, VersionMetadata};
        let metadata = VersionMetadata {
            id: "1.20".to_string(),
            asset_index_url: String::new(),
            files: vec![MetadataFile {
                kind: MetadataKind::Library,
                url: "https://libraries.minecraft.net/org/example/lib.jar".to_string(),
                path: "libraries/org/example/lib.jar".to_string(),
                sha1: Some("a".to_string()),
                sha256: None,
                size: 1,
            }],
        };
        let exact = find_by_url(
            &metadata,
            "https://libraries.minecraft.net/org/example/lib.jar",
        );
        assert!(exact.is_some());
        let mirrored = find_by_url(
            &metadata,
            "https://bmclapi2.bangbang93.com/libraries/org/example/lib.jar",
        );
        assert!(mirrored.is_some());
        assert!(find_by_url(&metadata, "https://example.com/other.jar").is_none());
    }
}
