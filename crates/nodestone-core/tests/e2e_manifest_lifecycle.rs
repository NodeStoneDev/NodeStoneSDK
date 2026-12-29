//! Manifest lifecycle, resolution and protocol diagnostics tests.
//!
//! Migrated from the 0.4 end-to-end scenarios that cover:
//! - rejecting a manifest tampered with after signing;
//! - rejecting a valid signature whose trusted comment names another namespace;
//! - resolving URLs to local paths without downloading the payload;
//! - reporting unknown URLs with the protocol diagnostics (single and batch).
//!
//! Every test is offline: a loopback HTTP server and local temporary
//! directories only.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use blake2::digest::Digest as BlakeDigest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::Sha256;

use nodestone_core::config::{Config, Options, Provider, ProxyConfig, ProxyMode};
use nodestone_core::error::ErrorCode;
use nodestone_core::protocol::manifest::{
    unverified_revision, Delivery, DeliveryKind, Manifest, TorrentEntry,
};
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::store::{DirectFileState, Store};
use nodestone_core::types::{BatchItem, FileRequest};
use nodestone_core::util::base64_encode;
use nodestone_core::Client;

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const ALPHA_URL: &str = "http://libraries.minecraft.net/fixture/alpha.txt";
const BETA_URL: &str = "http://piston-meta.mojang.com/fixture/beta.txt";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let root = base.join(format!(
            "nodestone-manifest-{name}-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        TempRoot(root)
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
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct Route {
    status: u16,
    body: Vec<u8>,
}

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    sequences: Arc<Mutex<HashMap<String, Vec<Route>>>>,
    delays: Arc<Mutex<HashMap<String, Duration>>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::new(Mutex::new(HashMap::new()));
        let sequences: Arc<Mutex<HashMap<String, Vec<Route>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let delays: Arc<Mutex<HashMap<String, Duration>>> = Arc::new(Mutex::new(HashMap::new()));
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_sequences = Arc::clone(&sequences);
        let server_delays = Arc::clone(&delays);
        let server_requests = Arc::clone(&requests);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let routes = Arc::clone(&server_routes);
                let sequences = Arc::clone(&server_sequences);
                let delays = Arc::clone(&server_delays);
                let requests = Arc::clone(&server_requests);
                thread::spawn(move || {
                    handle_connection(stream, routes, sequences, delays, requests)
                });
            }
        });
        TestServer {
            addr,
            routes,
            sequences,
            delays,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn route(&self, path: &str, status: u16, body: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), Route { status, body });
    }

    fn sequence(&self, path: &str, responses: Vec<(u16, Vec<u8>)>) {
        let routes = responses
            .into_iter()
            .map(|(status, body)| Route { status, body })
            .collect();
        self.sequences
            .lock()
            .unwrap()
            .insert(path.to_string(), routes);
    }

    fn delay(&self, path: &str, delay: Duration) {
        self.delays.lock().unwrap().insert(path.to_string(), delay);
    }

    fn recorded_paths(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    sequences: Arc<Mutex<HashMap<String, Vec<Route>>>>,
    delays: Arc<Mutex<HashMap<String, Duration>>>,
    requests: Arc<Mutex<Vec<String>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = [0u8; 4096];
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
    let text = String::from_utf8_lossy(&request).into_owned();
    let first = text.lines().next().unwrap_or_default();
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    requests.lock().unwrap().push(path.clone());
    let delay = delays.lock().unwrap().get(&path).copied();
    if let Some(delay) = delay {
        thread::sleep(delay);
    }
    let sequenced = {
        let mut sequences = sequences.lock().unwrap();
        sequences.get_mut(&path).map(|responses| {
            if responses.len() > 1 {
                responses.remove(0)
            } else {
                responses.first().cloned().unwrap_or(Route {
                    status: 404,
                    body: Vec::new(),
                })
            }
        })
    };
    let route = sequenced
        .or_else(|| routes.lock().unwrap().get(&path).cloned())
        .unwrap_or(Route {
            status: 404,
            body: b"not found".to_vec(),
        });
    let reason = match route.status {
        200 => "OK",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
        route.status,
        route.body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&route.body);
    let _ = stream.flush();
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

fn install_signed_manifest(server: &TestServer, path: &str, body: &[u8], signature: &str) {
    let revision = unverified_revision(std::str::from_utf8(body).unwrap()).unwrap();
    server.route(path, 200, body.to_vec());
    server.route(
        &format!("{path}.{revision}.minisig"),
        200,
        signature.as_bytes().to_vec(),
    );
}

fn test_options() -> Options {
    Options {
        enable_dht: Some(false),
        enable_lsd: Some(false),
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            ..ProxyConfig::default()
        },
        ..Options::default()
    }
}

fn provider(base: &str, namespace: &str, public_key: String) -> Provider {
    Provider {
        namespace: namespace.to_string(),
        urls: vec![base.to_string()],
        keys: vec![public_key],
        allow_legacy_signatures: false,
    }
}

fn open_client(temp: &TempRoot, namespace: &str, base: &str, key: String) -> Client {
    Client::open(Config {
        providers: vec![provider(base, namespace, key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: test_options(),
    })
    .expect("client opens with a local provider")
}

fn install_torrent_manifest(server: &TestServer, namespace: &str) -> String {
    let base = server.base();
    let torrent_url = format!("{base}/fixtures/seeding-fixture.torrent");
    server.route("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let beta_nsfid = nsfid_from_url(BETA_URL).unwrap();
    let raw = json!({
        alpha_nsfid: TORRENT_HASH,
        beta_nsfid: TORRENT_HASH,
    });
    let torrents = json!({
        TORRENT_HASH: { "delivery": { "url": [torrent_url] } }
    });
    let body = manifest_body(namespace, 1, raw, torrents, json!({}));
    let (signature, public_key) = sign_manifest(&body, namespace);
    let path = format!("/v012/{namespace}/latest.json");
    install_signed_manifest(server, &path, &body, &signature);
    public_key
}

#[test]
fn rejects_a_manifest_tampered_after_signing() {
    let server = TestServer::start();
    let namespace = "tampered";
    let base = server.base();
    let direct_url = format!("{base}/files/world.bin");
    let payload = b"world payload\n".to_vec();
    let hash = sha256_hex(&payload);
    let nsfid = nsfid_from_url(&direct_url).unwrap();
    let body = manifest_body(
        namespace,
        1,
        json!({ nsfid: hash }),
        json!({}),
        json!({
            hash: {
                "size": payload.len(),
                "delivery": { "url": [direct_url] }
            }
        }),
    );
    let (signature, public_key) = sign_manifest(&body, namespace);

    // Rewrite the manifest after it was signed. A client that checked the
    // signature over the wrong bytes, or not at all, would accept this.
    let original = String::from_utf8(body.clone()).unwrap();
    let tampered = original.replace("nodestone-test", "attacker-test!");
    assert_ne!(tampered, original);
    let path = format!("/v012/{namespace}/latest.json");
    install_signed_manifest(&server, &path, tampered.as_bytes(), &signature);

    let temp = TempRoot::new("tampered");
    let client = open_client(&temp, namespace, &base, public_key);

    let error = client
        .refresh_manifest()
        .expect_err("a manifest modified after signing must be rejected");
    assert_eq!(error.code, ErrorCode::SignatureFailure, "{error}");
    assert!(
        error.message.to_ascii_lowercase().contains("signature"),
        "the failure must explain the signature problem: {}",
        error.message
    );
    assert_eq!(
        client.local_revision(),
        -1,
        "a rejected manifest must not advance the local revision"
    );

    // Restoring the original body under the same signature lets the next
    // explicit refresh succeed, proving the rejection left no cached state.
    install_signed_manifest(&server, &path, &body, &signature);
    assert_eq!(client.refresh_manifest().expect("restored manifest"), 1);
    assert_eq!(client.local_revision(), 1);
    assert!(
        !server
            .recorded_paths()
            .iter()
            .any(|path| path == "/files/world.bin"),
        "refreshing a manifest must not fetch the file payload: {:?}",
        server.recorded_paths()
    );
}

#[test]
fn rejects_a_signature_over_another_namespace() {
    let server = TestServer::start();
    let namespace = "minecraft";
    let base = server.base();
    let body = manifest_body(namespace, 1, json!({}), json!({}), json!({}));
    // A perfectly valid signature over the manifest body, but the trusted
    // comment names a different namespace, so it must not be usable here.
    let (signature, public_key) = sign_manifest(&body, "someoneelse");
    let path = format!("/v012/{namespace}/latest.json");
    install_signed_manifest(&server, &path, &body, &signature);

    let temp = TempRoot::new("namespace");
    let client = open_client(&temp, namespace, &base, public_key);
    let error = client
        .refresh_manifest()
        .expect_err("a signature for another namespace must be rejected");
    assert_eq!(error.code, ErrorCode::ManifestRejected, "{error}");
    assert!(
        error.message.contains("namespace"),
        "the failure must name the namespace problem: {}",
        error.message
    );
    assert_eq!(
        client.local_revision(),
        -1,
        "a foreign-namespace manifest must not advance the local revision"
    );
}

#[test]
fn resolves_urls_to_local_paths_without_downloading() {
    let server = TestServer::start();
    let namespace = "resolve";
    let base = server.base();
    let public_key = install_torrent_manifest(&server, namespace);
    let temp = TempRoot::new("resolve");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().expect("manifest refresh"), 1);

    // get_file is the cheap query a launcher makes to decide whether a file is
    // already present: it returns the final path without creating anything.
    let alpha_path = client.get_file(ALPHA_URL).expect("resolve alpha URL");
    assert_eq!(
        PathBuf::from(&alpha_path),
        temp.downloads()
            .join("libraries.minecraft.net")
            .join("fixture")
            .join("alpha.txt"),
        "the fixture torrent lays alpha out under its origin host"
    );
    let beta_path = client.get_file(BETA_URL).expect("resolve beta URL");
    assert_eq!(
        PathBuf::from(&beta_path),
        temp.downloads()
            .join("piston-meta.mojang.com")
            .join("fixture")
            .join("beta.txt")
    );
    assert!(
        !Path::new(&alpha_path).exists(),
        "get_file must not create the payload file"
    );
    assert!(
        !Path::new(&alpha_path).parent().unwrap().exists(),
        "get_file must not create the payload's parent directories"
    );

    let batch = client
        .get_files(&[ALPHA_URL.to_string(), BETA_URL.to_string()])
        .expect("resolve both URLs");
    assert_eq!(batch.failure_count(), 0, "{:?}", batch.results);
    assert_eq!(batch.ok_count(), 2, "{:?}", batch.results);
    assert!(batch.is_total_success());
    let mut resolved: Vec<_> = batch
        .files()
        .map(|file| (file.nsfid.clone(), PathBuf::from(&file.local_path)))
        .collect();
    resolved.sort();
    let mut expected = vec![
        (
            nsfid_from_url(ALPHA_URL).unwrap(),
            temp.downloads()
                .join("libraries.minecraft.net")
                .join("fixture")
                .join("alpha.txt"),
        ),
        (
            nsfid_from_url(BETA_URL).unwrap(),
            temp.downloads()
                .join("piston-meta.mojang.com")
                .join("fixture")
                .join("beta.txt"),
        ),
    ];
    expected.sort();
    assert_eq!(resolved, expected);
    for file in batch.files() {
        assert_eq!(file.torrenthash.as_deref(), Some(TORRENT_HASH));
    }
    assert!(
        !temp.downloads().join("libraries.minecraft.net").exists(),
        "resolving paths must not download payload files"
    );
    assert!(
        !server
            .recorded_paths()
            .iter()
            .any(|path| path == "/fixture/alpha.txt" || path == "/fixture/beta.txt"),
        "no payload route should be requested: {:?}",
        server.recorded_paths()
    );
}

#[test]
fn reports_not_found_with_the_protocol_diagnostics() {
    let server = TestServer::start();
    let namespace = "not-found";
    let base = server.base();
    let public_key = install_torrent_manifest(&server, namespace);
    let temp = TempRoot::new("not-found");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().expect("manifest refresh"), 1);

    let unknown = "https://libraries.minecraft.net/com/mojang/absent/9.9/absent-9.9.jar";
    let error = client
        .get_file(unknown)
        .expect_err("a URL the manifest does not describe must not resolve");
    assert_eq!(error.code, ErrorCode::NotFound, "{error}");
    assert_eq!(
        error.nsfid.as_deref(),
        Some(nsfid_from_url(unknown).unwrap().as_str()),
        "the error must identify the requested NSFID: {error}"
    );
    assert_eq!(
        error.orig_url.as_deref(),
        Some(unknown),
        "0.4 parity: a URL lookup failure must carry orig_url for diagnostics: {error}"
    );
    assert_eq!(
        client.local_revision(),
        1,
        "the local revision stays intact after a miss"
    );
    assert!(
        !Path::new(&temp.downloads().join("com")).exists(),
        "a failed lookup must not create any download directory"
    );
}

#[test]
fn reports_an_unresolvable_url_as_a_batch_failure() {
    let server = TestServer::start();
    let namespace = "batch-failure";
    let base = server.base();
    let public_key = install_torrent_manifest(&server, namespace);
    let temp = TempRoot::new("batch-failure");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().expect("manifest refresh"), 1);

    let unknown = "https://resources.download.minecraft.net/00/0000000000000000";
    let batch = client
        .get_files(&[ALPHA_URL.to_string(), unknown.to_string()])
        .expect("a batch with one miss still returns per-item results");
    assert_eq!(batch.results.len(), 2, "{:?}", batch.results);
    assert_eq!(batch.ok_count(), 1);
    assert_eq!(batch.failure_count(), 1);
    assert!(!batch.is_total_success());

    match &batch.results[0] {
        BatchItem::File(file) => {
            assert_eq!(file.nsfid, nsfid_from_url(ALPHA_URL).unwrap());
            assert_eq!(
                PathBuf::from(&file.local_path),
                temp.downloads()
                    .join("libraries.minecraft.net")
                    .join("fixture")
                    .join("alpha.txt")
            );
            assert_eq!(file.torrenthash.as_deref(), Some(TORRENT_HASH));
        }
        other => panic!("expected the valid URL to resolve, got {other:?}"),
    }
    match &batch.results[1] {
        BatchItem::Failure(failure) => {
            assert_eq!(failure.input, unknown);
            assert_eq!(
                failure.nsfid_or_url,
                nsfid_from_url(unknown).unwrap(),
                "the failure must be keyed by the requested NSFID"
            );
            assert_eq!(failure.code, ErrorCode::NotFound as i32, "{failure:?}");
            assert_eq!(failure.code_name, "NotFound");
            assert!(!failure.message.is_empty());
        }
        other => panic!("expected the unknown URL to fail, got {other:?}"),
    }
    assert!(
        !temp.downloads().join("libraries.minecraft.net").exists(),
        "get_files resolves paths without fetching payloads"
    );
}

fn seed_unexpanded_torrent(temp: &TempRoot, namespace: &str, base: &str) {
    let mut manifest = Manifest {
        revision: 1,
        namespace_id: namespace.to_string(),
        source_url: format!("{base}/v012/{namespace}/latest.json"),
        ..Manifest::default()
    };
    manifest.torrents.insert(
        TORRENT_HASH.to_string(),
        TorrentEntry {
            torrenthash: TORRENT_HASH.to_string(),
            delivery: Delivery {
                kind: DeliveryKind::Url,
                integrated_type: "torrent".to_string(),
                payload: Vec::new(),
                urls: vec![format!("{base}/fixtures/seeding-fixture.torrent")],
                magnet: String::new(),
            },
        },
    );
    let store = Store::open(temp.cache().join(".nodestone")).unwrap();
    store.apply_manifest(&manifest).unwrap();
    fs::write(store.torrent_path(TORRENT_HASH), TORRENT).unwrap();
    assert_eq!(
        store.unexpanded_torrents().unwrap(),
        vec![TORRENT_HASH.to_string()],
        "the cache must look like a run interrupted before expansion"
    );
}

fn generated_public_key(namespace: &str) -> String {
    let body = manifest_body(namespace, 1, json!({}), json!({}), json!({}));
    sign_manifest(&body, namespace).1
}

#[test]
fn recovers_an_unexpanded_torrent_for_get_file_without_fetching_the_manifest() {
    let server = TestServer::start();
    let namespace = "unexpanded-single";
    let base = server.base();
    let public_key = generated_public_key(namespace);
    let temp = TempRoot::new("unexpanded-single");
    seed_unexpanded_torrent(&temp, namespace, &base);
    let client = open_client(&temp, namespace, &base, public_key);

    let path = client
        .get_file(ALPHA_URL)
        .expect("the cached torrent is expanded before resolving the URL");
    assert_eq!(
        PathBuf::from(path),
        temp.downloads()
            .join("libraries.minecraft.net")
            .join("fixture")
            .join("alpha.txt")
    );
    assert!(
        server.recorded_paths().is_empty(),
        "recovery from the cached torrent must not fetch the manifest: {:?}",
        server.recorded_paths()
    );
    let store = Store::open(temp.cache().join(".nodestone")).unwrap();
    assert!(
        store.unexpanded_torrents().unwrap().is_empty(),
        "expansion marks the torrent expanded"
    );
}

#[test]
fn recovers_unexpanded_torrents_before_a_batch_freshness_decision() {
    let server = TestServer::start();
    let namespace = "unexpanded-batch";
    let base = server.base();
    let torrents = json!({
        TORRENT_HASH: { "delivery": { "url": [format!("{base}/fixtures/seeding-fixture.torrent")] } }
    });
    let body = manifest_body(namespace, 1, json!({}), torrents, json!({}));
    let (signature, public_key) = sign_manifest(&body, namespace);
    let manifest_path = format!("/v012/{namespace}/latest.json");
    install_signed_manifest(&server, &manifest_path, &body, &signature);
    let temp = TempRoot::new("unexpanded-batch");
    seed_unexpanded_torrent(&temp, namespace, &base);
    let client = open_client(&temp, namespace, &base, public_key);

    let batch = client
        .get_files(&[ALPHA_URL.to_string(), BETA_URL.to_string()])
        .expect("the batch resolves entries from the recovered torrent");
    assert_eq!(batch.failure_count(), 0, "{:?}", batch.results);
    assert_eq!(batch.ok_count(), 2, "{:?}", batch.results);
    let recorded = server.recorded_paths();
    assert!(
        recorded.iter().any(|path| path == &manifest_path),
        "the batch still makes its one manifest freshness decision: {recorded:?}"
    );
    assert!(
        recorded.iter().all(|path| {
            !path.ends_with("/fixtures/seeding-fixture.torrent")
                && !path.ends_with("/alpha.txt")
                && !path.ends_with("/beta.txt")
        }),
        "the expanded rows and torrent bytes come from the cache: {recorded:?}"
    );
}

#[test]
fn refreshing_a_manifest_sweeps_dropped_state_and_keeps_published_direct_files() {
    let server = TestServer::start();
    let namespace = "manifest-sweep";
    let base = server.base();
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let beta_nsfid = nsfid_from_url(BETA_URL).unwrap();
    let keep_hash = sha256_hex(b"kept payload");
    let drop_hash = sha256_hex(b"dropped payload");
    let old_torrent = "ab".repeat(32);
    let torrent_url = format!("{base}/fixtures/seeding-fixture.torrent");
    let manifest_path = format!("/v012/{namespace}/latest.json");

    let torrents1 = json!({
        TORRENT_HASH: { "delivery": { "url": [torrent_url] } },
        old_torrent.clone(): {
            "delivery": { "url": [format!("{base}/fixtures/old.torrent")] }
        }
    });
    let raw1 = json!({
        alpha_nsfid.clone(): TORRENT_HASH,
        beta_nsfid.clone(): TORRENT_HASH
    });
    let direct1 = json!({
        keep_hash.clone(): {
            "size": b"kept payload".len(),
            "delivery": { "url": [format!("{base}/keep.bin")] }
        },
        drop_hash.clone(): {
            "size": b"dropped payload".len(),
            "delivery": { "url": [format!("{base}/drop.bin")] }
        }
    });
    let body1 = manifest_body(namespace, 1, raw1, torrents1, direct1);
    let (signature1, public_key) = sign_manifest(&body1, namespace);
    install_signed_manifest(&server, &manifest_path, &body1, &signature1);

    let temp = TempRoot::new("manifest-sweep");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().expect("remaster refresh"), 1);

    {
        let store = Store::open(temp.cache().join(".nodestone")).unwrap();
        assert!(store.lookup(&alpha_nsfid).unwrap().is_some());
        assert!(store.lookup(&beta_nsfid).unwrap().is_some());
        fs::write(store.torrent_path(&old_torrent), b"stale torrent").unwrap();
        for (hash, path) in [(&keep_hash, "kept.bin"), (&drop_hash, "dropped.bin")] {
            store
                .set_direct_file_state(&DirectFileState {
                    sha256: hash.clone(),
                    size: 1,
                    local_path: path.to_string(),
                    last_used_at: 1,
                })
                .unwrap();
        }
    }

    let torrents2 = json!({
        TORRENT_HASH: { "delivery": { "url": [format!("{base}/fixtures/seeding-fixture.torrent")] } }
    });
    let raw2 = json!({ alpha_nsfid.clone(): TORRENT_HASH });
    let direct2 = json!({
        keep_hash.clone(): {
            "size": b"kept payload".len(),
            "delivery": { "url": [format!("{base}/keep.bin")] }
        }
    });
    let body2 = manifest_body(namespace, 2, raw2, torrents2, direct2);
    let (signature2, _) = sign_manifest(&body2, namespace);
    install_signed_manifest(&server, &manifest_path, &body2, &signature2);

    assert_eq!(client.refresh_manifest().expect("revised refresh"), 2);
    let store = Store::open(temp.cache().join(".nodestone")).unwrap();
    assert_eq!(store.get_revision().unwrap(), 2);
    assert!(
        store.lookup(&beta_nsfid).unwrap().is_none(),
        "the published raw_kv replaces the cached NSFID mapping"
    );
    assert_eq!(
        store
            .lookup(&alpha_nsfid)
            .unwrap()
            .expect("the published mapping stays")
            .torrenthash,
        TORRENT_HASH
    );
    assert!(
        !store.torrent_path(&old_torrent).exists(),
        "a dropped torrent file is removed from the cache"
    );
    assert!(
        store.direct_file_state(&keep_hash).unwrap().is_some(),
        "a still-published direct file keeps its state"
    );
    assert!(
        store.direct_file_state(&drop_hash).unwrap().is_none(),
        "unpublished direct-file bookkeeping is pruned"
    );
}

#[test]
fn direct_file_404_refreshes_manifest_and_retries_changed_mapping() {
    let server = TestServer::start();
    let namespace = "direct-404-heal";
    let base = server.base();
    let logical_url = "http://example.invalid/minecraft/world.bin";
    let nsfid = nsfid_from_url(logical_url).unwrap();
    let old_body = b"old payload that is gone".to_vec();
    let new_body = b"replacement payload".to_vec();
    let old_hash = sha256_hex(&old_body);
    let new_hash = sha256_hex(&new_body);
    let old_url = format!("{base}/files/old.bin");
    let new_url = format!("{base}/files/new.bin");
    server.route("/files/new.bin", 200, new_body.clone());
    let manifest_path = format!("/v012/{namespace}/latest.json");

    let body1 = manifest_body(
        namespace,
        1,
        json!({ nsfid.clone(): old_hash.clone() }),
        json!({}),
        json!({
            old_hash.clone(): {
                "size": old_body.len(),
                "delivery": { "url": [old_url.clone()] }
            }
        }),
    );
    let (signature1, public_key) = sign_manifest(&body1, namespace);
    install_signed_manifest(&server, &manifest_path, &body1, &signature1);

    let temp = TempRoot::new("direct-404-heal");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let body2 = manifest_body(
        namespace,
        2,
        json!({ nsfid.clone(): new_hash.clone() }),
        json!({}),
        json!({
            new_hash.clone(): {
                "size": new_body.len(),
                "delivery": { "url": [new_url.clone()] }
            }
        }),
    );
    let (signature2, _) = sign_manifest(&body2, namespace);
    install_signed_manifest(&server, &manifest_path, &body2, &signature2);

    let requests = vec![FileRequest {
        nsfid_or_url: logical_url.to_string(),
        target_path: Some("healed/world.bin".to_string()),
    }];
    let outcome = client.download_files(&requests, None, None).unwrap();
    assert!(outcome.is_total_success(), "{:?}", outcome.results);
    assert_eq!(
        fs::read(temp.downloads().join("healed").join("world.bin")).unwrap(),
        new_body
    );
    assert_eq!(client.local_revision(), 2);
    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == manifest_path)
            .count(),
        2,
        "one forced refresh, then the changed mapping is retried: {recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/files/old.bin")
            .count(),
        1,
        "the gone asset is not retried until the mapping changes: {recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/files/new.bin")
            .count(),
        1,
        "{recorded:?}"
    );
}

#[test]
fn unchanged_mapping_after_direct_404_returns_original_error_without_retry() {
    let server = TestServer::start();
    let namespace = "direct-404-unchanged";
    let base = server.base();
    let logical_url = "http://example.invalid/minecraft/still-missing.bin";
    let nsfid = nsfid_from_url(logical_url).unwrap();
    let missing_body = b"missing".to_vec();
    let missing_hash = sha256_hex(&missing_body);
    let missing_url = format!("{base}/files/missing.bin");
    let manifest_path = format!("/v012/{namespace}/latest.json");
    let body = manifest_body(
        namespace,
        1,
        json!({ nsfid.clone(): missing_hash.clone() }),
        json!({}),
        json!({
            missing_hash.clone(): {
                "size": missing_body.len(),
                "delivery": { "url": [missing_url.clone()] }
            }
        }),
    );
    let (signature, public_key) = sign_manifest(&body, namespace);
    install_signed_manifest(&server, &manifest_path, &body, &signature);

    let temp = TempRoot::new("direct-404-unchanged");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let requests = vec![FileRequest {
        nsfid_or_url: logical_url.to_string(),
        target_path: None,
    }];
    let outcome = client.download_files(&requests, None, None).unwrap();
    assert_eq!(outcome.failure_count(), 1);
    let BatchItem::Failure(failure) = &outcome.results[0] else {
        panic!("expected a 404 failure: {:?}", outcome.results[0]);
    };
    assert_eq!(failure.code, ErrorCode::SourceUnreachable as i32);
    assert!(failure.message.contains("404"), "{}", failure.message);

    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == manifest_path)
            .count(),
        2,
        "the 404 triggers one refresh even when the mapping is unchanged: {recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/files/missing.bin")
            .count(),
        1,
        "an unchanged mapping must not retry the gone asset: {recorded:?}"
    );
}

#[test]
fn missing_mapping_forces_refresh_even_with_a_fresh_ttl() {
    let server = TestServer::start();
    let namespace = "mapping-miss-refresh";
    let base = server.base();
    let first_url = "http://example.invalid/minecraft/one.bin";
    let second_url = "http://example.invalid/minecraft/two.bin";
    let first_nsfid = nsfid_from_url(first_url).unwrap();
    let second_nsfid = nsfid_from_url(second_url).unwrap();
    let first_body = b"one".to_vec();
    let second_body = b"two".to_vec();
    let first_hash = sha256_hex(&first_body);
    let second_hash = sha256_hex(&second_body);
    let manifest_path = format!("/v012/{namespace}/latest.json");

    let body1 = manifest_body(namespace, 1, json!({}), json!({}), json!({}));
    let (signature1, public_key) = sign_manifest(&body1, namespace);
    install_signed_manifest(&server, &manifest_path, &body1, &signature1);
    let temp = TempRoot::new("mapping-miss-refresh");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let body2 = manifest_body(
        namespace,
        2,
        json!({ first_nsfid.clone(): first_hash.clone() }),
        json!({}),
        json!({
            first_hash.clone(): {
                "size": first_body.len(),
                "delivery": { "url": [format!("{base}/files/one.bin")] }
            }
        }),
    );
    let (signature2, _) = sign_manifest(&body2, namespace);
    install_signed_manifest(&server, &manifest_path, &body2, &signature2);

    // The manifest was fetched moments ago, so its TTL is still fresh. A
    // missing mapping must still force a refresh instead of returning NotFound.
    let resolved = client
        .get_file(first_url)
        .expect("missing mapping refreshes");
    assert!(resolved.ends_with("one.bin"));
    assert_eq!(client.local_revision(), 2);

    let body3 = manifest_body(
        namespace,
        3,
        json!({
            first_nsfid.clone(): first_hash.clone(),
            second_nsfid.clone(): second_hash.clone()
        }),
        json!({}),
        json!({
            first_hash.clone(): {
                "size": first_body.len(),
                "delivery": { "url": [format!("{base}/files/one.bin")] }
            },
            second_hash.clone(): {
                "size": second_body.len(),
                "delivery": { "url": [format!("{base}/files/two.bin")] }
            }
        }),
    );
    let (signature3, _) = sign_manifest(&body3, namespace);
    install_signed_manifest(&server, &manifest_path, &body3, &signature3);
    let batch = client
        .get_files(&[second_url.to_string()])
        .expect("a missing mapping in a batch also refreshes");
    assert_eq!(batch.failure_count(), 0, "{:?}", batch.results);
    assert!(matches!(batch.results[0], BatchItem::File(_)));
    assert_eq!(client.local_revision(), 3);
    assert_eq!(
        server
            .recorded_paths()
            .iter()
            .filter(|path| **path == manifest_path)
            .count(),
        3,
        "one explicit refresh followed by one forced refresh per missing mapping"
    );
}

#[test]
fn torrent_url_404_refreshes_manifest_and_resolves_from_new_mapping() {
    let server = TestServer::start();
    let namespace = "torrent-404-heal";
    let base = server.base();
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let old_torrent_hash = "ab".repeat(32);
    let old_torrent_url = format!("{base}/fixtures/old.torrent");
    let new_torrent_url = format!("{base}/fixtures/new.torrent");
    server.route("/fixtures/new.torrent", 200, TORRENT.to_vec());
    let manifest_path = format!("/v012/{namespace}/latest.json");

    let body1 = manifest_body(
        namespace,
        1,
        json!({ alpha_nsfid.clone(): old_torrent_hash.clone() }),
        json!({
            old_torrent_hash.clone(): {
                "delivery": { "url": [old_torrent_url.clone()] }
            }
        }),
        json!({}),
    );
    let (signature1, public_key) = sign_manifest(&body1, namespace);
    install_signed_manifest(&server, &manifest_path, &body1, &signature1);

    let temp = TempRoot::new("torrent-404-heal");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let body2 = manifest_body(
        namespace,
        2,
        json!({ alpha_nsfid.clone(): TORRENT_HASH }),
        json!({
            TORRENT_HASH: {
                "delivery": { "url": [new_torrent_url.clone()] }
            }
        }),
        json!({}),
    );
    let (signature2, _) = sign_manifest(&body2, namespace);
    install_signed_manifest(&server, &manifest_path, &body2, &signature2);

    let path = client
        .get_file(ALPHA_URL)
        .expect("the gone .torrent URL refreshes and uses the new mapping");
    assert!(path.ends_with("alpha.txt"), "{path}");
    assert_eq!(client.local_revision(), 2);
    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == manifest_path)
            .count(),
        2,
        "{recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/fixtures/old.torrent")
            .count(),
        1,
        "{recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/fixtures/new.torrent")
            .count(),
        1,
        "{recorded:?}"
    );
}

fn install_external_nsci_manifest(
    server: &TestServer,
    namespace: &str,
    index_body: &[u8],
) -> (String, String) {
    let base = server.base();
    let index_hash = sha256_hex(index_body);
    let index_url = format!("{base}/assets/nsci/{index_hash}.json");
    server.route("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());
    let manifest = json!({
        "filetype": "nscl/v0.12",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": format!("sha256:{index_hash}"),
        "assets": {
            "torrents": {
                TORRENT_HASH: {
                    "delivery": { "url": [format!("{base}/fixtures/seeding-fixture.torrent")] }
                }
            },
            "direct_file": {
                index_hash.clone(): {
                    "delivery": { "url": [index_url] }
                }
            }
        }
    });
    let body = serde_json::to_vec(&manifest).unwrap();
    let (signature, public_key) = sign_manifest(&body, namespace);
    let path = format!("/v012/{namespace}/latest.json");
    install_signed_manifest(server, &path, &body, &signature);
    (public_key, index_hash)
}

#[test]
fn entry_index_404_retries_the_provider_refresh_once() {
    let server = TestServer::start();
    let namespace = "nsci-404-retry";
    let base = server.base();
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let index_body = serde_json::to_vec(&json!({
        "revision": 1,
        "raw_kv": { alpha_nsfid: TORRENT_HASH }
    }))
    .unwrap();
    let (public_key, index_hash) = install_external_nsci_manifest(&server, namespace, &index_body);
    server.sequence(
        &format!("/assets/nsci/{index_hash}.json"),
        vec![(404, b"not uploaded yet".to_vec()), (200, index_body)],
    );

    let temp = TempRoot::new("nsci-404-retry");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(
        client
            .refresh_manifest()
            .expect("one retry finds the lagging NSCI"),
        1
    );
    assert!(client.get_file(ALPHA_URL).is_ok());
    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == format!("/assets/nsci/{index_hash}.json"))
            .count(),
        2,
        "the entry index is retried exactly once: {recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == format!("/v012/{namespace}/latest.json"))
            .count(),
        2,
        "the retry goes through a fresh manifest fetch: {recorded:?}"
    );
}

#[test]
fn entry_index_404_is_not_retried_more_than_once() {
    let server = TestServer::start();
    let namespace = "nsci-404-twice";
    let base = server.base();
    let index_body = b"never available".to_vec();
    let (public_key, index_hash) = install_external_nsci_manifest(&server, namespace, &index_body);
    server.route(
        &format!("/assets/nsci/{index_hash}.json"),
        404,
        b"missing".to_vec(),
    );
    let temp = TempRoot::new("nsci-404-twice");
    let client = open_client(&temp, namespace, &base, public_key);
    let error = client
        .refresh_manifest()
        .expect_err("a permanently missing entry index must fail");
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error}");
    assert!(error.message.contains("404"), "{}", error.message);
    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == format!("/assets/nsci/{index_hash}.json"))
            .count(),
        2,
        "exactly one entry-index retry: {recorded:?}"
    );
}

#[test]
fn concurrent_404s_share_one_forced_manifest_refresh() {
    let server = TestServer::start();
    let namespace = "concurrent-404";
    let base = server.base();
    let logical_url = "http://example.invalid/minecraft/concurrent.bin";
    let nsfid = nsfid_from_url(logical_url).unwrap();
    let old_body = b"old concurrent payload".to_vec();
    let new_body = b"new concurrent payload".to_vec();
    let old_hash = sha256_hex(&old_body);
    let new_hash = sha256_hex(&new_body);
    let old_url = format!("{base}/files/slow-old.bin");
    let new_url = format!("{base}/files/new-concurrent.bin");
    server.route("/files/new-concurrent.bin", 200, new_body.clone());
    server.delay("/files/slow-old.bin", Duration::from_millis(250));
    let manifest_path = format!("/v012/{namespace}/latest.json");

    let body1 = manifest_body(
        namespace,
        1,
        json!({ nsfid.clone(): old_hash.clone() }),
        json!({}),
        json!({
            old_hash.clone(): {
                "size": old_body.len(),
                "delivery": { "url": [old_url.clone()] }
            }
        }),
    );
    let (signature1, public_key) = sign_manifest(&body1, namespace);
    install_signed_manifest(&server, &manifest_path, &body1, &signature1);
    let temp = TempRoot::new("concurrent-404");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let body2 = manifest_body(
        namespace,
        2,
        json!({ nsfid.clone(): new_hash.clone() }),
        json!({}),
        json!({
            new_hash.clone(): {
                "size": new_body.len(),
                "delivery": { "url": [new_url.clone()] }
            }
        }),
    );
    let (signature2, _) = sign_manifest(&body2, namespace);
    install_signed_manifest(&server, &manifest_path, &body2, &signature2);

    let barrier = Arc::new(std::sync::Barrier::new(3));
    thread::scope(|scope| {
        let mut workers = Vec::new();
        for index in 0..3 {
            let barrier = Arc::clone(&barrier);
            let client = &client;
            let logical_url = logical_url.to_string();
            workers.push(scope.spawn(move || {
                barrier.wait();
                let requests = vec![FileRequest {
                    nsfid_or_url: logical_url,
                    target_path: Some(format!("concurrent/heal-{index}.bin")),
                }];
                client.download_files(&requests, None, None)
            }));
        }
        for worker in workers {
            let outcome = worker.join().unwrap().expect("concurrent download");
            assert!(outcome.is_total_success(), "{:?}", outcome.results);
        }
    });
    for index in 0..3 {
        assert_eq!(
            fs::read(
                temp.downloads()
                    .join("concurrent")
                    .join(format!("heal-{index}.bin"))
            )
            .unwrap(),
            new_body
        );
    }
    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == manifest_path)
            .count(),
        2,
        "three concurrent failures must coalesce into one refresh: {recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/files/slow-old.bin")
            .count(),
        3,
        "each request observes the old mapping first: {recorded:?}"
    );
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == "/files/new-concurrent.bin")
            .count(),
        3,
        "{recorded:?}"
    );
}

#[test]
fn server_error_does_not_force_a_manifest_refresh() {
    let server = TestServer::start();
    let namespace = "direct-500-no-refresh";
    let base = server.base();
    let logical_url = "http://example.invalid/minecraft/error.bin";
    let nsfid = nsfid_from_url(logical_url).unwrap();
    let body = b"error payload".to_vec();
    let hash = sha256_hex(&body);
    let error_url = format!("{base}/files/server-error.bin");
    server.route("/files/server-error.bin", 500, b"broken".to_vec());
    let manifest_path = format!("/v012/{namespace}/latest.json");
    let body1 = manifest_body(
        namespace,
        1,
        json!({ nsfid.clone(): hash.clone() }),
        json!({}),
        json!({
            hash.clone(): {
                "size": body.len(),
                "delivery": { "url": [error_url.clone()] }
            }
        }),
    );
    let (signature, public_key) = sign_manifest(&body1, namespace);
    install_signed_manifest(&server, &manifest_path, &body1, &signature);
    let temp = TempRoot::new("direct-500-no-refresh");
    let client = open_client(&temp, namespace, &base, public_key);
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: logical_url.to_string(),
                target_path: None,
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.failure_count(), 1);
    let recorded = server.recorded_paths();
    assert_eq!(
        recorded
            .iter()
            .filter(|path| **path == manifest_path)
            .count(),
        1,
        "5xx must not trigger a forced manifest refresh: {recorded:?}"
    );
}
