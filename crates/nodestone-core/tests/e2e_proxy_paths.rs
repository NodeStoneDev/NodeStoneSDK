//! SOCKS5 proxy authentication and resolution tests plus Unicode and Windows
//! long-path download/cache/seeding tests.
//!
//! Every test is offline: loopback HTTP/SOCKS5 servers and local temporary
//! directories only.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use blake2::digest::Digest as BlakeDigest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::Sha256;

use nodestone_core::config::{Config, Options, Provider, ProxyConfig, ProxyMode};
use nodestone_core::error::ErrorCode;
use nodestone_core::http::{HttpClient, HttpSettings};
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{FileRequest, ProgressScope, SeedState};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client, ErrorPhase};

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const FIXTURE_KEY: &str = "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";
const ALPHA_BODY: &[u8] = b"nodestone seeding fixture: alpha\n";
const BETA_BODY: &[u8] = b"nodestone seeding fixture: beta\n";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let root = base.join(format!(
            "nodestone-proxypaths-{name}-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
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

#[cfg(not(windows))]
fn remove_tree(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

#[cfg(windows)]
fn remove_tree(path: &Path) {
    if fs::remove_dir_all(path).is_err() {
        let _ = fs::remove_dir_all(verbatim_path(path));
    }
}

#[cfg(windows)]
fn verbatim_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap().join(path)
    };
    let text = absolute.to_string_lossy().replace('/', "\\");
    if text.starts_with(r"\\?\") {
        PathBuf::from(text)
    } else {
        PathBuf::from(format!(r"\\?\{}", text))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        remove_tree(&self.0);
    }
}

#[derive(Clone)]
struct Route {
    status: u16,
    body: Vec<u8>,
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    path: String,
}

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Arc<Mutex<HashMap<String, Route>>> = Arc::new(Mutex::new(HashMap::new()));
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_requests = Arc::clone(&requests);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let routes = Arc::clone(&server_routes);
                let requests = Arc::clone(&server_requests);
                thread::spawn(move || handle_http_connection(stream, routes, requests));
            }
        });
        TestServer {
            addr,
            routes,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }

    fn route(&self, path: &str, status: u16, body: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), Route { status, body });
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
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

fn handle_http_connection(
    mut stream: TcpStream,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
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
    let first = text.split("\r\n").next().unwrap_or_default();
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    requests
        .lock()
        .unwrap()
        .push(RecordedRequest { path: path.clone() });
    let route = routes.lock().unwrap().get(&path).cloned().unwrap_or(Route {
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

// ---------------------------------------------------------------------------
// Minimal SOCKS5 proxy server (RFC 1928 + RFC 1929 username/password)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct SocksConnect {
    atyp: u8,
    target: String,
    port: u16,
}

#[derive(Clone, Debug, Default)]
struct SocksState {
    required_auth: Option<(String, String)>,
    greetings: Vec<Vec<u8>>,
    auth_attempts: Vec<(String, String)>,
    auth_successes: usize,
    auth_failures: usize,
    connects: Vec<SocksConnect>,
}

struct Socks5Server {
    addr: SocketAddr,
    state: Arc<Mutex<SocksState>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Socks5Server {
    fn start(required_auth: Option<(&str, &str)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(SocksState {
            required_auth: required_auth.map(|(user, pass)| (user.to_string(), pass.to_string())),
            ..SocksState::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let state = Arc::clone(&server_state);
                thread::spawn(move || {
                    let _ = handle_socks5(stream, state);
                });
            }
        });
        Socks5Server {
            addr,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }

    fn snapshot(&self) -> SocksState {
        self.state.lock().unwrap().clone()
    }
}

impl Drop for Socks5Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn socks_reply(code: u8) -> [u8; 10] {
    [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
}

/// The fake proxy only ever forwards to loopback addresses. Any loopback form
/// (IPv4, IPv6, or the `localhost` name) is mapped to 127.0.0.1 so the test
/// origin only needs one listener regardless of how the client resolved it.
fn socks_connect_target(atyp: u8, target: &str, port: u16) -> SocketAddr {
    let loopback = SocketAddr::from(([127, 0, 0, 1], port));
    if atyp == 3 {
        return loopback;
    }
    if let Ok(ip) = target.parse::<IpAddr>() {
        if ip.is_loopback() {
            return loopback;
        }
        return SocketAddr::new(ip, port);
    }
    loopback
}

fn handle_socks5(mut stream: TcpStream, state: Arc<Mutex<SocksState>>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    // Greeting: VER NMETHODS METHODS...
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting)?;
    if greeting[0] != 5 {
        return Ok(());
    }
    let mut methods = vec![0u8; greeting[1] as usize];
    stream.read_exact(&mut methods)?;
    let (chosen, required_auth) = {
        let mut state = state.lock().unwrap();
        state.greetings.push(methods.clone());
        let required = state.required_auth.clone();
        let chosen = if required.is_some() {
            if methods.contains(&0x02) {
                0x02
            } else {
                0xff
            }
        } else if methods.contains(&0x00) {
            0x00
        } else if methods.contains(&0x02) {
            0x02
        } else {
            0xff
        };
        (chosen, required)
    };
    stream.write_all(&[5, chosen])?;
    stream.flush()?;
    if chosen == 0xff {
        return Ok(());
    }

    if chosen == 0x02 {
        // RFC 1929: VER ULEN UNAME PLEN PASSWD
        let mut head = [0u8; 2];
        stream.read_exact(&mut head)?;
        if head[0] != 1 {
            return Ok(());
        }
        let mut username = vec![0u8; head[1] as usize];
        stream.read_exact(&mut username)?;
        let mut plen = [0u8; 1];
        stream.read_exact(&mut plen)?;
        let mut password = vec![0u8; plen[0] as usize];
        stream.read_exact(&mut password)?;
        let username = String::from_utf8_lossy(&username).into_owned();
        let password = String::from_utf8_lossy(&password).into_owned();
        let accepted = required_auth
            .as_ref()
            .map(|(user, pass)| *user == username && *pass == password)
            .unwrap_or(false);
        {
            let mut state = state.lock().unwrap();
            state.auth_attempts.push((username, password));
            if accepted {
                state.auth_successes += 1;
            } else {
                state.auth_failures += 1;
            }
        }
        stream.write_all(&[1, if accepted { 0 } else { 1 }])?;
        stream.flush()?;
        if !accepted {
            return Ok(());
        }
    }

    // CONNECT request: VER CMD RSV ATYP DST.ADDR DST.PORT
    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    if head[0] != 5 {
        return Ok(());
    }
    let command = head[1];
    let atyp = head[3];
    let target = match atyp {
        1 => {
            let mut bytes = [0u8; 4];
            stream.read_exact(&mut bytes)?;
            IpAddr::from(bytes).to_string()
        }
        4 => {
            let mut bytes = [0u8; 16];
            stream.read_exact(&mut bytes)?;
            IpAddr::from(bytes).to_string()
        }
        3 => {
            let mut length = [0u8; 1];
            stream.read_exact(&mut length)?;
            let mut bytes = vec![0u8; length[0] as usize];
            stream.read_exact(&mut bytes)?;
            String::from_utf8_lossy(&bytes).into_owned()
        }
        _ => return Ok(()),
    };
    let mut port_bytes = [0u8; 2];
    stream.read_exact(&mut port_bytes)?;
    let port = u16::from_be_bytes(port_bytes);
    state.lock().unwrap().connects.push(SocksConnect {
        atyp,
        target: target.clone(),
        port,
    });
    if command != 1 {
        stream.write_all(&socks_reply(0x07))?;
        return Ok(());
    }
    let destination = socks_connect_target(atyp, &target, port);
    let upstream = match TcpStream::connect_timeout(&destination, Duration::from_secs(3)) {
        Ok(stream) => stream,
        Err(_) => {
            stream.write_all(&socks_reply(0x05))?;
            return Ok(());
        }
    };
    stream.write_all(&socks_reply(0x00))?;
    stream.flush()?;

    let mut client_read = stream.try_clone()?;
    let mut upstream_write = upstream.try_clone()?;
    let uplink = thread::spawn(move || {
        let _ = std::io::copy(&mut client_read, &mut upstream_write);
        let _ = upstream_write.shutdown(Shutdown::Write);
    });
    let mut upstream_read = upstream;
    let mut client_write = stream;
    let _ = std::io::copy(&mut upstream_read, &mut client_write);
    // The origin closes after one response; closing the client side wakes the
    // uplink copy so the relay thread exits deterministically.
    let _ = client_write.shutdown(Shutdown::Both);
    let _ = uplink.join();
    Ok(())
}

// ---------------------------------------------------------------------------
// Manifest helpers
// ---------------------------------------------------------------------------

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

fn manifest_document(
    namespace: &str,
    raw_kv: &[(&str, &str)],
    direct_file: Value,
) -> (Vec<u8>, String, String) {
    let mut kv = serde_json::Map::new();
    for (key, value) in raw_kv {
        kv.insert((*key).to_string(), Value::String((*value).to_string()));
    }
    let manifest = json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": kv },
        "assets": { "torrents": {}, "direct_file": direct_file }
    });
    let body = serde_json::to_vec(&manifest).unwrap();
    let (signature, public_key) = sign_manifest(&body, namespace);
    (body, signature, public_key)
}

fn direct_entries(entries: Vec<(String, Value)>) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert(key, value);
    }
    Value::Object(map)
}

fn provider(base: &str, namespace: &str, public_key: String) -> Provider {
    Provider {
        namespace: namespace.to_string(),
        urls: vec![base.to_string()],
        keys: vec![public_key],
        allow_legacy_signatures: false,
    }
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

fn explicit_proxy(url: String) -> ProxyConfig {
    ProxyConfig {
        mode: ProxyMode::Explicit,
        url: Some(url),
        no_proxy: None,
    }
}

fn http_with_proxy(proxy_url: String) -> HttpClient {
    HttpClient::with_settings(HttpSettings {
        proxy: explicit_proxy(proxy_url),
        request_timeout: Some(Duration::from_secs(10)),
        ..HttpSettings::default()
    })
    .unwrap()
}

fn files_with_suffix(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if entry_path.is_dir() {
                stack.push(entry_path);
            } else if entry_path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.ends_with(suffix))
                .unwrap_or(false)
            {
                found.push(entry_path);
            }
        }
    }
    found
}

fn wait_for(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if condition() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn write_seed_content(root: &Path) {
    let alpha = root
        .join("libraries.minecraft.net")
        .join("fixture")
        .join("alpha.txt");
    fs::create_dir_all(alpha.parent().unwrap()).unwrap();
    fs::write(&alpha, ALPHA_BODY).unwrap();
    let beta = root
        .join("piston-meta.mojang.com")
        .join("fixture")
        .join("beta.txt");
    fs::create_dir_all(beta.parent().unwrap()).unwrap();
    fs::write(&beta, BETA_BODY).unwrap();
}

// ---------------------------------------------------------------------------
// SOCKS5 tests
// ---------------------------------------------------------------------------

#[test]
fn socks5_proxy_authenticates_and_carries_client_traffic() {
    let origin = TestServer::start();
    let origin_base = origin.base();
    let origin_port = origin.port();
    let body = b"socks5 proxied direct payload\n".to_vec();
    let hash = sha256_hex(&body);
    let file_url = format!("{origin_base}/files/hello.bin");
    let nsfid = nsfid_from_url(&file_url).unwrap();
    let direct = direct_entries(vec![(
        hash.clone(),
        json!({
            "size": body.len(),
            "delivery": { "url": [file_url] }
        }),
    )]);
    let (manifest, signature, public_key) = manifest_document("socks5", &[(&nsfid, &hash)], direct);
    origin.route("/v012/socks5/latest.json", 200, manifest);
    origin.route(
        "/v012/socks5/latest.json.1.minisig",
        200,
        signature.into_bytes(),
    );
    origin.route("/files/hello.bin", 200, body.clone());

    let socks = Socks5Server::start(Some(("nodestone", "s3cret")));
    let temp = TempRoot::new("socks5-auth");
    let downloads = temp.downloads();
    let mut options = test_options();
    options.proxy = explicit_proxy(format!(
        "socks5://nodestone:s3cret@127.0.0.1:{}",
        socks.port()
    ));
    let client = Client::open(Config {
        providers: vec![provider(&origin_base, "socks5", public_key)],
        cache_dir: temp.cache(),
        download_dir: downloads.clone(),
        options,
    })
    .unwrap();

    assert_eq!(
        client.refresh_manifest().unwrap(),
        1,
        "{:?}",
        client.diagnostics_snapshot()
    );
    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: nsfid.clone(),
                target_path: Some("proxied/hello.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    let files: Vec<_> = outcome.files().collect();
    assert!(
        Path::new(&files[0].local_path).ends_with(Path::new("proxied").join("hello.bin")),
        "unexpected local path: {}",
        files[0].local_path
    );
    assert_eq!(
        fs::read(downloads.join("proxied").join("hello.bin")).unwrap(),
        body
    );
    assert!(
        origin
            .recorded()
            .iter()
            .any(|request| request.path == "/files/hello.bin"),
        "origin did not serve the proxied file: {:?}",
        origin.recorded()
    );

    let state = socks.snapshot();
    assert!(
        state.greetings.len() >= 3,
        "expected a SOCKS5 greeting per origin connection: {state:?}"
    );
    assert!(
        state
            .greetings
            .iter()
            .all(|methods| methods.contains(&0x02)),
        "every greeting must offer username/password auth: {:?}",
        state.greetings
    );
    assert!(
        state.auth_successes >= 1,
        "expected at least one accepted SOCKS5 authentication: {state:?}"
    );
    assert_eq!(state.auth_failures, 0, "{state:?}");
    assert!(
        !state.auth_attempts.is_empty()
            && state
                .auth_attempts
                .iter()
                .all(|(user, pass)| user == "nodestone" && pass == "s3cret"),
        "unexpected credentials on the wire: {:?}",
        state.auth_attempts
    );
    assert!(
        state.connects.len() >= 3,
        "expected CONNECT for manifest, signature, and file: {state:?}"
    );
    assert!(
        state.connects.iter().all(|connect| connect.atyp == 1
            && connect.target == "127.0.0.1"
            && connect.port == origin_port),
        "socks5 must resolve the IP literal locally and connect to the origin: {:?}",
        state.connects
    );
    assert!(
        files_with_suffix(&downloads, ".part").is_empty(),
        "partial files left behind: {:?}",
        files_with_suffix(&downloads, ".part")
    );
}

#[test]
fn socks5_auth_failures_surface_as_source_unreachable() {
    let origin = TestServer::start();
    let origin_base = origin.base();
    origin.route("/plain", 200, b"plain-ok".to_vec());
    let target = format!("{origin_base}/plain");

    // Wrong password at the HTTP layer.
    let socks = Socks5Server::start(Some(("nodestone", "s3cret")));
    let http = http_with_proxy(format!(
        "socks5://nodestone:wrong@127.0.0.1:{}",
        socks.port()
    ));
    let error = http
        .get(&target, 1024, &CancelHandle::new())
        .expect_err("wrong SOCKS5 credentials must fail");
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error:?}");
    assert_eq!(error.phase, ErrorPhase::Http, "{error:?}");
    let lower = error.to_string().to_lowercase();
    assert!(
        lower.contains("failed") && lower.contains("/plain"),
        "unexpected error message: {error}"
    );
    let state = socks.snapshot();
    assert!(
        !state.auth_attempts.is_empty()
            && state
                .auth_attempts
                .iter()
                .all(|(user, pass)| user == "nodestone" && pass == "wrong"),
        "unexpected credentials on the wire: {:?}",
        state.auth_attempts
    );
    assert_eq!(state.auth_successes, 0, "{state:?}");
    assert!(state.auth_failures >= 1, "{state:?}");
    assert!(
        state.connects.is_empty(),
        "no CONNECT may follow a rejected authentication: {state:?}"
    );
    assert!(
        origin.recorded().is_empty(),
        "origin must not receive traffic after SOCKS5 auth failure: {:?}",
        origin.recorded()
    );

    // Wrong password through the Client manifest refresh.
    let temp = TempRoot::new("socks5-client-fail");
    let (manifest, signature, public_key) =
        manifest_document("socksfail", &[], direct_entries(vec![]));
    origin.route("/v012/socksfail/latest.json", 200, manifest);
    origin.route(
        "/v012/socksfail/latest.json.1.minisig",
        200,
        signature.into_bytes(),
    );
    let proxy = Socks5Server::start(Some(("nodestone", "s3cret")));
    let mut options = test_options();
    options.proxy = explicit_proxy(format!(
        "socks5://nodestone:wrong@127.0.0.1:{}",
        proxy.port()
    ));
    let client = Client::open(Config {
        providers: vec![provider(&origin_base, "socksfail", public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    let error = client
        .refresh_manifest()
        .expect_err("manifest refresh with wrong SOCKS5 credentials must fail");
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error:?}");
    let lower = error.to_string().to_lowercase();
    assert!(
        lower.contains("manifest source unreachable"),
        "unexpected manifest error: {error}"
    );
    let state = proxy.snapshot();
    assert!(state.auth_failures >= 1, "{state:?}");
    assert!(state.connects.is_empty(), "{state:?}");
    assert!(origin.recorded().is_empty());

    // No credentials offered to a proxy that requires authentication.
    let auth_required = Socks5Server::start(Some(("nodestone", "s3cret")));
    let http = http_with_proxy(format!("socks5://127.0.0.1:{}", auth_required.port()));
    let error = http
        .get(&target, 1024, &CancelHandle::new())
        .expect_err("missing SOCKS5 credentials must fail");
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error:?}");
    let state = auth_required.snapshot();
    assert_eq!(state.auth_successes, 0, "{state:?}");
    assert!(
        state.connects.is_empty(),
        "no CONNECT may happen without authentication: {state:?}"
    );
    assert!(origin.recorded().is_empty());

    // No-auth proxy accepts the same request, proving the target itself works.
    let open_socks = Socks5Server::start(None);
    let http = http_with_proxy(format!("socks5://127.0.0.1:{}", open_socks.port()));
    let body = http.get(&target, 1024, &CancelHandle::new()).unwrap();
    assert_eq!(body, b"plain-ok");
    let state = open_socks.snapshot();
    assert_eq!(state.connects.len(), 1, "{state:?}");
    assert_eq!(
        state.connects[0],
        SocksConnect {
            atyp: 1,
            target: "127.0.0.1".to_string(),
            port: origin.port(),
        }
    );
    assert!(state.auth_attempts.is_empty(), "{state:?}");
    assert_eq!(state.auth_successes, 0, "{state:?}");
}

#[test]
fn socks5_resolves_hostnames_locally_while_socks5h_delegates_dns_to_the_proxy() {
    let origin = TestServer::start();
    origin.route("/plain", 200, b"dns-ok".to_vec());
    let origin_port = origin.port();
    let url = format!("http://localhost:{origin_port}/plain");

    // `socks5://` resolves hostnames on the client side and sends an IP literal
    // in CONNECT. Whichever loopback address local DNS returns, the fake proxy
    // forwards it to the IPv4 origin.
    let local = Socks5Server::start(None);
    let http = http_with_proxy(format!("socks5://127.0.0.1:{}", local.port()));
    assert_eq!(
        http.get(&url, 1024, &CancelHandle::new()).unwrap(),
        b"dns-ok"
    );
    let state = local.snapshot();
    assert_eq!(state.connects.len(), 1, "{state:?}");
    let connect = &state.connects[0];
    assert_ne!(
        connect.atyp, 3,
        "socks5 must resolve the hostname locally instead of sending DOMAINNAME: {connect:?}"
    );
    assert_eq!(connect.port, origin_port);
    assert!(
        connect.target == "127.0.0.1" || connect.target == "::1",
        "unexpected locally resolved loopback target: {connect:?}"
    );

    // `socks5h://` delegates resolution to the proxy and sends DOMAINNAME.
    let remote = Socks5Server::start(None);
    let http = http_with_proxy(format!("socks5h://127.0.0.1:{}", remote.port()));
    assert_eq!(
        http.get(&url, 1024, &CancelHandle::new()).unwrap(),
        b"dns-ok"
    );
    let state = remote.snapshot();
    assert_eq!(state.connects.len(), 1, "{state:?}");
    assert_eq!(
        state.connects[0],
        SocksConnect {
            atyp: 3,
            target: "localhost".to_string(),
            port: origin_port,
        }
    );
}

// ---------------------------------------------------------------------------
// Unicode and long paths
// ---------------------------------------------------------------------------

#[test]
fn unicode_cache_and_download_paths_round_trip() {
    let origin = TestServer::start();
    let origin_base = origin.base();
    let payload = "Unicode 内容: 你好，世界 🚀\n".as_bytes().to_vec();
    let hash = sha256_hex(&payload);
    let direct = direct_entries(vec![(
        hash.clone(),
        json!({
            "size": payload.len(),
            "delivery": { "integrated": { "payload": base64_encode(&payload) } }
        }),
    )]);
    let (manifest, signature, public_key) = manifest_document("unicode", &[], direct);
    origin.route("/v012/unicode/latest.json", 200, manifest);
    origin.route(
        "/v012/unicode/latest.json.1.minisig",
        200,
        signature.into_bytes(),
    );

    let temp = TempRoot::new("unicode-paths");
    let cache_dir = temp.path().join("缓存-📦-目录");
    let download_dir = temp.path().join("下载-🦀-中文");
    let client = Client::open(Config {
        providers: vec![provider(&origin_base, "unicode", public_key)],
        cache_dir: cache_dir.clone(),
        download_dir: download_dir.clone(),
        options: test_options(),
    })
    .unwrap();
    assert_eq!(client.download_dir(), download_dir.as_path());
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let relative = Path::new("中文").join("子目录").join("文件-🚀.txt");
    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: format!("sha256:{hash}"),
                target_path: Some(relative.to_string_lossy().into_owned()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "{outcome:?}");
    let files: Vec<_> = outcome.files().collect();
    assert_eq!(
        PathBuf::from(&files[0].local_path),
        download_dir.join(&relative)
    );
    let on_disk = download_dir.join(&relative);
    assert!(on_disk.is_file(), "missing {}", on_disk.display());
    assert_eq!(fs::read(&on_disk).unwrap(), payload);
    assert!(
        cache_dir.is_dir(),
        "cache dir was not created at {}",
        cache_dir.display()
    );
    assert!(
        client.cache_size().unwrap() > 0,
        "cache state should be non-empty after a manifest refresh"
    );
    assert!(
        files_with_suffix(&download_dir, ".part").is_empty(),
        "partial files left behind: {:?}",
        files_with_suffix(&download_dir, ".part")
    );

    drop(client);
    fs::remove_dir_all(&download_dir).unwrap();
    fs::remove_dir_all(&cache_dir).unwrap();
    assert!(!download_dir.exists());
    assert!(!cache_dir.exists());
}

#[test]
fn seeds_a_torrent_from_a_unicode_content_path() {
    let temp = TempRoot::new("unicode-seed");
    let seed_root = temp.path().join("种子-中文-🌱");
    write_seed_content(&seed_root);
    let torrent_path = temp.path().join("种子-夹具-📦.torrent");
    fs::write(&torrent_path, TORRENT).unwrap();

    let cache_dir = temp.path().join("缓存-📦-中文");
    let download_dir = temp.path().join("下载-🦀-中文");
    let client = Client::open(Config {
        providers: vec![provider(
            "http://127.0.0.1:1",
            "fixture",
            FIXTURE_KEY.to_string(),
        )],
        cache_dir: cache_dir.clone(),
        download_dir: download_dir.clone(),
        options: test_options(),
    })
    .unwrap();

    let hash = client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(seed_root.to_str().unwrap()),
        )
        .unwrap();
    assert_eq!(hash, TORRENT_HASH);
    assert!(
        wait_for(
            || client
                .seed_state(TORRENT_HASH)
                .map(|state| state == SeedState::Finished)
                .unwrap_or(false),
            Duration::from_secs(15),
        ),
        "seeding did not finish: {:?}",
        client.seed_status()
    );
    let statuses = client.seed_status().unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].torrenthash, TORRENT_HASH);
    assert_eq!(statuses[0].total_size, 65);

    let frames = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    client
        .service_seed(
            TORRENT_HASH,
            Some(&mut move |progress| captured.lock().unwrap().push(progress)),
            Some(CancelHandle::new()),
        )
        .unwrap();
    {
        let frames = frames.lock().unwrap();
        assert!(!frames.is_empty());
        assert_eq!(frames.last().unwrap().scope, ProgressScope::Seed);
        assert!(frames.last().unwrap().terminal);
    }
    client.stop_seed(TORRENT_HASH).unwrap();
    assert!(client.seed_status().unwrap().is_empty());

    drop(client);
    fs::remove_dir_all(&cache_dir).unwrap();
    if download_dir.exists() {
        fs::remove_dir_all(&download_dir).unwrap();
    }
    assert!(!cache_dir.exists());
}

#[cfg(windows)]
#[test]
fn windows_long_paths_round_trip_unicode_download_and_cache_state() {
    let origin = TestServer::start();
    let origin_base = origin.base();
    let integrated_payload = b"long-path integrated payload\n".to_vec();
    let url_payload = b"long-path url payload\n".to_vec();
    let integrated_hash = sha256_hex(&integrated_payload);
    let url_hash = sha256_hex(&url_payload);
    let file_url = format!("{origin_base}/files/long.bin");
    let nsfid = nsfid_from_url(&file_url).unwrap();
    let direct = direct_entries(vec![
        (
            integrated_hash.clone(),
            json!({
                "size": integrated_payload.len(),
                "delivery": { "integrated": { "payload": base64_encode(&integrated_payload) } }
            }),
        ),
        (
            url_hash.clone(),
            json!({
                "size": url_payload.len(),
                "delivery": { "url": [file_url] }
            }),
        ),
    ]);
    let (manifest, signature, public_key) =
        manifest_document("longpath", &[(&nsfid, &url_hash)], direct);
    origin.route("/v012/longpath/latest.json", 200, manifest);
    origin.route(
        "/v012/longpath/latest.json.1.minisig",
        200,
        signature.into_bytes(),
    );
    origin.route("/files/long.bin", 200, url_payload.clone());

    let temp = TempRoot::new("win-long");
    let mut long_root = temp.path().to_path_buf();
    for index in 0..8 {
        long_root.push(format!("long-path-segment-{index:02}-abcdefghij"));
    }
    let root_len = long_root.to_string_lossy().chars().count();
    assert!(
        root_len > 260,
        "test setup must exceed MAX_PATH, got {root_len} chars: {}",
        long_root.display()
    );
    let cache_dir = long_root.join("缓存-cache");
    let download_dir = long_root.join("下载-download");

    let client = Client::open(Config {
        providers: vec![provider(&origin_base, "longpath", public_key)],
        cache_dir: cache_dir.clone(),
        download_dir: download_dir.clone(),
        options: test_options(),
    })
    .unwrap_or_else(|error| {
        panic!("Client::open with a >260 character cache path failed: {error}")
    });
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let url_relative = Path::new("子目录").join(format!("网络-长路径-{}.bin", "x".repeat(40)));
    let integrated_relative = Path::new("子目录").join("长路径文件-📁.txt");
    let outcome = client
        .download_files(
            &[
                FileRequest {
                    nsfid_or_url: format!("sha256:{integrated_hash}"),
                    target_path: Some(integrated_relative.to_string_lossy().into_owned()),
                },
                FileRequest {
                    nsfid_or_url: nsfid.clone(),
                    target_path: Some(url_relative.to_string_lossy().into_owned()),
                },
            ],
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("download to a >260 character target failed: {error}"));
    assert_eq!(outcome.ok_count(), 2, "{outcome:?}");
    assert_eq!(
        fs::read(download_dir.join(&integrated_relative))
            .unwrap_or_else(|error| panic!("integrated target is unreadable: {error}")),
        integrated_payload
    );
    assert_eq!(
        fs::read(download_dir.join(&url_relative))
            .unwrap_or_else(|error| panic!("URL target is unreadable: {error}")),
        url_payload
    );
    assert!(
        files_with_suffix(&download_dir, ".part").is_empty(),
        "partial files left behind: {:?}",
        files_with_suffix(&download_dir, ".part")
    );

    drop(client);
    remove_tree(&download_dir);
    remove_tree(&cache_dir);
    assert!(
        !verbatim_path(&download_dir).exists(),
        "long download directory was not cleaned up"
    );
    assert!(
        !verbatim_path(&cache_dir).exists(),
        "long cache directory was not cleaned up"
    );
}
