//! Offline, repeatable performance baseline for `nodestone-core`.
//!
//! This example is intentionally outside the `cargo test` path. Run it
//! manually:
//!
//! ```text
//! cargo run --release --offline -p nodestone-core --example benchmark
//! ```
//!
//! or through `scripts/benchmark.sh`, which also knows how to locate the local
//! libtorrent toolchain on Windows developer machines.
//!
//! Nothing here contacts a remote host. Networked paths stay on the loopback
//! interface: a small in-process HTTP server serves the provider manifest and
//! a direct file to `nodestone-core`, and a libtorrent seed/leech pair
//! exchanges the fixed engine fixture over `127.0.0.1`. Results are written to
//! stdout as a single JSON document.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::hint::black_box;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blake2::digest::Digest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use nodestone_core::config::{Config, MetadataVerification, Options, Provider};
use nodestone_core::protocol::manifest::parse_manifest;
use nodestone_core::protocol::torrent::parse_torrent;
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::protocol::version::parse_version_document;
use nodestone_core::store::Store;
use nodestone_core::types::{FileRequest, Progress, ProgressScope};
use nodestone_core::util::base64_encode;
use nodestone_core::Client;
use nodestone_engine::{
    AddTorrentOptions, NatTraversal, ProxyMode, Session, SessionConfig, TorrentStatus,
};
use serde_json::{json, Map, Value};
use sha2::Sha256;

// Fixed fixtures shipped with the repository.
const TORRENT_FIXTURE: &[u8] = include_bytes!("../tests/fixtures/seeding-fixture.torrent");
const ENGINE_FIXTURE: &[u8] =
    include_bytes!("../../nodestone-engine/tests/fixtures/nse-fixture.torrent");
const ENGINE_HELLO: &[u8] = b"Hello from the nodestone-engine fixture.\n";
const ENGINE_BLOB_LEN: usize = 20_000;
const ENGINE_FIXTURE_NAME: &str = "nse-fixture";

// Synthetic in-memory documents sized so a benchmark run stays well under a
// minute in release mode while still exercising realistic map/string work.
const MANIFEST_ENTRIES: usize = 500;
const VERSION_LIBRARIES: usize = 500;
const STORE_NSCI_ROWS: usize = 500;

const TORRENT_PARSE_ITERS: usize = 20_000;
const TORRENT_PARSE_WARMUP: usize = 500;
const MANIFEST_PARSE_ITERS: usize = 100;
const MANIFEST_PARSE_WARMUP: usize = 5;
const VERSION_PARSE_ITERS: usize = 100;
const VERSION_PARSE_WARMUP: usize = 5;
const NSFID_ITERS: usize = 20_000;
const NSFID_WARMUP: usize = 500;
const STORE_REPLACE_ITERS: usize = 20;
const STORE_LOOKUP_ROUNDS: usize = 20;
const LIST_TORRENTS_ITERS: usize = 200;
const LIST_TORRENTS_WARMUP: usize = 5;

const DEFAULT_HTTP_ITERATIONS: usize = 3;
const DEFAULT_LOOPBACK_ITERATIONS: usize = 3;
const DEFAULT_DOWNLOAD_MIB: usize = 8;
const MAX_DOWNLOAD_MIB: usize = 256;

#[derive(Debug, Clone, Copy)]
struct Args {
    http_iterations: usize,
    loopback_iterations: usize,
    download_mib: usize,
}

fn usage() -> &'static str {
    "Usage: cargo run --release --offline -p nodestone-core --example benchmark -- [OPTIONS]\n\
\n\
Options:\n\
  --http-iterations N      Loopback HTTP direct-download samples (default 3)\n\
  --loopback-iterations N  Loopback libtorrent seed/download samples (default 3)\n\
  --download-mib N         Size of the generated direct-download file (default 8, max 256)\n\
  -h, --help               Print this help\n\
\n\
The JSON report is written to stdout. Progress and diagnostics go to stderr."
}

fn parse_positive_usize(flag: &str, value: Option<String>) -> Result<usize, String> {
    let value = value.ok_or_else(|| format!("{flag} requires a value"))?;
    let parsed: usize = value
        .parse()
        .map_err(|_| format!("invalid value for {flag}: {value}"))?;
    if parsed == 0 {
        return Err(format!("{flag} must be at least 1"));
    }
    Ok(parsed)
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        http_iterations: DEFAULT_HTTP_ITERATIONS,
        loopback_iterations: DEFAULT_LOOPBACK_ITERATIONS,
        download_mib: DEFAULT_DOWNLOAD_MIB,
    };
    let mut raw = std::env::args().skip(1);
    while let Some(flag) = raw.next() {
        match flag.as_str() {
            "-h" | "--help" => return Ok(None),
            "--http-iterations" => {
                args.http_iterations = parse_positive_usize(&flag, raw.next())?;
            }
            "--loopback-iterations" => {
                args.loopback_iterations = parse_positive_usize(&flag, raw.next())?;
            }
            "--download-mib" => {
                args.download_mib = parse_positive_usize(&flag, raw.next())?;
                if args.download_mib > MAX_DOWNLOAD_MIB {
                    return Err(format!("--download-mib must be at most {MAX_DOWNLOAD_MIB}"));
                }
            }
            other => return Err(format!("unexpected argument: {other}")),
        }
    }
    Ok(Some(args))
}

fn round_to(value: f64, decimals: i32) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10f64.powi(decimals);
    (value * factor).round() / factor
}

// A metric row is defined by these independent inputs; keeping them explicit
// makes every call site self-describing without a separate builder type.
#[allow(clippy::too_many_arguments)]
fn base_metric(
    name: &str,
    category: &str,
    description: &str,
    iterations: u64,
    warmup_iterations: u64,
    elapsed: Duration,
    bytes_per_iteration: u64,
    extra: Value,
) -> Value {
    let seconds = elapsed.as_secs_f64();
    let average_seconds = if iterations > 0 {
        seconds / iterations as f64
    } else {
        0.0
    };
    let ops_per_sec = if seconds > 0.0 {
        iterations as f64 / seconds
    } else {
        0.0
    };
    let total_bytes = bytes_per_iteration.saturating_mul(iterations);
    let throughput_mib_s = if bytes_per_iteration > 0 && seconds > 0.0 {
        Some(round_to(
            total_bytes as f64 / (1024.0 * 1024.0) / seconds,
            3,
        ))
    } else {
        None
    };
    json!({
        "name": name,
        "category": category,
        "description": description,
        "iterations": iterations,
        "warmup_iterations": warmup_iterations,
        "total_ms": round_to(seconds * 1000.0, 3),
        "avg_ms": round_to(average_seconds * 1000.0, 6),
        "avg_us": round_to(average_seconds * 1_000_000.0, 3),
        "ops_per_sec": round_to(ops_per_sec, 2),
        "bytes_per_iteration": bytes_per_iteration,
        "total_bytes": total_bytes,
        "throughput_mib_s": throughput_mib_s,
        "extra": extra,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(Sha256::digest(bytes).as_slice())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_encode(hasher.finalize().as_slice()))
}

// ---------------------------------------------------------------------------
// Pure CPU protocol benchmarks
// ---------------------------------------------------------------------------

fn synthetic_manifest_json(base_url: &str, entries: usize) -> String {
    let mut torrents = Map::new();
    let mut direct_files = Map::new();
    let mut raw_kv = Map::new();
    for index in 0..entries {
        let direct_hash = format!("{:064x}", index + 1);
        let direct_url = format!("{base_url}/files/direct-{index}.bin");
        raw_kv.insert(
            format!("url:bench-direct-{index}"),
            Value::String(direct_hash.clone()),
        );
        direct_files.insert(
            direct_hash,
            json!({"size": 4096, "delivery": {"url": [direct_url]}}),
        );

        let torrent_hash = format!("{:064x}", 1_000_000 + index);
        let torrent_url = format!("{base_url}/torrents/{torrent_hash}.torrent");
        raw_kv.insert(
            format!("url:bench-torrent-{index}"),
            Value::String(torrent_hash.clone()),
        );
        torrents.insert(torrent_hash, json!({"delivery": {"url": [torrent_url]}}));
    }
    let document = json!({
        "filetype": "nscl",
        "namespace": "benchmark",
        "revision": 1,
        "generatedBy": "nodestone-benchmark",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": {"raw_kv": Value::Object(raw_kv)},
        "assets": {
            "torrents": Value::Object(torrents),
            "direct_file": Value::Object(direct_files)
        }
    });
    document.to_string()
}

fn version_fixture_json(entries: usize) -> String {
    let mut libraries = Vec::with_capacity(entries);
    for index in 0..entries {
        let relative =
            format!("org/example/bench-lib-{index}/1.0.{index}/bench-lib-{index}-1.0.{index}.jar");
        let url = format!("https://libraries.minecraft.net/{relative}");
        let sha1 = format!("{:040x}", index + 1);
        libraries.push(json!({
            "name": format!("org.example:bench-lib-{index}:1.0.{index}"),
            "downloads": {
                "artifact": {
                    "path": relative,
                    "url": url,
                    "sha1": sha1,
                    "size": 1024 + index
                }
            }
        }));
    }
    let document = json!({
        "id": "benchmark-version",
        "type": "release",
        "time": "2026-01-01T00:00:00Z",
        "releaseTime": "2026-01-01T00:00:00Z",
        "mainClass": "net.minecraft.client.main.Main",
        "libraries": libraries,
        "downloads": {
            "client": {
                "url": "https://piston-data.mojang.com/v1/objects/0000000000000000000000000000000000000000/client.jar",
                "sha1": "0000000000000000000000000000000000000000",
                "size": 12345678
            },
            "assetIndex": {
                "id": "17",
                "url": "https://piston-meta.mojang.com/v1/packages/idx.json",
                "sha1": "1111111111111111111111111111111111111111",
                "size": 4096
            }
        }
    });
    document.to_string()
}

fn bench_protocol_parsing() -> Result<Vec<Value>, String> {
    let mut metrics = Vec::new();

    // 1. Parse the fixed v2 .torrent fixture.
    let parsed = parse_torrent(TORRENT_FIXTURE)
        .map_err(|error| format!("torrent fixture failed to parse: {error}"))?;
    let fixture_name = parsed.name;
    let fixture_hash = parsed.torrenthash;
    let fixture_files = parsed.files.len();
    let fixture_total_size = parsed.total_size;
    for _ in 0..TORRENT_PARSE_WARMUP {
        let _ = black_box(parse_torrent(black_box(TORRENT_FIXTURE)));
    }
    let start = Instant::now();
    for _ in 0..TORRENT_PARSE_ITERS {
        let _ = black_box(parse_torrent(black_box(TORRENT_FIXTURE)));
    }
    let elapsed = start.elapsed();
    metrics.push(base_metric(
        "parse_torrent_v2_fixture",
        "protocol",
        "Parse the fixture v2 .torrent document into torrent metadata (pure CPU).",
        TORRENT_PARSE_ITERS as u64,
        TORRENT_PARSE_WARMUP as u64,
        elapsed,
        TORRENT_FIXTURE.len() as u64,
        json!({
            "fixture": "crates/nodestone-core/tests/fixtures/seeding-fixture.torrent",
            "fixture_bytes": TORRENT_FIXTURE.len(),
            "fixture_name": fixture_name,
            "fixture_torrenthash": fixture_hash,
            "fixture_files": fixture_files,
            "fixture_total_size": fixture_total_size,
        }),
    ));

    // 2. Parse a synthetic legacy manifest with 500 torrent and 500 direct
    //    entries, including the full raw_kv index.
    let manifest_text = synthetic_manifest_json("http://127.0.0.1:1", MANIFEST_ENTRIES);
    let parsed_manifest = parse_manifest(&manifest_text)
        .map_err(|error| format!("synthetic manifest failed to parse: {error}"))?;
    if parsed_manifest.torrents.len() != MANIFEST_ENTRIES
        || parsed_manifest.direct_files.len() != MANIFEST_ENTRIES
        || parsed_manifest.raw_kv.len() != MANIFEST_ENTRIES * 2
    {
        return Err(format!(
            "synthetic manifest parsed unexpectedly: torrents={}, direct_files={}, raw_kv={}",
            parsed_manifest.torrents.len(),
            parsed_manifest.direct_files.len(),
            parsed_manifest.raw_kv.len()
        ));
    }
    for _ in 0..MANIFEST_PARSE_WARMUP {
        let _ = black_box(parse_manifest(black_box(manifest_text.as_str())));
    }
    let start = Instant::now();
    for _ in 0..MANIFEST_PARSE_ITERS {
        let _ = black_box(parse_manifest(black_box(manifest_text.as_str())));
    }
    let elapsed = start.elapsed();
    metrics.push(base_metric(
        "parse_manifest_legacy_1000_entries",
        "protocol",
        "Parse and validate a legacy manifest with 500 torrents, 500 direct files and 1000 raw_kv entries.",
        MANIFEST_PARSE_ITERS as u64,
        MANIFEST_PARSE_WARMUP as u64,
        elapsed,
        manifest_text.len() as u64,
        json!({
            "fixture_bytes": manifest_text.len(),
            "torrent_entries": MANIFEST_ENTRIES,
            "direct_file_entries": MANIFEST_ENTRIES,
            "raw_kv_entries": MANIFEST_ENTRIES * 2,
        }),
    ));

    // 3. Parse a synthetic version metadata document with 500 libraries.
    let version_text = version_fixture_json(VERSION_LIBRARIES);
    let parsed_version = parse_version_document(&version_text)
        .map_err(|error| format!("synthetic version document failed to parse: {error}"))?;
    // The parser keeps the client download, the asset index download entry
    // and every library artifact in `files`.
    let expected_version_files = VERSION_LIBRARIES + 2;
    if parsed_version.files.len() != expected_version_files
        || parsed_version.asset_index_url.is_empty()
    {
        return Err(format!(
            "synthetic version metadata parsed unexpectedly: files={}, asset_index_url_empty={}",
            parsed_version.files.len(),
            parsed_version.asset_index_url.is_empty()
        ));
    }
    for _ in 0..VERSION_PARSE_WARMUP {
        let _ = black_box(parse_version_document(black_box(version_text.as_str())));
    }
    let start = Instant::now();
    for _ in 0..VERSION_PARSE_ITERS {
        let _ = black_box(parse_version_document(black_box(version_text.as_str())));
    }
    let elapsed = start.elapsed();
    metrics.push(base_metric(
        "parse_version_metadata_500_libraries",
        "protocol",
        "Parse a version metadata document with a client download and 500 library artifacts.",
        VERSION_PARSE_ITERS as u64,
        VERSION_PARSE_WARMUP as u64,
        elapsed,
        version_text.len() as u64,
        json!({
            "fixture_bytes": version_text.len(),
            "library_entries": VERSION_LIBRARIES,
            "metadata_files": parsed_version.files.len(),
        }),
    ));

    // 4. Derive an NSFID from a direct URL.
    let sample_url = "https://libraries.minecraft.net/org/example/bench-lib/1.0/bench-lib-1.0.jar";
    let sample_nsfid =
        nsfid_from_url(sample_url).map_err(|error| format!("nsfid fixture: {error}"))?;
    for _ in 0..NSFID_WARMUP {
        let _ = black_box(nsfid_from_url(black_box(sample_url)));
    }
    let start = Instant::now();
    for _ in 0..NSFID_ITERS {
        let _ = black_box(nsfid_from_url(black_box(sample_url)));
    }
    let elapsed = start.elapsed();
    metrics.push(base_metric(
        "nsfid_from_url",
        "protocol",
        "Normalize a direct URL and encode its NSFID (base64 of the normalized URL).",
        NSFID_ITERS as u64,
        NSFID_WARMUP as u64,
        elapsed,
        sample_url.len() as u64,
        json!({
            "url": sample_url,
            "result": sample_nsfid,
        }),
    ));

    Ok(metrics)
}

// ---------------------------------------------------------------------------
// Local store (SQLite via rusqlite) benchmarks
// ---------------------------------------------------------------------------

fn bench_store(root: &Path) -> Result<Vec<Value>, String> {
    let store_dir = root.join("store");
    let store = Store::open(&store_dir).map_err(|error| format!("open store: {error}"))?;

    let mut kv = BTreeMap::new();
    for index in 0..STORE_NSCI_ROWS {
        let nsfid = format!("url:bench-store-{index}");
        let hash = format!("{:064x}", index + 1);
        kv.insert(nsfid, hash);
    }
    store
        .replace_nsci(&kv)
        .map_err(|error| format!("seed store: {error}"))?;
    for (nsfid, hash) in &kv {
        let row = store
            .lookup(nsfid)
            .map_err(|error| format!("lookup seeded row {nsfid}: {error}"))?
            .ok_or_else(|| format!("seeded row {nsfid} is missing"))?;
        if &row.torrenthash != hash {
            return Err(format!("seeded row {nsfid} has an unexpected torrenthash"));
        }
    }

    // 1. Replace all 500 rows in one transaction, 20 times.
    let start = Instant::now();
    for _ in 0..STORE_REPLACE_ITERS {
        store
            .replace_nsci(black_box(&kv))
            .map_err(|error| format!("replace_nsci failed: {error}"))?;
    }
    let replace_elapsed = start.elapsed();
    let replace_seconds = replace_elapsed.as_secs_f64();
    let replace_rows_per_sec = if replace_seconds > 0.0 {
        Some(round_to(
            (STORE_NSCI_ROWS * STORE_REPLACE_ITERS) as f64 / replace_seconds,
            1,
        ))
    } else {
        None
    };
    let replace_metric = base_metric(
        "store_replace_nsci_500_rows",
        "storage",
        "Replace a 500-row NSFID mapping inside one store transaction.",
        STORE_REPLACE_ITERS as u64,
        1,
        replace_elapsed,
        0,
        json!({
            "rows_per_iteration": STORE_NSCI_ROWS,
            "rows_per_sec": replace_rows_per_sec,
        }),
    );

    // 2. Point-lookup every row over 20 rounds (one SQLite query per lookup).
    let keys: Vec<&String> = kv.keys().collect();
    for key in keys.iter().take(100) {
        let _ = store
            .lookup(black_box(key.as_str()))
            .map_err(|error| format!("lookup warmup failed: {error}"))?;
    }
    let total_lookups = STORE_LOOKUP_ROUNDS * STORE_NSCI_ROWS;
    let start = Instant::now();
    let mut found = 0usize;
    for _ in 0..STORE_LOOKUP_ROUNDS {
        for key in &keys {
            if store
                .lookup(black_box(key.as_str()))
                .map_err(|error| format!("lookup failed: {error}"))?
                .is_some()
            {
                found += 1;
            }
        }
    }
    let lookup_elapsed = start.elapsed();
    if found != total_lookups {
        return Err(format!(
            "store lookups found {found} of {total_lookups} rows"
        ));
    }
    let lookup_metric = base_metric(
        "store_lookup_nsci_rows",
        "storage",
        "Point-lookup a stored NSFID row (one indexed SQLite query per operation).",
        total_lookups as u64,
        100,
        lookup_elapsed,
        0,
        json!({
            "rows_per_round": STORE_NSCI_ROWS,
            "rounds": STORE_LOOKUP_ROUNDS,
        }),
    );

    Ok(vec![replace_metric, lookup_metric])
}

// ---------------------------------------------------------------------------
// Client loopback benchmarks: list_torrents and direct HTTP download
// ---------------------------------------------------------------------------

fn client_manifest_json(
    base_url: &str,
    namespace: &str,
    direct_url: &str,
    direct_hash: &str,
    direct_size: usize,
    torrent_entries: usize,
) -> Result<Vec<u8>, String> {
    let direct_nsfid = nsfid_from_url(direct_url)
        .map_err(|error| format!("nsfid_from_url({direct_url}): {error}"))?;
    let mut torrents = Map::new();
    let mut raw_kv = Map::new();
    for index in 0..torrent_entries {
        let hash = format!("{:064x}", 0x4000_0000u64 + index as u64);
        raw_kv.insert(
            format!("url:bench-torrent-{index}"),
            Value::String(hash.clone()),
        );
        torrents.insert(
            hash.clone(),
            json!({"delivery": {"url": [format!("{base_url}/torrents/{hash}.torrent")]}}),
        );
    }
    raw_kv.insert(direct_nsfid, Value::String(direct_hash.to_string()));

    let mut direct_files = Map::new();
    direct_files.insert(
        direct_hash.to_string(),
        json!({"size": direct_size, "delivery": {"url": [direct_url]}}),
    );

    let manifest = json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-benchmark",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": {"raw_kv": Value::Object(raw_kv)},
        "assets": {
            "torrents": Value::Object(torrents),
            "direct_file": Value::Object(direct_files)
        }
    });
    serde_json::to_vec(&manifest).map_err(|error| format!("serialize manifest: {error}"))
}

fn sign_manifest(body: &[u8], namespace: &str) -> (String, String) {
    let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
    let verifying_key = signing_key.verifying_key();
    let key_id = [7u8; 8];

    let prehash = Blake2b512::digest(body);
    let signature = signing_key.sign(&prehash);
    let trusted_comment = format!("namespace: {namespace} revision: 1");
    let mut global_input = Vec::with_capacity(64 + trusted_comment.len());
    global_input.extend_from_slice(&signature.to_bytes());
    global_input.extend_from_slice(trusted_comment.as_bytes());
    let global_signature = signing_key.sign(&global_input);

    let mut blob = Vec::with_capacity(2 + key_id.len() + 64);
    blob.extend_from_slice(b"ED");
    blob.extend_from_slice(&key_id);
    blob.extend_from_slice(&signature.to_bytes());
    let signature_text = format!(
        "untrusted comment: nodestone benchmark\n{}\ntrusted comment: {}\n{}\n",
        base64_encode(&blob),
        trusted_comment,
        base64_encode(&global_signature.to_bytes()),
    );

    let mut public_blob = Vec::with_capacity(2 + key_id.len() + 32);
    public_blob.extend_from_slice(b"ED");
    public_blob.extend_from_slice(&key_id);
    public_blob.extend_from_slice(verifying_key.as_bytes());
    (signature_text, base64_encode(&public_blob))
}

type Route = (u16, Arc<Vec<u8>>);
type RouteTable = Mutex<HashMap<String, Route>>;

/// Minimal HTTP/1.1 server bound to an ephemeral loopback port.
///
/// It only understands `GET <path> HTTP/...` request lines and answers with
/// `Connection: close`; that is all `nodestone-core`'s HTTP client needs.
struct MockServer {
    addr: SocketAddr,
    routes: Arc<RouteTable>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn start() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|error| format!("bind mock HTTP server: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("mock HTTP server local_addr: {error}"))?;
        let routes: Arc<RouteTable> = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_routes = Arc::clone(&routes);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    continue;
                };
                handle_connection(&mut stream, &thread_routes);
            }
        });
        Ok(MockServer {
            addr,
            routes,
            stop,
            thread: Some(thread),
        })
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn route(&self, path: &str, status: u16, body: Arc<Vec<u8>>) {
        let mut routes = self
            .routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        routes.insert(path.to_string(), (status, body));
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_connection(stream: &mut TcpStream, routes: &RouteTable) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut header = Vec::with_capacity(512);
    let mut chunk = [0u8; 2048];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                header.extend_from_slice(&chunk[..read]);
                if header.windows(4).any(|window| window == b"\r\n\r\n")
                    || header.len() >= 16 * 1024
                {
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let request_line = header.split(|byte| *byte == b'\n').next().unwrap_or(&[]);
    let path = String::from_utf8_lossy(request_line)
        .split_whitespace()
        .nth(1)
        .map(str::to_string)
        .unwrap_or_else(|| "/".to_string());
    let route = {
        let routes = routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        routes.get(&path).cloned()
    };
    let (status, body) = route.unwrap_or_else(|| (404, Arc::new(b"not found".to_vec())));
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_slice());
    let _ = stream.flush();
}

fn bench_client_loopback(args: &Args, root: &Path) -> Result<Vec<Value>, String> {
    let setup_start = Instant::now();

    let file_len = args.download_mib * 1024 * 1024;
    let payload: Vec<u8> = (0..file_len)
        .map(|index| ((index.wrapping_mul(37) ^ (index >> 7)) & 0xff) as u8)
        .collect();
    let payload = Arc::new(payload);
    let direct_hash = sha256_hex(payload.as_slice());

    let server = MockServer::start()?;
    let base = server.base();
    let file_path = "/files/bench-direct.bin";
    let file_url = format!("{base}{file_path}");
    server.route(file_path, 200, Arc::clone(&payload));

    let namespace = "benchmark";
    let manifest_body = client_manifest_json(
        &base,
        namespace,
        &file_url,
        &direct_hash,
        file_len,
        MANIFEST_ENTRIES,
    )?;
    let (signature_text, public_key) = sign_manifest(&manifest_body, namespace);
    let manifest_path = format!("/v012/{namespace}/latest.json");
    let manifest_text = std::str::from_utf8(&manifest_body)
        .map_err(|error| format!("manifest is not UTF-8: {error}"))?;
    let revision = nodestone_core::protocol::manifest::unverified_revision(manifest_text)
        .map_err(|error| format!("manifest revision: {error}"))?;
    server.route(&manifest_path, 200, Arc::new(manifest_body));
    server.route(
        &format!("{manifest_path}.{revision}.minisig"),
        200,
        Arc::new(signature_text.into_bytes()),
    );

    let cache_dir = root.join("client-cache");
    let download_dir = root.join("client-downloads");
    let config = Config {
        providers: vec![Provider {
            namespace: namespace.to_string(),
            urls: vec![base],
            keys: vec![public_key],
            allow_legacy_signatures: false,
        }],
        cache_dir,
        download_dir: download_dir.clone(),
        options: Options {
            enable_dht: Some(false),
            enable_lsd: Some(false),
            manifest_ttl_seconds: 3600,
            metadata_verification: MetadataVerification::Disabled,
            ..Options::default()
        },
    };
    let client = Client::open(config).map_err(|error| format!("open client: {error}"))?;
    let revision = client
        .refresh_manifest()
        .map_err(|error| format!("refresh_manifest failed: {error}"))?;
    if revision != 1 {
        return Err(format!("expected manifest revision 1, got {revision}"));
    }
    let initial_listing = client
        .list_torrents()
        .map_err(|error| format!("initial list_torrents failed: {error}"))?;
    if initial_listing.len() != MANIFEST_ENTRIES {
        return Err(format!(
            "expected {MANIFEST_ENTRIES} torrent listings, got {}",
            initial_listing.len()
        ));
    }
    let setup_ms = setup_start.elapsed().as_secs_f64() * 1000.0;

    // 1. list_torrents: clone the cached manifest and build owned listings.
    for _ in 0..LIST_TORRENTS_WARMUP {
        let _ = black_box(
            client
                .list_torrents()
                .map_err(|error| format!("list_torrents warmup failed: {error}"))?,
        );
    }
    let start = Instant::now();
    let mut listed = 0usize;
    for _ in 0..LIST_TORRENTS_ITERS {
        let batch = client
            .list_torrents()
            .map_err(|error| format!("list_torrents failed: {error}"))?;
        listed = batch.len();
        let _ = black_box(batch);
    }
    let list_elapsed = start.elapsed();
    if listed != MANIFEST_ENTRIES {
        return Err(format!(
            "expected {MANIFEST_ENTRIES} torrent listings, got {listed}"
        ));
    }
    let list_seconds = list_elapsed.as_secs_f64();
    let list_rows_per_sec = if list_seconds > 0.0 {
        Some(round_to(
            LIST_TORRENTS_ITERS as f64 * MANIFEST_ENTRIES as f64 / list_seconds,
            1,
        ))
    } else {
        None
    };
    let list_metric = base_metric(
        "client_list_torrents_500",
        "client",
        "Return owned TorrentListing values for 500 cached torrents without refreshing the manifest.",
        LIST_TORRENTS_ITERS as u64,
        LIST_TORRENTS_WARMUP as u64,
        list_elapsed,
        0,
        json!({
            "manifest_torrents": MANIFEST_ENTRIES,
            "listed_per_iteration": MANIFEST_ENTRIES,
            "listings_per_sec": list_rows_per_sec,
            "setup_ms": round_to(setup_ms, 3),
        }),
    );

    // 2. Direct download from the loopback HTTP server through the public
    //    Client::download_files path (includes SHA-256 verification).
    let mut details = Vec::with_capacity(args.http_iterations);
    let mut total_transfer = Duration::ZERO;
    let mut total_frames = 0u64;
    let mut total_terminal_frames = 0u64;
    for iteration in 0..args.http_iterations {
        let target = format!("direct-bench-{iteration}.bin");
        let requests = [FileRequest {
            nsfid_or_url: file_url.clone(),
            target_path: Some(target.clone()),
        }];
        let mut frames: u64 = 0;
        let mut terminal_frames: u64 = 0;
        let mut batch_scope_frames: u64 = 0;
        let mut max_bytes_done: i64 = 0;
        let mut on_progress = |frame: Progress| {
            frames += 1;
            if frame.terminal {
                terminal_frames += 1;
            }
            if frame.scope == ProgressScope::Batch {
                batch_scope_frames += 1;
            }
            max_bytes_done = max_bytes_done.max(frame.bytes_done);
        };
        let start = Instant::now();
        let outcome = client
            .download_files(&requests, Some(&mut on_progress), None)
            .map_err(|error| format!("download_files iteration {iteration} failed: {error}"))?;
        let elapsed = start.elapsed();
        drop(on_progress);
        total_transfer += elapsed;
        total_frames += frames;
        total_terminal_frames += terminal_frames;

        let file_count = outcome.files().count();
        let failure_count = outcome.failures().count();
        if file_count != 1 || failure_count != 0 {
            return Err(format!(
                "iteration {iteration}: expected one successful file, got files={file_count}, failures={failure_count}"
            ));
        }
        let local_path = outcome
            .files()
            .next()
            .map(|file| PathBuf::from(&file.local_path))
            .ok_or_else(|| format!("iteration {iteration}: missing file outcome"))?;
        let metadata = fs::metadata(&local_path)
            .map_err(|error| format!("stat {}: {error}", local_path.display()))?;
        if metadata.len() != file_len as u64 {
            return Err(format!(
                "iteration {iteration}: {} has {} bytes, expected {file_len}",
                local_path.display(),
                metadata.len()
            ));
        }
        // Verify the bytes outside the timed region; the benchmark measures
        // transfer + progress + client verification, not this extra re-read.
        let downloaded_hash = sha256_file(&local_path)?;
        if downloaded_hash != direct_hash {
            return Err(format!(
                "iteration {iteration}: downloaded SHA-256 mismatch"
            ));
        }
        let expected_path = download_dir.join(&target);
        if local_path != expected_path {
            return Err(format!(
                "iteration {iteration}: downloaded to {}, expected {}",
                local_path.display(),
                expected_path.display()
            ));
        }
        let seconds = elapsed.as_secs_f64();
        let per_iteration_mib_s = if seconds > 0.0 {
            file_len as f64 / (1024.0 * 1024.0) / seconds
        } else {
            0.0
        };
        let frames_per_mib = frames as f64 / (file_len as f64 / (1024.0 * 1024.0));
        details.push(json!({
            "iteration": iteration,
            "target": target,
            "local_path": local_path.display().to_string(),
            "elapsed_ms": round_to(seconds * 1000.0, 3),
            "throughput_mib_s": round_to(per_iteration_mib_s, 3),
            "progress_frames": frames,
            "progress_terminal_frames": terminal_frames,
            "progress_batch_scope_frames": batch_scope_frames,
            "progress_frames_per_mib": round_to(frames_per_mib, 2),
            "max_bytes_done": max_bytes_done,
        }));
    }
    client.shutdown();
    drop(client);

    let effective_iterations = args.http_iterations as u64;
    let total_mib = (file_len as f64 / (1024.0 * 1024.0)) * effective_iterations as f64;
    let download_metric = base_metric(
        "client_http_direct_download_loopback",
        "transfer",
        "Download a generated direct file from an in-process loopback HTTP server through Client::download_files (includes SHA-256 verification).",
        effective_iterations,
        0,
        total_transfer,
        file_len as u64,
        json!({
            "file_bytes": file_len,
            "file_sha256": direct_hash,
            "manifest_torrent_entries": MANIFEST_ENTRIES,
            "progress_frames_total": total_frames,
            "progress_terminal_frames_total": total_terminal_frames,
            "progress_frames_avg_per_iteration": round_to(total_frames as f64 / effective_iterations as f64, 2),
            "progress_frames_per_mib": round_to(total_frames as f64 / total_mib, 2),
            "details": details,
        }),
    );

    Ok(vec![list_metric, download_metric])
}

// ---------------------------------------------------------------------------
// Local loopback seeding/download benchmark (libtorrent via nodestone-engine)
// ---------------------------------------------------------------------------

static NEXT_PORT_BLOCK: AtomicU16 = AtomicU16::new(0);
static PORT_BASE: OnceLock<u16> = OnceLock::new();

fn port_range() -> (u16, u16) {
    let base = *PORT_BASE.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        20_000 + ((nanos % 150) as u16) * 100
    });
    let block = NEXT_PORT_BLOCK.fetch_add(1, Ordering::SeqCst);
    let start = base + (block % 400) * 40;
    (start, start + 30)
}

fn engine_config(download_dir: &Path, listen_start: u16, listen_end: u16) -> SessionConfig {
    SessionConfig {
        download_dir: download_dir.to_path_buf(),
        listen_port_start: listen_start,
        listen_port_end: listen_end,
        enable_dht: false,
        enable_lsd: false,
        proxy_mode: ProxyMode::Disabled,
        nat_traversal: NatTraversal::Off,
        ..SessionConfig::default()
    }
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn describe_engine_status(status: &TorrentStatus) -> String {
    format!(
        "state={:?} has_metadata={} seeding={} finished={} paused={} errc={} progress={:.3} total={} done={} wanted={} wanted_done={} peers={} seeds={}",
        status.state,
        status.has_metadata,
        status.is_seeding,
        status.is_finished,
        status.is_paused,
        status.errc,
        status.progress,
        status.total,
        status.total_done,
        status.total_wanted,
        status.total_wanted_done,
        status.num_peers,
        status.num_seeds,
    )
}

fn write_engine_seed(dir: &Path) -> Result<(), String> {
    let hello_path = dir.join(ENGINE_FIXTURE_NAME).join("docs").join("hello.txt");
    let blob_path = dir.join(ENGINE_FIXTURE_NAME).join("data").join("blob.bin");
    if let Some(parent) = hello_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    if let Some(parent) = blob_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    fs::write(&hello_path, ENGINE_HELLO)
        .map_err(|error| format!("write {}: {error}", hello_path.display()))?;
    let blob: Vec<u8> = (0..ENGINE_BLOB_LEN)
        .map(|index| ((index * 7 + 3) & 0xff) as u8)
        .collect();
    fs::write(&blob_path, blob)
        .map_err(|error| format!("write {}: {error}", blob_path.display()))?;
    Ok(())
}

fn verify_engine_files(dir: &Path, timeout: Duration) -> Result<(), String> {
    let hello_path = dir.join(ENGINE_FIXTURE_NAME).join("docs").join("hello.txt");
    let blob_path = dir.join(ENGINE_FIXTURE_NAME).join("data").join("blob.bin");
    let ready = wait_until(timeout, || {
        fs::metadata(&hello_path)
            .map(|metadata| metadata.len() == ENGINE_HELLO.len() as u64)
            .unwrap_or(false)
            && fs::metadata(&blob_path)
                .map(|metadata| metadata.len() == ENGINE_BLOB_LEN as u64)
                .unwrap_or(false)
    });
    if !ready {
        return Err(format!(
            "downloaded fixture files were not materialised under {}",
            dir.join(ENGINE_FIXTURE_NAME).display()
        ));
    }
    let hello =
        fs::read(&hello_path).map_err(|error| format!("read {}: {error}", hello_path.display()))?;
    if hello != ENGINE_HELLO {
        return Err("downloaded docs/hello.txt does not match the fixture".to_string());
    }
    let blob =
        fs::read(&blob_path).map_err(|error| format!("read {}: {error}", blob_path.display()))?;
    if blob.len() != ENGINE_BLOB_LEN
        || !blob
            .iter()
            .enumerate()
            .all(|(index, byte)| *byte == ((index * 7 + 3) & 0xff) as u8)
    {
        return Err("downloaded data/blob.bin does not match the fixture".to_string());
    }
    Ok(())
}

fn bench_engine_loopback(iterations: usize, root: &Path) -> Result<Value, String> {
    let payload_bytes = (ENGINE_HELLO.len() + ENGINE_BLOB_LEN) as u64;
    let base_dir = root.join("engine-loopback");
    let seed_dir = base_dir.join("seed");
    write_engine_seed(&seed_dir)?;

    let setup_start = Instant::now();
    let (seed_start, seed_end) = port_range();
    let seeder = Session::new(&engine_config(&seed_dir, seed_start, seed_end))
        .map_err(|error| format!("create seeder session: {error}"))?;
    let mut seed_options = AddTorrentOptions::new(&seed_dir);
    seed_options.force_recheck = true;
    let seed_id = seeder
        .add_torrent(ENGINE_FIXTURE, &seed_options)
        .map_err(|error| format!("seeder add_torrent: {error}"))?;
    let seed_port = seeder
        .listen_port()
        .map_err(|error| format!("seeder listen_port: {error}"))?;
    let seeded = wait_until(Duration::from_secs(20), || {
        match seeder.torrent_status(&seed_id) {
            Ok(status) => {
                status.is_seeding
                    && status.total_done == payload_bytes
                    && status.total_wanted == payload_bytes
            }
            Err(_) => false,
        }
    });
    if !seeded {
        let status = match seeder.torrent_status(&seed_id) {
            Ok(status) => describe_engine_status(&status),
            Err(error) => format!("status error: {error}"),
        };
        return Err(format!("seeder did not become ready within 20s: {status}"));
    }
    let seeder_setup_ms = setup_start.elapsed().as_secs_f64() * 1000.0;

    let mut details = Vec::with_capacity(iterations);
    let mut total_transfer = Duration::ZERO;
    for iteration in 0..iterations {
        let leech_dir = base_dir.join(format!("leech-{iteration}"));
        fs::create_dir_all(&leech_dir)
            .map_err(|error| format!("create {}: {error}", leech_dir.display()))?;
        let (leech_start, leech_end) = port_range();
        let leecher = Session::new(&engine_config(&leech_dir, leech_start, leech_end))
            .map_err(|error| format!("create leecher session {iteration}: {error}"))?;
        let mut leech_options = AddTorrentOptions::new(&leech_dir);
        leech_options.initial_peers = vec![format!("127.0.0.1:{seed_port}")];
        let seeder_upload_before = seeder
            .torrent_status(&seed_id)
            .map(|status| status.total_upload)
            .unwrap_or(0);

        let start = Instant::now();
        let leech_id = leecher
            .add_torrent(ENGINE_FIXTURE, &leech_options)
            .map_err(|error| format!("leecher add_torrent {iteration}: {error}"))?;
        let finished = wait_until(Duration::from_secs(30), || {
            match leecher.torrent_status(&leech_id) {
                Ok(status) => {
                    status.is_finished
                        && status.total_wanted_done == status.total_wanted
                        && status.total_wanted == payload_bytes
                        && status.errc == 0
                }
                Err(_) => false,
            }
        });
        let elapsed = start.elapsed();
        let leech_status = leecher
            .torrent_status(&leech_id)
            .map_err(|error| format!("leecher status {iteration}: {error}"))?;
        if !finished {
            return Err(format!(
                "leecher iteration {iteration} did not finish within 30s: {}",
                describe_engine_status(&leech_status)
            ));
        }
        verify_engine_files(&leech_dir, Duration::from_secs(10))?;
        let accounted = wait_until(Duration::from_secs(5), || {
            match seeder.torrent_status(&seed_id) {
                Ok(status) => {
                    status.total_upload >= seeder_upload_before.saturating_add(payload_bytes)
                }
                Err(_) => false,
            }
        });
        let seeder_upload_after = seeder
            .torrent_status(&seed_id)
            .map(|status| status.total_upload)
            .unwrap_or(seeder_upload_before);
        let uploaded_delta = seeder_upload_after.saturating_sub(seeder_upload_before);
        leecher
            .shutdown()
            .map_err(|error| format!("shutdown leecher {iteration}: {error}"))?;
        drop(leecher);
        total_transfer += elapsed;
        let seconds = elapsed.as_secs_f64();
        let throughput_mib_s = if seconds > 0.0 {
            payload_bytes as f64 / (1024.0 * 1024.0) / seconds
        } else {
            0.0
        };
        details.push(json!({
            "iteration": iteration,
            "elapsed_ms": round_to(seconds * 1000.0, 3),
            "throughput_mib_s": round_to(throughput_mib_s, 3),
            "leecher_download_bytes": leech_status.total_download,
            "leecher_upload_bytes": leech_status.total_upload,
            "seeder_upload_delta_bytes": uploaded_delta,
            "seeder_upload_accounted": accounted,
            "leecher_peers": leech_status.num_peers,
            "leecher_state": format!("{:?}", leech_status.state),
        }));
    }
    seeder
        .shutdown()
        .map_err(|error| format!("shutdown seeder: {error}"))?;
    drop(seeder);

    Ok(base_metric(
        "engine_loopback_seed_download",
        "transfer",
        "Seed the fixed engine fixture from a local libtorrent session and download it with a fresh leecher session over 127.0.0.1 (no trackers, DHT or LSD).",
        iterations as u64,
        0,
        total_transfer,
        payload_bytes,
        json!({
            "fixture": "crates/nodestone-engine/tests/fixtures/nse-fixture.torrent",
            "fixture_bytes": ENGINE_FIXTURE.len(),
            "payload_bytes": payload_bytes,
            "seeder_setup_ms": round_to(seeder_setup_ms, 3),
            "leecher_sessions_created": iterations,
            "details": details,
        }),
    ))
}

// ---------------------------------------------------------------------------
// Environment and orchestration
// ---------------------------------------------------------------------------

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(tag: &str) -> Result<Self, String> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "nodestone-benchmark-{tag}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&root)
            .map_err(|error| format!("create temp root {}: {error}", root.display()))?;
        Ok(TempRoot(root))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn command_version(program: &str) -> Option<String> {
    let output = std::process::Command::new(program)
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn cpuinfo_model() -> Option<String> {
    let text = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if matches!(key, "model name" | "Hardware" | "Processor") {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn cpu_model() -> Option<String> {
    std::env::var("PROCESSOR_IDENTIFIER")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(cpuinfo_model)
}

fn os_version() -> Option<String> {
    if cfg!(target_os = "windows") {
        let output = std::process::Command::new("cmd")
            .args(["/C", "ver"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return (!text.is_empty()).then_some(text);
    }
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    let release = release.trim();
    (!release.is_empty()).then(|| release.to_string())
}

fn environment_info() -> Value {
    json!({
        "os": std::env::consts::OS,
        "os_family": std::env::consts::FAMILY,
        "os_version": os_version(),
        "cpu_arch": std::env::consts::ARCH,
        "cpu_model": cpu_model(),
        "logical_cpus": thread::available_parallelism().map(|count| count.get()).unwrap_or(0),
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "rustc_version": command_version("rustc"),
        "cargo_version": command_version("cargo"),
        "core_version": nodestone_core::SDK_VERSION,
        "ncp_version": nodestone_core::NCP_VERSION,
        "libtorrent_version": nodestone_core::libtorrent_version(),
    })
}

fn run(args: Args) -> Result<(), String> {
    let started = Instant::now();
    let root = TempRoot::new("run")?;

    let mut metrics = Vec::new();
    metrics.extend(bench_protocol_parsing()?);
    metrics.extend(bench_store(root.path())?);
    metrics.extend(bench_client_loopback(&args, root.path())?);
    metrics.push(bench_engine_loopback(
        args.loopback_iterations,
        root.path(),
    )?);
    let total_elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let report = json!({
        "tool": "nodestone-benchmark",
        "schema_version": 1,
        "environment": environment_info(),
        "parameters": {
            "http_iterations": args.http_iterations,
            "loopback_iterations": args.loopback_iterations,
            "download_mib": args.download_mib,
        },
        "metrics": metrics,
        "total_elapsed_ms": round_to(total_elapsed_ms, 3),
    });
    let text = serde_json::to_string_pretty(&report)
        .map_err(|error| format!("serialize report: {error}"))?;
    println!("{text}");
    Ok(())
}

fn main() {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => {
            println!("{}", usage());
            return;
        }
        Err(error) => {
            eprintln!("benchmark: {error}\n\n{}", usage());
            std::process::exit(2);
        }
    };
    if let Err(error) = run(args) {
        eprintln!("benchmark failed: {error}");
        std::process::exit(1);
    }
}
