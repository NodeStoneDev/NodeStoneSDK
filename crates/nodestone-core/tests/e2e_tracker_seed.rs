//! Peer-to-peer seeding through a local HTTP tracker, migrated from the 0.4
//! end-to-end test `seeds_bytes_to_a_second_client_over_a_tracker`.
//!
//! Two real `Client` sessions (and their native engines) run in one process:
//! a seeder that publishes the fixture torrent to a loopback HTTP tracker and
//! a downloader that discovers it there. The origin server deliberately does
//! not serve the file payload, so the only way the download can succeed is a
//! real peer transfer over loopback.
//!
//! Everything is offline: loopback tracker, loopback mock HTTP server, loopback
//! peer traffic, local disk state.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blake2::digest::Digest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use nodestone_core::config::{
    Config, NetworkCost, Options, Provider, ProxyConfig, ProxyMode, UploadLimits,
};
use nodestone_core::error::ErrorCode;
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{FileRequest, SeedState};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client};
use serde_json::{json, Value};

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const ALPHA_URL: &str = "http://libraries.minecraft.net/fixture/alpha.txt";
const BETA_URL: &str = "http://piston-meta.mojang.com/fixture/beta.txt";
const ALPHA_BODY: &[u8] = b"nodestone seeding fixture: alpha\n";
const BETA_BODY: &[u8] = b"nodestone seeding fixture: beta\n";
const DAILY_LIMIT: i64 = 1024 * 1024;

type Routes = Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>;

// ---------------------------------------------------------------------------
// Local loopback HTTP origin (manifest + torrent metadata only)
// ---------------------------------------------------------------------------

struct TestServer {
    addr: SocketAddr,
    routes: Routes,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let routes: Routes = Arc::new(Mutex::new(HashMap::new()));
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_log = Arc::clone(&log);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !server_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        handle_origin_connection(
                            stream,
                            Arc::clone(&server_routes),
                            Arc::clone(&server_log),
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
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

    fn normal(&self, path: &str, status: u16, body: impl Into<Vec<u8>>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), (status, body.into()));
    }

    fn hits(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_origin_connection(mut stream: TcpStream, routes: Routes, log: Arc<Mutex<Vec<String>>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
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
    let target = String::from_utf8_lossy(&request)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    log.lock().unwrap().push(target.clone());
    let (status, body) = routes
        .lock()
        .unwrap()
        .get(&target)
        .cloned()
        .unwrap_or((404, b"not found".to_vec()));
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Status",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

// ---------------------------------------------------------------------------
// Minimal HTTP tracker (BEP 3 / BEP 52 truncated info-hash, compact peers)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Announce {
    info_hash: Vec<u8>,
    peer_id: Vec<u8>,
    port: u16,
}

#[derive(Default)]
struct TrackerState {
    announces: Vec<Announce>,
}

struct TrackerServer {
    addr: SocketAddr,
    state: Arc<Mutex<TrackerState>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TrackerServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(TrackerState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !server_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        handle_tracker_connection(stream, &server_state);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        TrackerServer {
            addr,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn announce_url(&self) -> String {
        format!("http://127.0.0.1:{}/announce", self.addr.port())
    }

    fn announced(&self) -> Vec<Announce> {
        self.state.lock().unwrap().announces.clone()
    }

    fn announce_count(&self, info_hash_hex: &str) -> usize {
        self.announced()
            .iter()
            .filter(|announce| hex_lower(&announce.info_hash) == info_hash_hex)
            .count()
    }

    fn announcing_ports(&self, info_hash_hex: &str) -> Vec<u16> {
        let mut ports: Vec<u16> = self
            .announced()
            .into_iter()
            .filter(|announce| hex_lower(&announce.info_hash) == info_hash_hex)
            .filter(|announce| announce.port > 0)
            .map(|announce| announce.port)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }
}

impl Drop for TrackerServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_tracker_connection(mut stream: TcpStream, state: &Arc<Mutex<TrackerState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
    let mut buffer = [0u8; 4096];
    let mut request = Vec::new();
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") || request.len() > 65536 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let head = String::from_utf8_lossy(&request);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" {
        respond_tracker(&mut stream, 405, "Method Not Allowed", b"");
        return;
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };
    if path != "/announce" {
        respond_tracker(&mut stream, 404, "Not Found", b"");
        return;
    }

    let mut info_hash: Option<Vec<u8>> = None;
    let mut peer_id: Option<Vec<u8>> = None;
    let mut port: Option<u16> = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "info_hash" => info_hash = Some(percent_decode(value)),
            "peer_id" => peer_id = Some(percent_decode(value)),
            "port" => port = value.parse::<u16>().ok(),
            _ => {}
        }
    }
    let (Some(info_hash), Some(peer_id), Some(port)) = (info_hash, peer_id, port) else {
        respond_bencoded_failure(&mut stream, "missing info_hash, peer_id or port");
        return;
    };
    if info_hash.len() != 20 {
        respond_bencoded_failure(&mut stream, "info_hash must be 20 bytes");
        return;
    }

    let peers = {
        let mut guard = state.lock().unwrap();
        if port > 0 {
            guard.announces.push(Announce {
                info_hash: info_hash.clone(),
                peer_id: peer_id.clone(),
                port,
            });
            // Keep the table bounded for re-announcing clients.
            if guard.announces.len() > 512 {
                guard.announces.drain(..256);
            }
        }
        let mut peers = Vec::new();
        let mut seen: Vec<(Vec<u8>, u16)> = Vec::new();
        for other in &guard.announces {
            if other.info_hash != info_hash || other.port == 0 {
                continue;
            }
            if other.port == port && other.peer_id == peer_id {
                continue;
            }
            let key = (other.peer_id.clone(), other.port);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            // Every peer in this test lives on 127.0.0.1.
            peers.extend_from_slice(&[127, 0, 0, 1]);
            peers.extend_from_slice(&other.port.to_be_bytes());
        }
        peers
    };

    // d 8:interval i5e 5:peers <len>:<compact peers> e
    let mut body = Vec::new();
    body.extend_from_slice(b"d8:intervali5e5:peers");
    body.extend_from_slice(peers.len().to_string().as_bytes());
    body.push(b':');
    body.extend_from_slice(&peers);
    body.push(b'e');
    respond_tracker(&mut stream, 200, "OK", &body);
}

fn respond_tracker(stream: &mut TcpStream, status: u16, reason: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn respond_bencoded_failure(stream: &mut TcpStream, message: &str) {
    let body = format!("d14:failure reason{}:{}e", message.len(), message);
    respond_tracker(stream, 200, "OK", body.as_bytes());
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = hex_digit(bytes[index + 1]);
            let low = hex_digit(bytes[index + 2]);
            if let (Some(high), Some(low)) = (high, low) {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Temp dirs, signing, manifest and client helpers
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
            "nodestone-tracker-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        TempRoot(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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

/// Installs a signed manifest (and its `.minisig`) on the origin server.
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

fn map_entries(entries: Vec<(String, Value)>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert(key, value);
    }
    Value::Object(map)
}

/// Disjoint listen-port ranges per client, so the two engines and parallel
/// tests never fight over the default 6881..6891 window.
fn next_ports() -> (i32, i32) {
    static NEXT: AtomicI32 = AtomicI32::new(0);
    let block = NEXT.fetch_add(1, Ordering::SeqCst);
    let base = 24_000 + (std::process::id() as i32 % 200) * 40;
    let start = base + block * 20;
    (start, start + 9)
}

fn write_seed_content(root: &Path) {
    let alpha = root
        .join("libraries.minecraft.net")
        .join("fixture")
        .join("alpha.txt");
    std::fs::create_dir_all(alpha.parent().unwrap()).unwrap();
    std::fs::write(&alpha, ALPHA_BODY).unwrap();
    let beta = root
        .join("piston-meta.mojang.com")
        .join("fixture")
        .join("beta.txt");
    std::fs::create_dir_all(beta.parent().unwrap()).unwrap();
    std::fs::write(&beta, BETA_BODY).unwrap();
}

fn wait_for(
    mut condition: impl FnMut() -> bool,
    timeout: Duration,
    mut tick: impl FnMut(),
) -> bool {
    let started = Instant::now();
    loop {
        if condition() {
            return true;
        }
        if started.elapsed() >= timeout {
            return false;
        }
        tick();
        thread::sleep(Duration::from_millis(20));
    }
}

fn active_seed_state(state: SeedState) -> bool {
    matches!(state, SeedState::Seeding | SeedState::Finished)
}

// ---------------------------------------------------------------------------
// The end-to-end scenario
// ---------------------------------------------------------------------------

#[test]
fn seeds_bytes_to_a_second_client_over_a_tracker() {
    let temp = TempRoot::new("p2p");
    let tracker = TrackerServer::start();
    let tracker_url = tracker.announce_url();
    let server = TestServer::start();
    let base = server.base();

    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let beta_nsfid = nsfid_from_url(BETA_URL).unwrap();

    // Only torrent metadata is published to the origin: neither payload URL
    // has a route on the mock server, and the manifest is the only thing that
    // points at the payload. A successful download must be a peer transfer.
    let raw = raw_kv(&[(&alpha_nsfid, TORRENT_HASH), (&beta_nsfid, TORRENT_HASH)]);
    let torrents = map_entries(vec![(
        TORRENT_HASH.to_string(),
        json!({ "delivery": { "url": [format!("{base}/fixtures/seeding-fixture.torrent")] } }),
    )]);
    let (_, public_key) = serve_manifest(&server, "p2pns", 1, raw, torrents, json!({}));
    server.normal("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());
    assert!(
        !server
            .hits()
            .iter()
            .any(|hit| hit.contains("fixture/alpha.txt") || hit.contains("fixture/beta.txt")),
        "the origin must never serve payload URLs"
    );

    // -- the seeder ---------------------------------------------------------
    let seeder_root = temp.path().join("seeder");
    let seed_content = temp.path().join("seed-content");
    write_seed_content(&seed_content);
    let torrent_file = temp.path().join("seeding.torrent");
    std::fs::write(&torrent_file, TORRENT).unwrap();

    let (seeder_start, seeder_end) = next_ports();
    let seeder_options = Options {
        enable_dht: Some(false),
        enable_lsd: Some(false),
        enable_trackers: false,
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            url: None,
            no_proxy: None,
        },
        manifest_ttl_seconds: 3600,
        connect_timeout_seconds: 10,
        request_timeout_seconds: 30,
        extra_trackers: vec![tracker_url.clone()],
        listen_port_start: seeder_start,
        listen_port_end: seeder_end,
        upload_limits: UploadLimits {
            rate_limit: 0,
            daily_limit: DAILY_LIMIT,
        },
        ..Options::default()
    };
    let open_seeder = || {
        Client::open(Config {
            providers: vec![provider(
                "p2pns",
                vec!["http://127.0.0.1:1/unused".to_string()],
                &public_key,
            )],
            cache_dir: seeder_root.join("cache"),
            download_dir: seeder_root.join("download"),
            options: seeder_options.clone(),
        })
        .unwrap()
    };
    let seeder = open_seeder();
    seeder.set_network_cost(NetworkCost::Unmetered).unwrap();
    assert_eq!(
        seeder
            .seed_torrent(
                torrent_file.to_str().unwrap(),
                Some(seed_content.to_str().unwrap())
            )
            .unwrap(),
        TORRENT_HASH
    );

    let seeder_ready = wait_for(
        || {
            seeder
                .service_seed_for(TORRENT_HASH, 100, None, None)
                .map(|status| active_seed_state(status.state) && status.progress >= 1.0)
                .unwrap_or(false)
        },
        Duration::from_secs(30),
        || {},
    );
    assert!(
        seeder_ready,
        "seeder never reached an active seeding state: {:?}",
        seeder.seed_status()
    );

    // Tracker access is a runtime switch, including when it starts disabled.
    // The test tracker's interval is five seconds, so a full interval without
    // any announce proves the disabled state is not merely delaying startup.
    let announce_hash = &TORRENT_HASH[..40];
    thread::sleep(Duration::from_secs(6));
    assert_eq!(
        tracker.announce_count(announce_hash),
        0,
        "a client opened with trackers disabled still announced: {:?}",
        tracker.announced()
    );
    seeder.set_trackers_enabled(true).unwrap();
    assert!(
        wait_for(
            || tracker.announce_count(announce_hash) > 0,
            Duration::from_secs(5),
            || {}
        ),
        "enabling trackers did not start announces: {:?}",
        tracker.announced()
    );
    seeder.set_trackers_enabled(false).unwrap();
    thread::sleep(Duration::from_millis(250));
    let paused_announces = tracker.announce_count(announce_hash);
    thread::sleep(Duration::from_secs(6));
    assert_eq!(
        tracker.announce_count(announce_hash),
        paused_announces,
        "a running client kept announcing after trackers were disabled: {:?}",
        tracker.announced()
    );
    seeder.set_trackers_enabled(true).unwrap();
    assert!(
        wait_for(
            || tracker.announce_count(announce_hash) > paused_announces,
            Duration::from_secs(8),
            || {}
        ),
        "re-enabling trackers did not resume announces: {:?}",
        tracker.announced()
    );

    // -- the downloader -----------------------------------------------------
    let downloader_root = temp.path().join("downloader");
    let (downloader_start, downloader_end) = next_ports();
    let downloader_options = Options {
        enable_dht: Some(false),
        enable_lsd: Some(false),
        manifest_ttl_seconds: 60,
        connect_timeout_seconds: 10,
        request_timeout_seconds: 30,
        stall_timeout_seconds: 10,
        extra_trackers: vec![tracker_url.clone()],
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            url: None,
            no_proxy: None,
        },
        listen_port_start: downloader_start,
        listen_port_end: downloader_end,
        ..Options::default()
    };
    let downloader = Client::open(Config {
        providers: vec![provider("p2pns", vec![base.clone()], &public_key)],
        cache_dir: downloader_root.join("cache"),
        download_dir: downloader_root.join("download"),
        options: downloader_options,
    })
    .unwrap();
    // Disabling upload-during-download blocks piece payload uploads on every
    // network type; an unmetered peer download must still complete normally.
    downloader.set_network_cost(NetworkCost::Unmetered).unwrap();
    let mut downloader_policy = downloader.upload_policy();
    assert!(downloader_policy.upload_while_downloading);
    downloader_policy.upload_while_downloading = false;
    downloader_policy.seed_on_metered = true;
    downloader.set_upload_policy(downloader_policy).unwrap();
    assert!(!downloader.upload_policy().upload_while_downloading);
    // A client without a daily allowance reports "unlimited", not a number.
    assert_eq!(downloader.remaining_daily_upload(), -1);
    assert_eq!(downloader.uploaded_today(), 0);
    assert_eq!(downloader.refresh_manifest().unwrap(), 1);

    // The download runs on a worker so the seeder keeps being serviced: the
    // seeding loop is the daemon loop, and libtorrent only serves peers while
    // its session is being driven.
    let cancel = CancelHandle::new();
    let worker_cancel = cancel.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    let timed_out = Arc::new(AtomicBool::new(false));
    let worker_timed_out = Arc::clone(&timed_out);
    let started = Instant::now();
    let downloader_ref = &downloader;
    let outcome = thread::scope(|scope| {
        let handle = scope.spawn(move || {
            let alpha = downloader_ref
                .download_files(
                    &[FileRequest {
                        nsfid_or_url: ALPHA_URL.to_string(),
                        target_path: None,
                    }],
                    None,
                    Some(worker_cancel.clone()),
                )
                .map_err(|error| format!("alpha download failed: {error}"));
            let beta = if alpha.is_ok() {
                downloader_ref
                    .download_files(
                        &[FileRequest {
                            nsfid_or_url: BETA_URL.to_string(),
                            target_path: None,
                        }],
                        None,
                        Some(worker_cancel),
                    )
                    .map_err(|error| format!("beta download failed: {error}"))
            } else {
                Err("beta download skipped because alpha failed".to_string())
            };
            worker_finished.store(true, Ordering::SeqCst);
            (alpha, beta)
        });

        let deadline = Instant::now() + Duration::from_secs(45);
        while !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
            let _ = seeder.service_seed_for(TORRENT_HASH, 100, None, None);
            thread::sleep(Duration::from_millis(20));
        }
        if !finished.load(Ordering::SeqCst) {
            worker_timed_out.store(true, Ordering::SeqCst);
            cancel.cancel();
        }
        handle.join().expect("download worker panicked")
    });
    let elapsed = started.elapsed();

    let diagnostics = || {
        format!(
            "elapsed={elapsed:?}, seeder status={:?}, tracker announcements={:?}, origin hits={:?}",
            seeder.seed_status(),
            tracker.announced(),
            server.hits()
        )
    };
    assert!(
        !timed_out.load(Ordering::SeqCst),
        "peer-to-peer download did not finish within 45s: {}",
        diagnostics()
    );
    let (alpha_result, beta_result) = outcome;
    let alpha_outcome = match alpha_result {
        Ok(outcome) => outcome,
        Err(error) => panic!("{error}: {}", diagnostics()),
    };
    let beta_outcome = match beta_result {
        Ok(outcome) => outcome,
        Err(error) => panic!("{error}: {}", diagnostics()),
    };
    for (label, outcome, expected, expected_path) in [
        ("alpha", &alpha_outcome, ALPHA_BODY, ALPHA_URL),
        ("beta", &beta_outcome, BETA_BODY, BETA_URL),
    ] {
        assert_eq!(
            outcome.failure_count(),
            0,
            "{label} batch reported failures: {:?}; {}",
            outcome.failures().collect::<Vec<_>>(),
            diagnostics()
        );
        let files: Vec<_> = outcome.files().collect();
        assert_eq!(files.len(), 1, "{label} outcome must hold one file");
        let file = files[0];
        assert_eq!(
            file.nsfid,
            nsfid_from_url(expected_path).unwrap(),
            "{label} nsfid"
        );
        assert_eq!(
            file.torrenthash.as_deref().map(str::to_ascii_lowercase),
            Some(TORRENT_HASH.to_string()),
            "{label} torrenthash"
        );
        let path = Path::new(&file.local_path);
        assert!(
            path.is_file(),
            "{label} downloaded file missing at {}: {}",
            path.display(),
            diagnostics()
        );
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(
            bytes, expected,
            "{label} downloaded through the swarm must match the fixture bytes"
        );
    }

    // The bytes were served by the seeder, not by the origin.
    let origin_allowed = |hit: &str| {
        hit == "/v012/p2pns/latest.json"
            || hit == "/v012/p2pns/latest.json.1.minisig"
            || hit == "/fixtures/seeding-fixture.torrent"
    };
    let hits = server.hits();
    assert!(
        hits.iter().all(|hit| origin_allowed(hit)),
        "the download performed unexpected origin requests: {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|hit| hit == "/fixtures/seeding-fixture.torrent"),
        "the downloader should have fetched the torrent metadata from the origin: {hits:?}"
    );

    // -- it really was a peer transfer --------------------------------------
    let mut seeder_status = None;
    let uploaded_seen = wait_for(
        || {
            if let Ok(statuses) = seeder.seed_status() {
                if let Some(status) = statuses.iter().find(|s| s.torrenthash == TORRENT_HASH) {
                    seeder_status = Some(status.clone());
                }
            }
            let _ = seeder.service_seed_for(TORRENT_HASH, 100, None, None);
            seeder
                .seed_status()
                .map(|statuses| statuses.iter().any(|s| s.total_upload > 0))
                .unwrap_or(false)
        },
        Duration::from_secs(20),
        || {},
    );
    let seeder_status = seeder_status.unwrap_or_else(|| {
        panic!(
            "seeder reported no status for {TORRENT_HASH}: {}",
            diagnostics()
        )
    });
    assert!(
        uploaded_seen && seeder_status.total_upload > 0,
        "the seeder uploaded no payload bytes: {seeder_status:?}; {}",
        diagnostics()
    );
    assert!(
        active_seed_state(seeder.seed_state(TORRENT_HASH).unwrap()),
        "seeder state after the transfer should stay active: {:?}",
        seeder.seed_state(TORRENT_HASH)
    );

    // Both clients announced the torrent: a BT v2 info-hash is 32 bytes, but
    // an HTTP announce carries the truncated 20-byte form (BEP 52), so the
    // tracker's record is the first 40 hex characters of the v2 hash.
    let announced_hash = &TORRENT_HASH[..40];
    let both_announced = wait_for(
        || {
            let _ = seeder.service_seed_for(TORRENT_HASH, 100, None, None);
            tracker.announcing_ports(announced_hash).len() >= 2
        },
        Duration::from_secs(20),
        || {},
    );
    let announcing = tracker.announcing_ports(announced_hash);
    assert!(
        tracker.announce_count(announced_hash) > 0,
        "the tracker recorded no announce for {announced_hash}: {:?}",
        tracker.announced()
    );
    assert!(
        both_announced && announcing.len() >= 2,
        "both clients must announce distinct listening ports, got {announcing:?} from {:?}",
        tracker.announced()
    );
    assert!(
        seeder
            .seed_status()
            .unwrap()
            .iter()
            .any(|s| s.num_peers >= 0),
        "seeder status must stay readable"
    );

    // -- the downloader can seed what it just downloaded --------------------
    let plan = downloader.plan_seed(TORRENT_HASH).unwrap();
    assert_eq!(plan.torrenthash, TORRENT_HASH);
    assert!(
        plan.complete(),
        "plan_seed must describe the layout the peer download wrote: missing={:?}, size_mismatch={:?}, files={:?}",
        plan.missing,
        plan.size_mismatch,
        plan.files
    );
    assert!(!plan.files.is_empty());
    for file in &plan.files {
        assert!(
            Path::new(&file.expected_path).is_file(),
            "planned file {} is missing",
            file.expected_path
        );
    }
    assert_eq!(
        downloader.seed_downloaded(TORRENT_HASH).unwrap(),
        TORRENT_HASH
    );
    let reseed_reached = wait_for(
        || {
            downloader
                .service_seed_for(TORRENT_HASH, 100, None, None)
                .map(|status| active_seed_state(status.state))
                .unwrap_or(false)
        },
        Duration::from_secs(30),
        || {},
    );
    assert!(
        reseed_reached,
        "seeding the downloaded torrent never became active: {:?}",
        downloader.seed_status()
    );
    downloader.stop_seed(TORRENT_HASH).unwrap();

    // A hash this client never downloaded has no cached torrent, so the plan
    // call says so instead of inventing paths.
    let unknown = "0".repeat(64);
    let error = downloader
        .plan_seed(&unknown)
        .expect_err("plan_seed must reject an uncached torrent");
    assert_eq!(error.code, ErrorCode::NotFound, "{error}");
    assert!(
        error.message.contains("no cached torrent"),
        "unexpected message: {error}"
    );

    // -- upload metering ----------------------------------------------------
    // `uploaded_today()` is the meter, not the raw libtorrent counter, and it
    // is folded in by the client's service tick, so poll it while servicing.
    let mut uploaded = 0;
    let metered = wait_for(
        || {
            let _ = seeder.service_seed_for(TORRENT_HASH, 100, None, None);
            uploaded = seeder.uploaded_today();
            uploaded > 0
        },
        Duration::from_secs(20),
        || {},
    );
    assert!(
        metered && uploaded > 0,
        "the seeder uploaded {:?} bytes but uploaded_today() is still 0: {}",
        seeder_status.total_upload,
        diagnostics()
    );
    assert_eq!(seeder.uploaded_today(), uploaded);
    assert_eq!(seeder.remaining_daily_upload(), DAILY_LIMIT - uploaded);

    // -- the counter survives a restart -------------------------------------
    let before_restart = seeder.uploaded_today();
    assert!(before_restart > 0);
    drop(seeder);

    let reloaded = open_seeder();
    let after_restart = reloaded.uploaded_today();
    assert!(
        after_restart > 0,
        "the upload meter must be flushed to disk before the client shuts down"
    );
    // Not equality: a flush between the last tick and shutdown may be skipped,
    // in which case the reloaded counter is behind by design.
    assert!(
        after_restart <= before_restart,
        "reloaded counter {after_restart} must not exceed the recorded {before_restart}"
    );
    assert_eq!(
        reloaded.remaining_daily_upload(),
        DAILY_LIMIT - after_restart
    );
    drop(reloaded);
    downloader.shutdown();
}

#[test]
fn stop_seed_cancels_an_in_progress_torrent_download() {
    let temp = TempRoot::new("stop-transfer");
    let tracker = TrackerServer::start();
    let tracker_url = tracker.announce_url();
    let server = TestServer::start();
    let base = server.base();

    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let raw = raw_kv(&[(&alpha_nsfid, TORRENT_HASH)]);
    let torrents = map_entries(vec![(
        TORRENT_HASH.to_string(),
        json!({ "delivery": { "url": [format!("{base}/fixtures/seeding-fixture.torrent")] } }),
    )]);
    let (_, public_key) = serve_manifest(&server, "stopns", 1, raw, torrents, json!({}));
    server.normal("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());

    let seeder_root = temp.path().join("seeder");
    let seed_content = temp.path().join("seed-content");
    write_seed_content(&seed_content);
    let torrent_file = temp.path().join("seeding.torrent");
    std::fs::write(&torrent_file, TORRENT).unwrap();

    let (seeder_start, seeder_end) = next_ports();
    let seeder = Client::open(Config {
        providers: vec![provider(
            "stopns",
            vec!["http://127.0.0.1:1/unused".to_string()],
            &public_key,
        )],
        cache_dir: seeder_root.join("cache"),
        download_dir: seeder_root.join("download"),
        options: Options {
            enable_dht: Some(false),
            enable_lsd: Some(false),
            extra_trackers: vec![tracker_url.clone()],
            listen_port_start: seeder_start,
            listen_port_end: seeder_end,
            // Keep the transfer in flight long enough to observe a live
            // download, then cancel it through `stop_seed` on the other client.
            upload_limits: UploadLimits {
                rate_limit: 1024,
                daily_limit: DAILY_LIMIT,
            },
            ..Options::default()
        },
    })
    .unwrap();
    seeder.set_network_cost(NetworkCost::Unmetered).unwrap();
    assert_eq!(
        seeder
            .seed_torrent(
                torrent_file.to_str().unwrap(),
                Some(seed_content.to_str().unwrap())
            )
            .unwrap(),
        TORRENT_HASH
    );
    let seeder_ready = wait_for(
        || {
            seeder
                .service_seed_for(TORRENT_HASH, 100, None, None)
                .map(|status| active_seed_state(status.state) && status.progress >= 1.0)
                .unwrap_or(false)
        },
        Duration::from_secs(30),
        || {},
    );
    assert!(
        seeder_ready,
        "seeder never reached an active seeding state: {:?}",
        seeder.seed_status()
    );

    let downloader_root = temp.path().join("downloader");
    let (downloader_start, downloader_end) = next_ports();
    let downloader = Client::open(Config {
        providers: vec![provider("stopns", vec![base.clone()], &public_key)],
        cache_dir: downloader_root.join("cache"),
        download_dir: downloader_root.join("download"),
        options: Options {
            enable_dht: Some(false),
            enable_lsd: Some(false),
            listen_port_start: downloader_start,
            listen_port_end: downloader_end,
            stall_timeout_seconds: 10,
            ..Options::default()
        },
    })
    .unwrap();
    downloader.set_network_cost(NetworkCost::Unmetered).unwrap();
    assert_eq!(downloader.refresh_manifest().unwrap(), 1);

    let cancel = CancelHandle::new();
    let worker_cancel = cancel.clone();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    let downloader_ref = &downloader;
    let (transfer_started, stop_result, timed_out) = thread::scope(|scope| {
        let handle = scope.spawn(move || {
            let result = downloader_ref.download_files(
                &[FileRequest {
                    nsfid_or_url: ALPHA_URL.to_string(),
                    target_path: None,
                }],
                None,
                Some(worker_cancel),
            );
            worker_finished.store(true, Ordering::SeqCst);
            result
        });

        // Without a tracker or DHT/LSD the download cannot discover the seeder,
        // so it stays in progress until we cancel it. Retry stop_seed until the
        // worker has registered the torrent and the cancellation succeeds.
        let mut stop_result = None;
        let deadline = Instant::now() + Duration::from_secs(45);
        while Instant::now() < deadline && !finished.load(Ordering::SeqCst) {
            let _ = seeder.service_seed_for(TORRENT_HASH, 100, None, None);
            match downloader.stop_seed(TORRENT_HASH) {
                Ok(()) => {
                    stop_result = Some(Ok(()));
                    break;
                }
                Err(error) if error.code == ErrorCode::TorrentUnavailable => {}
                Err(error) => {
                    stop_result = Some(Err(error));
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let transfer_started = stop_result.is_some();

        let deadline = Instant::now() + Duration::from_secs(15);
        while !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
            let _ = seeder.service_seed_for(TORRENT_HASH, 100, None, None);
            thread::sleep(Duration::from_millis(20));
        }
        let timed_out = !finished.load(Ordering::SeqCst);
        if timed_out {
            cancel.cancel();
        }
        let outcome = handle.join().expect("download worker panicked");
        (transfer_started, stop_result, (timed_out, outcome))
    });

    assert!(
        transfer_started,
        "the download never registered for stop_seed in time: seeder={:?} tracker={:?}",
        seeder.seed_status(),
        tracker.announced()
    );
    let stop_result =
        stop_result.expect("stop_seed must be called while the transfer is in flight");
    assert!(stop_result.is_ok(), "stop_seed failed: {stop_result:?}");

    let (timed_out, outcome) = timed_out;
    assert!(
        !timed_out,
        "the download worker did not stop after stop_seed: seeder={:?}",
        seeder.seed_status()
    );
    match outcome {
        Ok(outcome) => {
            assert_eq!(outcome.failure_count(), 1, "{outcome:?}");
            let failure = outcome.failures().next().unwrap();
            assert_eq!(
                failure.code,
                ErrorCode::Cancelled.as_i32(),
                "unexpected failure: {failure:?}"
            );
            assert_eq!(failure.code_name, "Cancelled");
            assert!(
                failure.message.contains("stopped"),
                "unexpected failure message: {}",
                failure.message
            );
        }
        Err(error) => {
            assert_eq!(
                error.code,
                ErrorCode::Cancelled,
                "unexpected error: {error:?}"
            );
            assert!(
                error.message.contains("stopped"),
                "unexpected error message: {}",
                error.message
            );
        }
    }
    assert!(
        downloader
            .seed_status()
            .map(|s| s.is_empty())
            .unwrap_or(false),
        "the stopped download must not stay registered as a seed: {:?}",
        downloader.seed_status()
    );
    let stop_again = downloader
        .stop_seed(TORRENT_HASH)
        .expect_err("a stopped download must not remain registered");
    assert_eq!(
        stop_again.code,
        ErrorCode::TorrentUnavailable,
        "unexpected error: {stop_again}"
    );
    assert!(
        active_seed_state(seeder.seed_state(TORRENT_HASH).unwrap()),
        "the seeder must remain active after the downloader stops: {:?}",
        seeder.seed_state(TORRENT_HASH)
    );
    seeder.stop_seed(TORRENT_HASH).unwrap();
}
