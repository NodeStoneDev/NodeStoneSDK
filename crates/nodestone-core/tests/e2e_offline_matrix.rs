//! Offline end-to-end coverage for roadmap item 4: multi-provider manifest
//! merging and fallback, revision rollback refusal, short manifest TTL cache
//! expiry, explicit proxy / `no_proxy` exemption, request timeouts and
//! slow/stalled source fallback, mixed batches with `fail_fast`, the real
//! `max_parallel_torrents` concurrency cap, the metered-network admission
//! policy and the UTC-day upload quota bookkeeping.
//!
//! Every test is self-contained: it only talks to loopback mock HTTP servers
//! and local engine sessions, so it runs deterministically without public
//! network access.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blake2::digest::Digest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::Sha256;

use nodestone_core::config::{
    Config, NetworkCost, Options, Provider, ProxyConfig, ProxyMode, UploadLimits,
};
use nodestone_core::error::ErrorCode;
use nodestone_core::protocol::torrent::parse_torrent;
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::store::Store;
use nodestone_core::types::{BatchItem, FileRequest, Progress, ProgressScope, SeedState};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client};

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const ALPHA_URL: &str = "http://libraries.minecraft.net/fixture/alpha.txt";
const BETA_URL: &str = "http://piston-meta.mojang.com/fixture/beta.txt";
/// Origin URL of the variant torrent's second file (its file tree uses a
/// different host name, see [`variant_torrent`]).
const BETA_VARIANT_URL: &str = "http://piston-met2.mojang.com/fixture/beta.txt";
const ALPHA_BODY: &[u8] = b"nodestone seeding fixture: alpha\n";
const BETA_BODY: &[u8] = b"nodestone seeding fixture: beta\n";

// ---------------------------------------------------------------------------
// Local loopback HTTP mock server
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum Route {
    Normal {
        status: u16,
        body: Vec<u8>,
    },
    /// Accepts the request and never answers (until the server is dropped).
    Hung,
    /// Announces `total` bytes and then trickles one byte every `delay_ms`.
    Trickle {
        total: u64,
        delay_ms: u64,
    },
}

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::new(Mutex::new(HashMap::new()));
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_log = Arc::clone(&log);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let routes = Arc::clone(&server_routes);
                let log = Arc::clone(&server_log);
                let stop = Arc::clone(&server_stop);
                thread::spawn(move || handle_connection(stream, routes, log, stop));
            }
        });
        TestServer {
            addr,
            routes,
            log,
            stop,
            thread: Some(thread),
        }
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn route(&self, path: &str, route: Route) {
        self.routes.lock().unwrap().insert(path.to_string(), route);
    }

    fn normal(&self, path: &str, status: u16, body: impl Into<Vec<u8>>) {
        self.route(
            path,
            Route::Normal {
                status,
                body: body.into(),
            },
        );
    }

    fn hits(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = [0u8; 8192];
    let mut request = Vec::new();
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let target = String::from_utf8_lossy(&request)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    log.lock().unwrap().push(target.clone());
    let route = routes
        .lock()
        .unwrap()
        .get(&target)
        .cloned()
        .unwrap_or(Route::Normal {
            status: 404,
            body: b"not found".to_vec(),
        });
    match route {
        Route::Normal { status, body } => {
            let reason = match status {
                200 => "OK",
                404 => "Not Found",
                500 => "Internal Server Error",
                _ => "Status",
            };
            let header = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
        Route::Hung => {
            let started = Instant::now();
            while !stop.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(8) {
                thread::sleep(Duration::from_millis(25));
            }
        }
        Route::Trickle { total, delay_ms } => {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n"
            );
            if stream.write_all(header.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            let byte = [0u8; 1];
            let started = Instant::now();
            let mut written = 0u64;
            while written < total
                && written < 10_000
                && !stop.load(Ordering::SeqCst)
                && started.elapsed() < Duration::from_secs(12)
            {
                if stream.write_all(&byte).is_err() {
                    break;
                }
                let _ = stream.flush();
                written += 1;
                thread::sleep(Duration::from_millis(delay_ms));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Temp dirs, hashing, manifest signing and client helpers
// ---------------------------------------------------------------------------

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = base.join(format!(
            "nodestone-e2e-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("cache")).unwrap();
        std::fs::create_dir_all(root.join("downloads")).unwrap();
        TempRoot(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn cache(&self) -> PathBuf {
        self.0.join("cache")
    }

    fn downloads(&self) -> PathBuf {
        self.0.join("downloads")
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Disjoint listen-port ranges per client, so parallel tests never fight over
/// the default 6881..6891 window.
fn next_ports() -> (i32, i32) {
    static NEXT: AtomicI32 = AtomicI32::new(0);
    let block = NEXT.fetch_add(1, Ordering::SeqCst);
    let base = 24_000 + (std::process::id() as i32 % 200) * 40;
    let start = base + block * 20;
    (start, start + 9)
}

fn test_options() -> Options {
    let (start, end) = next_ports();
    Options {
        enable_dht: Some(false),
        enable_lsd: Some(false),
        manifest_ttl_seconds: -1,
        listen_port_start: start,
        listen_port_end: end,
        ..Options::default()
    }
}

fn sign_manifest(body: &[u8], namespace: &str) -> (String, String) {
    let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
    let key_id = [7u8; 8];
    let prehash = Blake2b512::digest(body);
    let signature = signing_key.sign(&prehash);
    let trusted_comment = format!("namespace: {namespace} revision: 1");
    let mut global_message = Vec::new();
    global_message.extend_from_slice(&signature.to_bytes());
    global_message.extend_from_slice(trusted_comment.as_bytes());
    let global = signing_key.sign(&global_message);

    let mut signature_blob = b"ED".to_vec();
    signature_blob.extend_from_slice(&key_id);
    signature_blob.extend_from_slice(&signature.to_bytes());
    let signature_text = format!(
        "untrusted comment: nodestone test\n{}\ntrusted comment: {}\n{}\n",
        base64_encode(&signature_blob),
        trusted_comment,
        base64_encode(&global.to_bytes())
    );

    let mut public_blob = b"ED".to_vec();
    public_blob.extend_from_slice(&key_id);
    public_blob.extend_from_slice(signing_key.verifying_key().as_bytes());
    (signature_text, base64_encode(&public_blob))
}

fn provider(namespace: &str, urls: Vec<String>, public_key: &str) -> Provider {
    Provider {
        namespace: namespace.to_string(),
        urls,
        keys: vec![public_key.to_string()],
        allow_legacy_signatures: false,
    }
}

fn manifest_body(
    namespace: &str,
    revision: i64,
    raw_kv: Value,
    torrents: Value,
    direct_file: Value,
) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": revision,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": raw_kv },
        "assets": { "torrents": torrents, "direct_file": direct_file }
    }))
    .unwrap()
}

/// Installs a signed manifest (and its `.minisig`) on the local mock server.
/// Returns (manifest path, public key that verifies it).
fn serve_manifest(
    server: &TestServer,
    namespace: &str,
    revision: i64,
    raw_kv: Value,
    torrents: Value,
    direct_file: Value,
) -> (String, String) {
    let body = manifest_body(namespace, revision, raw_kv, torrents, direct_file);
    let (signature, public_key) = sign_manifest(&body, namespace);
    let path = format!("/v012/{namespace}/latest.json");
    server.normal(&path, 200, body);
    server.normal(
        &format!("{path}.{revision}.minisig"),
        200,
        signature.into_bytes(),
    );
    (path, public_key)
}

fn raw_kv(entries: &[(&str, &str)]) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert((*key).to_string(), Value::String((*value).to_string()));
    }
    Value::Object(map)
}

fn direct_entries(entries: Vec<(String, Value)>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert(key, value);
    }
    Value::Object(map)
}

fn integrated_entry(body: &[u8]) -> (String, Value) {
    let hash = sha256_hex(body);
    let entry = json!({
        "size": body.len(),
        "delivery": { "integrated": { "payload": base64_encode(body) } }
    });
    (hash, entry)
}

fn url_entry(hash: &str, size: usize, urls: Vec<String>) -> (String, Value) {
    (
        hash.to_string(),
        json!({
            "size": size,
            "delivery": { "url": urls }
        }),
    )
}

fn manifest_hits(server: &TestServer, namespace: &str) -> usize {
    let path = format!("/v012/{namespace}/latest.json");
    server.hits().iter().filter(|hit| **hit == path).count()
}

fn file_frame_indices(frames: &[Progress]) -> Vec<usize> {
    frames
        .iter()
        .filter(|frame| frame.scope == ProgressScope::File && !frame.terminal)
        .filter_map(|frame| frame.item_index)
        .collect()
}

/// Replaces the fixture's 22-byte info-dictionary name with another 22-byte
/// name, producing a second valid BitTorrent v2 torrent with identical files
/// but a different info hash. Used to observe real torrent concurrency.
fn variant_torrent() -> Vec<u8> {
    // Both file-tree host names appear twice (file tree + ns-mirrors). Replacing
    // them with same-length host names changes the info hash and gives the
    // variant files their own origin URLs/nsfids, so expanding one torrent does
    // not overwrite the URL rows that resolve to the other one.
    let mut bytes = TORRENT.to_vec();
    for (needle, replacement) in [
        (
            &b"libraries.minecraft.net"[..],
            &b"fixtures1.minecraft.net"[..],
        ),
        (
            &b"piston-meta.mojang.com"[..],
            &b"piston-met2.mojang.com"[..],
        ),
    ] {
        assert_eq!(needle.len(), replacement.len());
        let positions: Vec<usize> = bytes
            .windows(needle.len())
            .enumerate()
            .filter(|(_, window)| *window == needle)
            .map(|(position, _)| position)
            .collect();
        assert_eq!(
            positions.len(),
            2,
            "host must occur in the tree and mirrors"
        );
        for position in positions {
            bytes[position..position + needle.len()].copy_from_slice(replacement);
        }
    }
    bytes
}

// ---------------------------------------------------------------------------
// 1. Multi-provider manifests: merge, partial failure, add_provider
// ---------------------------------------------------------------------------

#[test]
fn multi_provider_manifest_merges_and_falls_back_when_one_provider_fails() {
    let server = TestServer::start();
    let base = server.base();

    let alpha_body = b"alpha-rev3";
    let beta_body = b"beta-rev5";
    let (alpha_hash, alpha_entry) = integrated_entry(alpha_body);
    let (beta_hash, beta_entry) = integrated_entry(beta_body);
    let (_, key) = serve_manifest(
        &server,
        "alpha",
        3,
        json!({}),
        json!({}),
        direct_entries(vec![(alpha_hash.clone(), alpha_entry)]),
    );
    serve_manifest(
        &server,
        "beta",
        5,
        json!({}),
        json!({}),
        direct_entries(vec![(beta_hash.clone(), beta_entry)]),
    );

    let temp = TempRoot::new("providers");
    let client = Client::open(Config {
        providers: vec![
            provider("alpha", vec![base.clone()], &key),
            provider("beta", vec![base.clone()], &key),
        ],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: test_options(),
    })
    .unwrap();

    // Nothing is refreshed just by opening the client.
    assert_eq!(client.provider_count(), 2);
    assert_eq!(client.providers()[0].namespace, "alpha");
    assert_eq!(client.provider_at(1).unwrap().namespace, "beta");
    assert_eq!(
        client.provider_at(2).unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    assert_eq!(client.local_revision(), -1);
    assert_eq!(client.provider_revision("alpha").unwrap(), -1);
    assert_eq!(client.provider_revision("beta").unwrap(), -1);

    // A full refresh merges both providers in order and returns the highest
    // merged revision. `local_revision` reports the first provider's revision
    // (the headline number for launchers), while each provider keeps its own.
    assert_eq!(client.refresh_manifest().unwrap(), 5);
    assert_eq!(client.local_revision(), 3);
    assert_eq!(client.provider_revision("alpha").unwrap(), 3);
    assert_eq!(client.provider_revision("beta").unwrap(), 5);
    assert_eq!(client.provider_revision("missing").unwrap(), -1);

    let outcome = client
        .download_files(
            &[
                FileRequest {
                    nsfid_or_url: format!("sha256:{alpha_hash}"),
                    target_path: Some("alpha.bin".to_string()),
                },
                FileRequest {
                    nsfid_or_url: format!("sha256:{beta_hash}"),
                    target_path: Some("beta.bin".to_string()),
                },
            ],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 2, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp.downloads().join("alpha.bin")).unwrap(),
        alpha_body
    );
    assert_eq!(
        std::fs::read(temp.downloads().join("beta.bin")).unwrap(),
        beta_body
    );

    // Partial failure: alpha advances to revision 4 while beta's source is
    // gone. The refresh still succeeds, beta keeps its cached revision 5, and
    // both the new alpha file and the cached beta file stay usable.
    let alpha4_body = b"alpha-rev4";
    let (alpha4_hash, alpha4_entry) = integrated_entry(alpha4_body);
    serve_manifest(
        &server,
        "alpha",
        4,
        json!({}),
        json!({}),
        direct_entries(vec![(alpha4_hash.clone(), alpha4_entry)]),
    );
    server.normal("/v012/beta/latest.json", 404, b"gone".to_vec());
    server.normal("/v012/beta/latest.json.5.minisig", 404, b"gone".to_vec());

    assert_eq!(client.refresh_manifest().unwrap(), 5);
    assert_eq!(client.provider_revision("alpha").unwrap(), 4);
    assert_eq!(client.provider_revision("beta").unwrap(), 5);
    assert_eq!(client.local_revision(), 4);

    let outcome = client
        .download_files(
            &[
                FileRequest {
                    nsfid_or_url: format!("sha256:{alpha4_hash}"),
                    target_path: Some("alpha4.bin".to_string()),
                },
                FileRequest {
                    nsfid_or_url: format!("sha256:{beta_hash}"),
                    target_path: Some("beta2.bin".to_string()),
                },
            ],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 2, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp.downloads().join("alpha4.bin")).unwrap(),
        alpha4_body
    );
    assert_eq!(
        std::fs::read(temp.downloads().join("beta2.bin")).unwrap(),
        beta_body
    );

    // When every provider fails but a usable cached manifest exists, the
    // refresh keeps serving the cache and returns the highest provider
    // revision (0.4 contract); provider revisions stay untouched.
    server.normal("/v012/alpha/latest.json", 404, b"gone".to_vec());
    server.normal("/v012/alpha/latest.json.4.minisig", 404, b"gone".to_vec());
    assert_eq!(client.refresh_manifest().unwrap(), 5);
    assert_eq!(client.local_revision(), 4);
    assert_eq!(client.provider_revision("alpha").unwrap(), 4);
    assert_eq!(client.provider_revision("beta").unwrap(), 5);

    // add_provider(): a fresh client only registers the provider it is given
    // and picks up the cached manifest of an added provider locally, with no
    // network request, merging revisions and direct-file indexes.
    let second_temp = TempRoot::new("add-provider");
    let second = Client::open(Config {
        providers: vec![provider("alpha", vec![base.clone()], &key)],
        cache_dir: temp.cache(),
        download_dir: second_temp.downloads(),
        options: test_options(),
    })
    .unwrap();
    assert_eq!(second.provider_count(), 1);
    assert_eq!(second.local_revision(), 4);
    assert_eq!(second.provider_revision("beta").unwrap(), -1);

    let hits_before = server.hits().len();
    second
        .add_provider(&provider("beta", vec![base.clone()], &key))
        .unwrap();
    assert_eq!(
        server.hits().len(),
        hits_before,
        "add_provider must only read the local cache"
    );
    assert_eq!(second.provider_count(), 2);
    assert_eq!(second.providers()[1].namespace, "beta");
    assert_eq!(second.local_revision(), 4);
    assert_eq!(second.provider_revision("alpha").unwrap(), 4);
    assert_eq!(second.provider_revision("beta").unwrap(), 5);

    let outcome = second
        .download_files(
            &[
                FileRequest {
                    nsfid_or_url: format!("sha256:{alpha4_hash}"),
                    target_path: Some("added-alpha.bin".to_string()),
                },
                FileRequest {
                    nsfid_or_url: format!("sha256:{beta_hash}"),
                    target_path: Some("added-beta.bin".to_string()),
                },
            ],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 2, "{outcome:?}");
    assert_eq!(
        std::fs::read(second_temp.downloads().join("added-alpha.bin")).unwrap(),
        alpha4_body
    );
    assert_eq!(
        std::fs::read(second_temp.downloads().join("added-beta.bin")).unwrap(),
        beta_body
    );

    // A duplicate namespace is refused before touching the cache or network.
    let error = second
        .add_provider(&provider("beta", vec![base.clone()], &key))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
    assert!(
        error.message.contains("already registered"),
        "{}",
        error.message
    );
    assert_eq!(server.hits().len(), hits_before);
}

// ---------------------------------------------------------------------------
// 2. Revision rollback: refused, cached state survives, enforced on restart
// ---------------------------------------------------------------------------

#[test]
fn revision_rollback_is_refused_and_cached_revision_survives_restart() {
    let server = TestServer::start();
    let base = server.base();

    let rev2_body = b"rollback-rev2";
    let (rev2_hash, rev2_entry) = integrated_entry(rev2_body);
    let (_, key) = serve_manifest(
        &server,
        "rollback",
        2,
        json!({}),
        json!({}),
        direct_entries(vec![(rev2_hash.clone(), rev2_entry)]),
    );

    let temp = TempRoot::new("rollback");
    let client = Client::open(Config {
        providers: vec![provider("rollback", vec![base.clone()], &key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: test_options(),
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 2);
    assert_eq!(client.local_revision(), 2);
    assert_eq!(client.provider_revision("rollback").unwrap(), 2);

    // The source going backwards is refused; the cached revision and files remain.
    let rev1_body = b"rollback-rev1";
    let (rev1_hash, rev1_entry) = integrated_entry(rev1_body);
    serve_manifest(
        &server,
        "rollback",
        1,
        json!({}),
        json!({}),
        direct_entries(vec![(rev1_hash.clone(), rev1_entry)]),
    );
    let error = client.refresh_manifest().unwrap_err();
    assert_eq!(error.code, ErrorCode::RevisionRollback, "{error:?}");
    assert!(
        error.message.contains("revision rollback refused"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("older than cached revision 2"),
        "{}",
        error.message
    );
    assert_eq!(client.local_revision(), 2);
    assert_eq!(client.provider_revision("rollback").unwrap(), 2);

    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: format!("sha256:{rev2_hash}"),
                target_path: Some("cached.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp.downloads().join("cached.bin")).unwrap(),
        rev2_body
    );
    assert!(client.list_torrents().is_ok());

    // Moving forward is accepted again.
    serve_manifest(&server, "rollback", 3, json!({}), json!({}), json!({}));
    assert_eq!(client.refresh_manifest().unwrap(), 3);
    assert_eq!(client.local_revision(), 3);
    drop(client);

    // Rollback is also enforced against the revision persisted in the cache
    // when a fresh client (restart) loads the cached manifest first.
    serve_manifest(&server, "rollback", 1, json!({}), json!({}), json!({}));
    let restarted = Client::open(Config {
        providers: vec![provider("rollback", vec![base.clone()], &key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: test_options(),
    })
    .unwrap();
    assert_eq!(restarted.local_revision(), 3);
    assert_eq!(restarted.provider_revision("rollback").unwrap(), 3);
    let error = restarted.refresh_manifest().unwrap_err();
    assert_eq!(error.code, ErrorCode::RevisionRollback, "{error:?}");
    assert_eq!(restarted.local_revision(), 3);
}

// ---------------------------------------------------------------------------
// 3. Short manifest TTL: cache hit, expiry, refresh, failure fallback
// ---------------------------------------------------------------------------

#[test]
fn short_manifest_ttl_expires_and_refreshes_cached_metadata() {
    let server = TestServer::start();
    let base = server.base();
    let one_body = b"ttl-one";
    let (one_hash, one_entry) = integrated_entry(one_body);
    let (_, key) = serve_manifest(
        &server,
        "ttl",
        1,
        json!({}),
        json!({}),
        direct_entries(vec![(one_hash, one_entry)]),
    );

    let temp = TempRoot::new("ttl");
    let mut options = test_options();
    options.manifest_ttl_seconds = 3;
    let client = Client::open(Config {
        providers: vec![provider("ttl", vec![base.clone()], &key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();

    assert_eq!(client.refresh_manifest().unwrap(), 1);
    assert_eq!(manifest_hits(&server, "ttl"), 1);

    // Inside the TTL list_torrents() serves the cached manifest offline.
    assert!(client.list_torrents().unwrap().is_empty());
    assert_eq!(manifest_hits(&server, "ttl"), 1);
    assert_eq!(client.local_revision(), 1);

    // Publish revision 2 and wait past the short TTL: list_torrents() notices
    // the stale cache and refreshes from the local source before answering.
    let two_body = b"ttl-two";
    let (two_hash, two_entry) = integrated_entry(two_body);
    serve_manifest(
        &server,
        "ttl",
        2,
        json!({}),
        json!({}),
        direct_entries(vec![(two_hash.clone(), two_entry)]),
    );
    thread::sleep(Duration::from_millis(3_200));
    assert!(client.list_torrents().unwrap().is_empty());
    assert_eq!(
        manifest_hits(&server, "ttl"),
        2,
        "stale cached manifest must be refreshed"
    );
    assert_eq!(client.local_revision(), 2);
    assert_eq!(client.provider_revision("ttl").unwrap(), 2);

    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: format!("sha256:{two_hash}"),
                target_path: Some("ttl2.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp.downloads().join("ttl2.bin")).unwrap(),
        two_body
    );

    // Refresh failures while stale are swallowed for a populated cache: the
    // cached manifest keeps serving downloads and the revision stays put.
    server.normal("/v012/ttl/latest.json", 500, b"broken".to_vec());
    server.normal("/v012/ttl/latest.json.2.minisig", 500, b"broken".to_vec());
    thread::sleep(Duration::from_millis(3_200));
    assert!(client.list_torrents().unwrap().is_empty());
    assert!(
        manifest_hits(&server, "ttl") > 2,
        "stale manifest was not probed again"
    );
    assert_eq!(client.local_revision(), 2);
    assert_eq!(client.provider_revision("ttl").unwrap(), 2);

    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: format!("sha256:{two_hash}"),
                target_path: Some("ttl-cached.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp.downloads().join("ttl-cached.bin")).unwrap(),
        two_body
    );
}

// ---------------------------------------------------------------------------
// 4. Explicit proxy and no_proxy exemption at the Client level
// ---------------------------------------------------------------------------

#[test]
fn explicit_proxy_carries_manifest_and_file_traffic_and_no_proxy_bypasses_it() {
    let origin = TestServer::start();
    let proxy = TestServer::start();
    let origin_base = origin.base();
    let proxy_base = proxy.base();

    let body = b"proxied-direct-file";
    let hash = sha256_hex(body);
    let file_url = format!("{origin_base}/files/proxied.bin");
    let nsfid = nsfid_from_url(&file_url).unwrap();
    let direct = direct_entries(vec![url_entry(&hash, body.len(), vec![file_url.clone()])]);
    let manifest = manifest_body("proxy", 1, raw_kv(&[(&nsfid, &hash)]), json!({}), direct);
    let (signature, key) = sign_manifest(&manifest, "proxy");
    let manifest_path = "/v012/proxy/latest.json";
    let sig_path = "/v012/proxy/latest.json.1.minisig";
    let file_path = "/files/proxied.bin";

    // The origin is alive with valid routes; only the proxy receives traffic
    // for the proxied client. HTTP forward proxies are addressed with the
    // absolute URI as the request target.
    origin.normal(manifest_path, 200, manifest.clone());
    origin.normal(sig_path, 200, signature.clone().into_bytes());
    origin.normal(file_path, 200, body.to_vec());
    let absolute = |path: &str| format!("{origin_base}{path}");
    proxy.normal(&absolute(manifest_path), 200, manifest.clone());
    proxy.normal(&absolute(sig_path), 200, signature.clone().into_bytes());
    proxy.normal(&absolute(file_path), 200, body.to_vec());

    let temp = TempRoot::new("proxy");
    let mut options = test_options();
    options.proxy = ProxyConfig {
        mode: ProxyMode::Explicit,
        url: Some(proxy_base.clone()),
        no_proxy: None,
    };
    let client = Client::open(Config {
        providers: vec![provider("proxy", vec![origin_base.clone()], &key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: file_url.clone(),
                target_path: Some("proxied.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp.downloads().join("proxied.bin")).unwrap(),
        body
    );

    let proxy_hits = proxy.hits();
    assert!(
        proxy_hits.contains(&absolute(manifest_path)),
        "manifest was not requested through the proxy: {proxy_hits:?}"
    );
    assert!(
        proxy_hits.contains(&absolute(sig_path)),
        "signature was not requested through the proxy: {proxy_hits:?}"
    );
    assert!(
        proxy_hits.contains(&absolute(file_path)),
        "file was not requested through the proxy: {proxy_hits:?}"
    );
    assert!(
        origin.hits().is_empty(),
        "origin was contacted directly despite the explicit proxy: {:?}",
        origin.hits()
    );

    // no_proxy exemption: same explicit proxy, but 127.0.0.1 is exempt, so the
    // client must talk to the origin directly and never touch the proxy.
    let proxy_hits_before = proxy.hits().len();
    let temp_bypass = TempRoot::new("no-proxy");
    let mut bypass_options = test_options();
    bypass_options.proxy = ProxyConfig {
        mode: ProxyMode::Explicit,
        url: Some(proxy_base.clone()),
        no_proxy: Some("127.0.0.1".to_string()),
    };
    let bypass = Client::open(Config {
        providers: vec![provider("proxy", vec![origin_base.clone()], &key)],
        cache_dir: temp_bypass.cache(),
        download_dir: temp_bypass.downloads(),
        options: bypass_options,
    })
    .unwrap();
    assert_eq!(bypass.refresh_manifest().unwrap(), 1);
    let outcome = bypass
        .download_files(
            &[FileRequest {
                nsfid_or_url: file_url.clone(),
                target_path: Some("bypassed.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp_bypass.downloads().join("bypassed.bin")).unwrap(),
        body
    );
    assert_eq!(
        proxy.hits().len(),
        proxy_hits_before,
        "no_proxy host must bypass the explicit proxy"
    );
    let origin_hits = origin.hits();
    assert!(
        origin_hits.contains(&manifest_path.to_string()),
        "origin did not serve the manifest after the no_proxy bypass: {origin_hits:?}"
    );
    assert!(
        origin_hits.contains(&file_path.to_string()),
        "origin did not serve the file after the no_proxy bypass: {origin_hits:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. Request timeout and low-speed / stalled source fallback
// ---------------------------------------------------------------------------

#[test]
fn request_timeout_and_low_speed_sources_fall_back_without_public_network() {
    // (a) Manifest fetch: the first provider URL hangs, the request timeout
    // expires and the second URL answers.
    let hung = TestServer::start();
    let healthy = TestServer::start();
    hung.route("/v012/timeoutns/latest.json", Route::Hung);
    let (_, key) = serve_manifest(&healthy, "timeoutns", 1, json!({}), json!({}), json!({}));
    let temp = TempRoot::new("timeout");
    let mut options = test_options();
    options.request_timeout_seconds = 1;
    options.connect_timeout_seconds = 2;
    let client = Client::open(Config {
        providers: vec![provider(
            "timeoutns",
            vec![hung.base(), healthy.base()],
            &key,
        )],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    let started = Instant::now();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(700),
        "the hung source was not actually waited for: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "request-timeout fallback took too long: {elapsed:?}"
    );
    assert_eq!(client.provider_revision("timeoutns").unwrap(), 1);

    // (b) Direct-file downloads: a source that trickles far below the
    // low-speed floor fails, and the next source in the list is used. A
    // 6 MiB payload is used so the 5 MiB small-body exemption does not apply.
    let big: Vec<u8> = (0..6 * 1024 * 1024)
        .map(|index| ((index * 31 + 7) % 251) as u8)
        .collect();
    let big_hash = sha256_hex(&big);
    // A different 6 MiB payload for the slow-only entry, so the two manifest
    // entries do not share a content hash.
    let slow_target = vec![0u8; big.len()];
    let slow_only_hash = sha256_hex(&slow_target);
    assert_ne!(slow_only_hash, big_hash);

    let slow = TestServer::start();
    let mirror = TestServer::start();
    let slow1_url = format!("{}/slow-a", slow.base());
    let slow2_url = format!("{}/slow-b", slow.base());
    let mirror_url = format!("{}/big.bin", mirror.base());
    slow.route(
        "/slow-a",
        Route::Trickle {
            total: big.len() as u64,
            delay_ms: 200,
        },
    );
    slow.route(
        "/slow-b",
        Route::Trickle {
            total: big.len() as u64,
            delay_ms: 200,
        },
    );
    mirror.normal("/big.bin", 200, big.clone());

    let slow1_nsfid = nsfid_from_url(&slow1_url).unwrap();
    let slow2_nsfid = nsfid_from_url(&slow2_url).unwrap();
    let raw = raw_kv(&[(&slow1_nsfid, &slow_only_hash), (&slow2_nsfid, &big_hash)]);
    let direct = direct_entries(vec![
        url_entry(&slow_only_hash, big.len(), vec![slow1_url.clone()]),
        url_entry(&big_hash, big.len(), vec![slow2_url.clone(), mirror_url]),
    ]);
    let (_, key2) = serve_manifest(&mirror, "lowspeed", 1, raw, json!({}), direct);

    let temp_slow = TempRoot::new("lowspeed");
    let mut slow_options = test_options();
    slow_options.request_timeout_seconds = 1;
    slow_options.connect_timeout_seconds = 2;
    // This test asserts single-item failures as top-level errors.
    slow_options.fail_fast = Some(true);
    let client_slow = Client::open(Config {
        providers: vec![provider("lowspeed", vec![mirror.base()], &key2)],
        cache_dir: temp_slow.cache(),
        download_dir: temp_slow.downloads(),
        options: slow_options,
    })
    .unwrap();
    assert_eq!(client_slow.refresh_manifest().unwrap(), 1);

    // Slow-only source: fails at the low-speed floor, no file is published.
    let started = Instant::now();
    let error = client_slow
        .download_files(
            &[FileRequest {
                nsfid_or_url: slow1_url.clone(),
                target_path: Some("slow-only.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error:?}");
    assert!(
        error.message.contains("below the low-speed floor"),
        "{}",
        error.message
    );
    assert!(
        elapsed >= Duration::from_millis(700),
        "low-speed floor fired before its window: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "slow-only source failure took too long: {elapsed:?}"
    );
    assert!(!temp_slow.downloads().join("slow-only.bin").exists());

    // Slow source followed by a healthy source: the stalled transfer times out
    // at the low-speed floor and the healthy mirror delivers the payload.
    let started = Instant::now();
    let outcome = client_slow
        .download_files(
            &[FileRequest {
                nsfid_or_url: slow2_url.clone(),
                target_path: Some("fallback.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    assert_eq!(
        std::fs::read(temp_slow.downloads().join("fallback.bin")).unwrap(),
        big
    );
    assert!(
        elapsed >= Duration::from_millis(700),
        "the slow source was skipped instead of stalling: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(12),
        "low-speed fallback took too long: {elapsed:?}"
    );

    // (c) Cooperative cancellation of a stuck source stays bounded and returns
    // the Cancelled code instead of waiting for the timeout.
    let hung_source = TestServer::start();
    hung_source.route("/stuck.bin", Route::Hung);
    let cancel = CancelHandle::new();
    let cancel_handle = cancel.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        cancel_handle.cancel();
    });
    let started = Instant::now();
    let error = client_slow
        .fetch_files(
            &[format!("{}/stuck.bin", hung_source.base())],
            None,
            Some(cancel),
        )
        .unwrap_err();
    let elapsed = started.elapsed();
    canceller.join().unwrap();
    // The URL is not in any manifest, so either it is rejected during
    // resolution or the request is cancelled while hanging; both must finish
    // well before the 1 s request timeout would let a full retry cycle run.
    assert!(
        matches!(
            error.code,
            ErrorCode::Cancelled | ErrorCode::NotFound | ErrorCode::NoUsableSource
        ),
        "unexpected cancellation result: {error:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "cancellation of a stuck source took too long: {elapsed:?}"
    );
}

// ---------------------------------------------------------------------------
// 6. Mixed batches, fail_fast=true/false and item index ordering
// ---------------------------------------------------------------------------

#[test]
fn mixed_batches_report_indexed_results_and_fail_fast_stops_early() {
    let server = TestServer::start();
    let base = server.base();
    let alpha = b"batch-alpha";
    let beta = b"batch-beta";
    let (alpha_hash, alpha_entry) = integrated_entry(alpha);
    let (beta_hash, beta_entry) = integrated_entry(beta);
    let dead_url = format!("http://127.0.0.1:{}/gone.bin", dead_port());
    let dead_nsfid = nsfid_from_url(&dead_url).unwrap();
    let dead_hash = sha256_hex(b"missing");
    let raw = raw_kv(&[(&dead_nsfid, &dead_hash)]);
    let direct = direct_entries(vec![
        (alpha_hash.clone(), alpha_entry),
        (beta_hash.clone(), beta_entry),
        url_entry(&dead_hash, 7, vec![dead_url.clone()]),
    ]);
    let (_, key) = serve_manifest(&server, "batchns", 1, raw, json!({}), direct);

    // fail_fast=false: every item is attempted and reported at its own index,
    // in request order, whether it succeeded or failed.
    let temp = TempRoot::new("failfast");
    let mut options = test_options();
    options.fail_fast = Some(false);
    let client = Client::open(Config {
        providers: vec![provider("batchns", vec![base.clone()], &key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let requests = vec![
        FileRequest {
            nsfid_or_url: format!("sha256:{alpha_hash}"),
            target_path: Some("alpha.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: "not a url".to_string(),
            target_path: Some("invalid.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: dead_url.clone(),
            target_path: Some("dead.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: format!("sha256:{beta_hash}"),
            target_path: Some("beta.bin".to_string()),
        },
    ];
    let frames: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    let outcome = client
        .download_files(
            &requests,
            Some(&mut move |progress| captured.lock().unwrap().push(progress)),
            None,
        )
        .unwrap();
    assert_eq!(outcome.results.len(), 4, "{outcome:?}");
    assert_eq!(outcome.ok_count(), 2);
    assert_eq!(outcome.failure_count(), 2);

    match &outcome.results[0] {
        BatchItem::File(file) => {
            assert_eq!(
                std::path::PathBuf::from(&file.local_path),
                temp.downloads().join("alpha.bin")
            );
            assert_eq!(std::fs::read(&file.local_path).unwrap(), alpha);
        }
        other => panic!("expected a file at index 0, got {other:?}"),
    }
    match &outcome.results[1] {
        BatchItem::Failure(failure) => {
            assert_eq!(failure.input, "not a url");
            assert_eq!(failure.code, ErrorCode::InvalidArgument.as_i32());
        }
        other => panic!("expected a failure at index 1, got {other:?}"),
    }
    match &outcome.results[2] {
        BatchItem::Failure(failure) => {
            assert_eq!(
                failure.code,
                ErrorCode::SourceUnreachable.as_i32(),
                "{failure:?}"
            );
        }
        other => panic!("expected a failure at index 2, got {other:?}"),
    }
    match &outcome.results[3] {
        BatchItem::File(file) => {
            assert_eq!(
                std::path::PathBuf::from(&file.local_path),
                temp.downloads().join("beta.bin")
            );
            assert_eq!(std::fs::read(&file.local_path).unwrap(), beta);
        }
        other => panic!("expected a file at index 3, got {other:?}"),
    }
    assert!(!temp.downloads().join("dead.bin").exists());
    assert!(!temp.downloads().join("invalid.bin").exists());

    let frames_guard = frames.lock().unwrap();
    let indices = file_frame_indices(&frames_guard);
    assert!(
        indices.contains(&1),
        "no per-item failure frame for the preparation failure: {indices:?}"
    );
    assert!(
        indices.contains(&2),
        "no per-item failure frame for the download failure: {indices:?}"
    );
    let terminal = frames_guard.last().expect("terminal batch frame");
    assert!(terminal.terminal, "{terminal:?}");
    assert_eq!(terminal.scope, ProgressScope::Batch);
    assert_eq!(terminal.files_total, 4);
    assert_eq!(terminal.files_done, 4);
    drop(frames_guard);

    // fail_fast=true: a preparation failure aborts before any file is fetched.
    let temp_ff = TempRoot::new("failfast-true");
    let mut options = test_options();
    options.fail_fast = Some(true);
    let client_ff = Client::open(Config {
        providers: vec![provider("batchns", vec![base.clone()], &key)],
        cache_dir: temp_ff.cache(),
        download_dir: temp_ff.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client_ff.refresh_manifest().unwrap(), 1);
    let requests = vec![
        FileRequest {
            nsfid_or_url: format!("sha256:{alpha_hash}"),
            target_path: Some("prep/alpha.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: "not a url".to_string(),
            target_path: Some("prep/invalid.bin".to_string()),
        },
    ];
    let error = client_ff.download_files(&requests, None, None).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
    assert!(!temp_ff.downloads().join("prep/alpha.bin").exists());
    assert!(!temp_ff.downloads().join("prep/invalid.bin").exists());

    // fail_fast=true: an execution failure aborts right after the failing
    // index, so later items are never downloaded.
    let requests = vec![
        FileRequest {
            nsfid_or_url: format!("sha256:{alpha_hash}"),
            target_path: Some("exec/alpha.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: dead_url.clone(),
            target_path: Some("exec/dead.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: format!("sha256:{beta_hash}"),
            target_path: Some("exec/beta.bin".to_string()),
        },
    ];
    let frames: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    let error = client_ff
        .download_files(
            &requests,
            Some(&mut move |progress| captured.lock().unwrap().push(progress)),
            None,
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error:?}");
    assert_eq!(
        std::fs::read(temp_ff.downloads().join("exec/alpha.bin")).unwrap(),
        alpha
    );
    assert!(!temp_ff.downloads().join("exec/dead.bin").exists());
    assert!(
        !temp_ff.downloads().join("exec/beta.bin").exists(),
        "item after the fail_fast failure was downloaded"
    );
    let frames_guard = frames.lock().unwrap();
    let indices = file_frame_indices(&frames_guard);
    assert!(
        indices.contains(&1),
        "failing item has no progress frame: {indices:?}"
    );
    assert!(
        !indices.contains(&2),
        "item after the failure was started: {indices:?}"
    );
    let terminal = frames_guard.last().expect("terminal batch frame");
    assert!(terminal.terminal, "{terminal:?}");
    assert_eq!(terminal.scope, ProgressScope::Batch);
}

// ---------------------------------------------------------------------------
// 7. max_parallel_torrents: real concurrent torrent cap
// ---------------------------------------------------------------------------

#[test]
fn max_parallel_torrents_caps_real_concurrent_torrents() {
    let server = TestServer::start();
    let base = server.base();
    let variant = variant_torrent();
    let parsed_variant = parse_torrent(&variant).expect("variant torrent parses");
    let variant_hash = parsed_variant.torrenthash.clone();
    assert_ne!(variant_hash, TORRENT_HASH);
    assert_eq!(parsed_variant.name, "nodestone-seed-fixture");
    assert!(parsed_variant.files.iter().any(|file| file
        .nsfids
        .contains(&nsfid_from_url(BETA_VARIANT_URL).unwrap())));
    assert!(!parsed_variant
        .files
        .iter()
        .any(|file| file.nsfids.contains(&nsfid_from_url(BETA_URL).unwrap())));
    assert_eq!(
        parse_torrent(TORRENT)
            .unwrap()
            .torrenthash
            .to_ascii_lowercase(),
        TORRENT_HASH
    );
    server.normal("/fixtures/a.torrent", 200, TORRENT.to_vec());
    server.normal("/fixtures/b.torrent", 200, variant.clone());
    let (_, key) = serve_manifest(&server, "parns", 1, json!({}), json!({}), json!({}));

    // max_parallel_torrents=1: the two torrent items are scheduled as separate
    // single-torrent chunks, one after the other. The healthy second item only
    // runs after the stalled first torrent has burned its whole stall window,
    // so it completes shortly before the batch fails.
    let (result, frames, temp, elapsed) =
        run_parallel_case(&server, &base, &key, &variant_hash, 1, "parallel1");
    let error = result.expect_err("the stalled torrent must fail the fail_fast batch");
    assert_eq!(error.code, ErrorCode::DownloadFailed, "{error:?}");
    assert!(error.message.contains("no progress"), "{}", error.message);
    assert!(
        elapsed >= Duration::from_millis(3_000),
        "stall detection fired far too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "stalled torrent failure took too long: {elapsed:?}"
    );
    let indices = frame_indices(&frames);
    assert!(
        indices.contains(&1),
        "the sequential second item never ran: {indices:?}"
    );
    let healthy_at = first_frame_at(&frames, 1).expect("second item has a progress frame");
    assert!(
        healthy_at >= Duration::from_millis(3_000),
        "with max_parallel_torrents=1 the second torrent reported at {healthy_at:?}, before the stalled first torrent could finish its stall window"
    );
    assert!(
        elapsed.saturating_sub(healthy_at) < Duration::from_millis(1_500),
        "second torrent did not start only after the stalled one: healthy at {healthy_at:?}, batch finished at {elapsed:?}"
    );
    assert!(!temp.downloads().join("stalled").join("alpha.txt").exists());
    assert_eq!(
        std::fs::read(temp.downloads().join("healthy").join("beta.txt")).unwrap(),
        BETA_BODY
    );
    drop(temp);

    // max_parallel_torrents=2: both torrents are added to one group and run
    // concurrently, so the healthy second item finishes and reports its own
    // item index while the first one is still stalling.
    let (result, frames, temp, elapsed) =
        run_parallel_case(&server, &base, &key, &variant_hash, 2, "parallel2");
    let error = result.expect_err("the stalled torrent still fails the fail_fast batch");
    assert_eq!(error.code, ErrorCode::DownloadFailed, "{error:?}");
    assert!(error.message.contains("no progress"), "{}", error.message);
    assert!(
        elapsed >= Duration::from_millis(1_500),
        "stall detection fired far too early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(20),
        "stalled torrent failure took too long: {elapsed:?}"
    );
    let indices = frame_indices(&frames);
    assert!(
        indices.contains(&1),
        "second torrent never ran in parallel: {indices:?}"
    );
    let healthy_at = first_frame_at(&frames, 1).expect("second item has a progress frame");
    assert!(
        healthy_at < Duration::from_millis(2_000),
        "with max_parallel_torrents=2 the healthy torrent should finish while the other stalls; it reported at {healthy_at:?}"
    );
    assert!(
        elapsed.saturating_sub(healthy_at) >= Duration::from_millis(1_500),
        "healthy torrent did not run concurrently with the stalled one: healthy at {healthy_at:?}, batch finished at {elapsed:?}"
    );
    assert_eq!(
        std::fs::read(temp.downloads().join("healthy").join("beta.txt")).unwrap(),
        BETA_BODY
    );
}

fn run_parallel_case(
    _server: &TestServer,
    base: &str,
    key: &str,
    variant_hash: &str,
    max_parallel: i32,
    label: &str,
) -> (
    nodestone_core::Result<nodestone_core::BatchOutcome>,
    Vec<(Progress, Duration)>,
    TempRoot,
    Duration,
) {
    let temp = TempRoot::new(label);
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let beta_nsfid = nsfid_from_url(BETA_VARIANT_URL).unwrap();
    let hash_a = TORRENT_HASH.to_string();
    let raw = raw_kv(&[(&alpha_nsfid, &hash_a), (&beta_nsfid, variant_hash)]);
    let torrents = direct_entries(vec![
        (
            TORRENT_HASH.to_string(),
            json!({ "delivery": { "url": [format!("{base}/fixtures/a.torrent")] } }),
        ),
        (
            variant_hash.to_string(),
            json!({ "delivery": { "url": [format!("{base}/fixtures/b.torrent")] } }),
        ),
    ]);
    serve_manifest(_server, "parns", 1, raw, torrents, json!({}));

    let mut options = test_options();
    options.fail_fast = Some(true);
    options.stall_timeout_seconds = 2;
    options.max_parallel_torrents = max_parallel;
    options.session_state_path = Some(temp.path().join("state"));
    let client = Client::open(Config {
        providers: vec![provider("parns", vec![base.to_string()], key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    client.get_torrent(TORRENT_HASH).unwrap();
    client.get_torrent(variant_hash).unwrap();

    // The second torrent's single selected file is already present and
    // correct, so a forced recheck finishes it without any peers.
    let healthy = temp.downloads().join("healthy").join("beta.txt");
    std::fs::create_dir_all(healthy.parent().unwrap()).unwrap();
    std::fs::write(&healthy, BETA_BODY).unwrap();

    let requests = vec![
        FileRequest {
            nsfid_or_url: ALPHA_URL.to_string(),
            target_path: Some("stalled/alpha.txt".to_string()),
        },
        FileRequest {
            nsfid_or_url: BETA_VARIANT_URL.to_string(),
            target_path: Some("healthy/beta.txt".to_string()),
        },
    ];
    let frames: Arc<Mutex<Vec<(Progress, Duration)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    let started = Instant::now();
    let result = client.download_files(
        &requests,
        Some(&mut move |progress| captured.lock().unwrap().push((progress, started.elapsed()))),
        None,
    );
    let elapsed = started.elapsed();
    let frames = std::mem::take(&mut *frames.lock().unwrap());
    (result, frames, temp, elapsed)
}

fn frame_indices(frames: &[(Progress, Duration)]) -> Vec<usize> {
    frames
        .iter()
        .filter(|(frame, _)| frame.scope == ProgressScope::File && !frame.terminal)
        .filter_map(|(frame, _)| frame.item_index)
        .collect()
}

fn first_frame_at(frames: &[(Progress, Duration)], index: usize) -> Option<Duration> {
    frames
        .iter()
        .find(|(frame, _)| {
            frame.scope == ProgressScope::File && !frame.terminal && frame.item_index == Some(index)
        })
        .map(|(_, at)| *at)
}

// ---------------------------------------------------------------------------
// 8. Metered network admission policy and upload budget
// ---------------------------------------------------------------------------

#[test]
fn metered_network_admission_policy_gates_seeding_and_reports_upload_budget() {
    let temp = TempRoot::new("metered");
    let torrent_path = temp.path().join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();
    let content = temp.path().join("seed-content");
    std::fs::create_dir_all(content.join("libraries.minecraft.net/fixture")).unwrap();
    std::fs::create_dir_all(content.join("piston-meta.mojang.com/fixture")).unwrap();
    std::fs::write(
        content.join("libraries.minecraft.net/fixture/alpha.txt"),
        ALPHA_BODY,
    )
    .unwrap();
    std::fs::write(
        content.join("piston-meta.mojang.com/fixture/beta.txt"),
        BETA_BODY,
    )
    .unwrap();

    let probe_cost = Arc::new(Mutex::new(NetworkCost::Metered));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_cost_for_closure = Arc::clone(&probe_cost);
    let probe_calls_for_closure = Arc::clone(&probe_calls);

    let mut options = test_options();
    options.session_state_path = Some(temp.path().join("state"));
    let client = Client::open(Config {
        providers: vec![provider(
            "fixture",
            vec!["http://127.0.0.1:1/manifest.json".to_string()],
            "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk",
        )],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();

    // The public probe seam is consulted lazily and at most once per interval.
    let probe: Arc<dyn Fn() -> nodestone_core::Result<NetworkCost> + Send + Sync> =
        Arc::new(move || {
            probe_calls_for_closure.fetch_add(1, Ordering::SeqCst);
            Ok(*probe_cost_for_closure.lock().unwrap())
        });
    client.set_network_cost_probe(Some(probe));
    // Reading the cost is a pure read: it never probes the platform.
    assert_eq!(client.network_cost(), NetworkCost::Unknown);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
    assert_eq!(client.refresh_network_cost(), NetworkCost::Metered);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(client.network_cost(), NetworkCost::Metered);
    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        1,
        "network cost was probed again inside the 30 s interval"
    );

    // Metered network with the default policy (seed_on_metered = false)
    // refuses to start seeding.
    assert!(!client.upload_policy().seed_on_metered);
    let error = client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(content.to_str().unwrap()),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::UploadDisabled, "{error:?}");
    assert!(error.message.contains("metered"), "{}", error.message);
    assert!(client.seed_status().unwrap().is_empty());

    // Allowing seeding on metered networks admits the seed; completed content
    // with no peers settles in Finished rather than Stalled.
    let mut policy = client.upload_policy();
    policy.seed_on_metered = true;
    client.set_upload_policy(policy).unwrap();
    let hash = client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(content.to_str().unwrap()),
        )
        .unwrap();
    assert_eq!(hash, TORRENT_HASH);
    let started = Instant::now();
    let status = client.service_seed_for(&hash, 5_000, None, None).unwrap();
    assert_eq!(status.state, SeedState::Finished, "{status:?}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "finished seed did not settle promptly"
    );
    client.stop_seed(&hash).unwrap();

    // A declared cost overrides the probe: Unmetered is used without probing.
    client.set_network_cost(NetworkCost::Unmetered).unwrap();
    assert_eq!(client.network_cost(), NetworkCost::Unmetered);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

    // Back to Unknown: the declaration is cleared, and the policy re-evaluation
    // re-arms the platform probe (the injected probe reports Unmetered now).
    // The next explicit refresh probes and caches the result; reading the cost
    // afterwards does not probe again.
    *probe_cost.lock().unwrap() = NetworkCost::Unmetered;
    client.set_network_cost(NetworkCost::Unknown).unwrap();
    assert_eq!(client.network_cost(), NetworkCost::Unknown);
    assert_eq!(client.refresh_network_cost(), NetworkCost::Unmetered);
    assert_eq!(client.network_cost(), NetworkCost::Unmetered);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);

    // Upload limits: unlimited by default, negative values rejected.
    assert!(client.upload_limits().unwrap().is_unlimited());
    assert_eq!(client.uploaded_today(), 0);
    assert_eq!(client.remaining_daily_upload(), -1);
    client
        .set_upload_limits(UploadLimits {
            rate_limit: 64 * 1024,
            daily_limit: 1024,
        })
        .unwrap();
    assert_eq!(
        client.upload_limits().unwrap(),
        UploadLimits {
            rate_limit: 64 * 1024,
            daily_limit: 1024
        }
    );
    assert_eq!(client.remaining_daily_upload(), 1024);
    let error = client
        .set_upload_limits(UploadLimits {
            rate_limit: -1,
            daily_limit: 0,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{error:?}");
    assert_eq!(
        client.upload_limits().unwrap(),
        UploadLimits {
            rate_limit: 64 * 1024,
            daily_limit: 1024
        }
    );
}

#[test]
fn daily_upload_quota_is_bucketed_by_utc_day_and_saturates_at_zero() {
    let temp = TempRoot::new("quota");
    let client = Client::open(Config {
        providers: vec![provider(
            "fixture",
            vec!["http://127.0.0.1:1/manifest.json".to_string()],
            "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk",
        )],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: test_options(),
    })
    .unwrap();

    let limit = 100i64;
    client
        .set_upload_limits(UploadLimits {
            rate_limit: 256 * 1024,
            daily_limit: limit,
        })
        .unwrap();
    assert_eq!(client.uploaded_today(), 0);
    assert_eq!(client.remaining_daily_upload(), limit);

    let today = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400) as i64;
    let yesterday = today - 1;
    let tomorrow = today + 1;

    // Yesterday's uploads never count against today's quota.
    {
        let store = Store::open(temp.cache().join(".nodestone")).unwrap();
        store.add_uploaded_bytes(yesterday, 10_000).unwrap();
    }
    assert_eq!(client.uploaded_today(), 0);
    assert_eq!(client.remaining_daily_upload(), limit);

    // The quota is a boundary: under it the remainder shrinks, at it the
    // remainder is zero, and above it the remainder saturates at zero.
    {
        let store = Store::open(temp.cache().join(".nodestone")).unwrap();
        store.add_uploaded_bytes(today, 60).unwrap();
    }
    assert_eq!(client.uploaded_today(), 60);
    assert_eq!(client.remaining_daily_upload(), 40);
    {
        let store = Store::open(temp.cache().join(".nodestone")).unwrap();
        store.add_uploaded_bytes(today, 40).unwrap();
    }
    assert_eq!(client.uploaded_today(), limit);
    assert_eq!(client.remaining_daily_upload(), 0);
    {
        let store = Store::open(temp.cache().join(".nodestone")).unwrap();
        store.add_uploaded_bytes(today, 25).unwrap();
    }
    assert_eq!(client.uploaded_today(), limit + 25);
    assert_eq!(client.remaining_daily_upload(), 0);

    // The next UTC day starts from its own empty bucket; the client cannot
    // inject a clock, so the rollover boundary itself is verified at the
    // persisted day-bucket level (Store::uploaded_bytes/add_uploaded_bytes),
    // which is exactly what Client::uploaded_today()/service_upload_budget()
    // use via utc_day_now().
    {
        let store = Store::open(temp.cache().join(".nodestone")).unwrap();
        assert_eq!(store.uploaded_bytes(today).unwrap(), limit + 25);
        assert_eq!(store.uploaded_bytes(yesterday).unwrap(), 10_000);
        assert_eq!(store.uploaded_bytes(tomorrow).unwrap(), 0);
        store.add_uploaded_bytes(tomorrow, 7).unwrap();
        assert_eq!(store.uploaded_bytes(tomorrow).unwrap(), 7);
        assert_eq!(store.uploaded_bytes(today).unwrap(), limit + 25);
    }

    // Unlimited quota (daily_limit <= 0) keeps reporting -1 regardless.
    client
        .set_upload_limits(UploadLimits {
            rate_limit: 0,
            daily_limit: 0,
        })
        .unwrap();
    assert_eq!(client.remaining_daily_upload(), -1);
}
