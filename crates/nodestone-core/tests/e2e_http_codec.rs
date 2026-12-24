//! HTTP content-coding, write/partial-file cleanup, and transfer-shape tests.
//!
//! Every test is offline: a scripted loopback HTTP server and local temporary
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
use serde_json::json;
use sha2::Sha256;

use nodestone_core::config::{Config, Options, Provider, ProxyConfig, ProxyMode};
use nodestone_core::error::ErrorCode;
use nodestone_core::http::{DownloadSpec, HttpClient, HttpSettings};
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{BatchItem, DeliveryKind, FileRequest};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client, ErrorPhase};

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let root = base.join(format!(
            "nodestone-codec-{name}-{}-{}",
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

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct Route {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    path: String,
    headers: HashMap<String, String>,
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
                thread::spawn(move || handle_connection(stream, routes, requests));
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

    fn route(&self, path: &str, status: u16, body: Vec<u8>) {
        self.route_with_headers(path, status, &[], body);
    }

    fn route_with_headers(&self, path: &str, status: u16, headers: &[(&str, &str)], body: Vec<u8>) {
        self.routes.lock().unwrap().insert(
            path.to_string(),
            Route {
                status,
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                body,
            },
        );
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

fn handle_connection(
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
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    requests.lock().unwrap().push(RecordedRequest {
        path: path.clone(),
        headers,
    });
    let route = routes.lock().unwrap().get(&path).cloned().unwrap_or(Route {
        status: 404,
        headers: Vec::new(),
        body: b"not found".to_vec(),
    });
    let reason = match route.status {
        200 => "OK",
        404 => "Not Found",
        _ => "Error",
    };
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", route.status);
    for (name, value) in &route.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
        route.body.len()
    ));
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&route.body);
    let _ = stream.flush();
}

fn test_http_client() -> HttpClient {
    HttpClient::with_settings(HttpSettings {
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            ..ProxyConfig::default()
        },
        request_timeout: Some(Duration::from_secs(5)),
        ..HttpSettings::default()
    })
    .unwrap()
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

/// Minimal gzip stream made of stored (uncompressed) deflate blocks. Standard
/// decoders accept stored blocks; this keeps the tests dependency-free.
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0xff];
    out.extend_from_slice(&deflate_stored(data, true));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// zlib-wrapped deflate stream (the RFC 1950 form used by HTTP `deflate`).
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.extend_from_slice(&deflate_stored(data, true));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// Raw deflate stream (RFC 1951) without a zlib wrapper.
fn raw_deflate_stored(data: &[u8]) -> Vec<u8> {
    deflate_stored(data, true)
}

fn deflate_stored(data: &[u8], final_block: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if data.is_empty() {
        out.push(if final_block { 0x01 } else { 0x00 });
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
        return out;
    }
    let chunks: Vec<&[u8]> = data.chunks(0xffff).collect();
    for (index, chunk) in chunks.iter().enumerate() {
        let last = final_block && index + 1 == chunks.len();
        out.push(if last { 0x01 } else { 0x00 });
        let length = chunk.len() as u16;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for byte in data {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

struct BitWriter {
    bytes: Vec<u8>,
    bit: u8,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter {
            bytes: Vec::new(),
            bit: 0,
        }
    }

    fn push_bit(&mut self, bit: u8) {
        if self.bit == 0 {
            self.bytes.push(0);
        }
        if bit & 1 != 0 {
            *self.bytes.last_mut().unwrap() |= 1 << self.bit;
        }
        self.bit = (self.bit + 1) % 8;
    }

    fn lsb(&mut self, value: u32, count: u8) {
        for index in 0..count {
            self.push_bit(((value >> index) & 1) as u8);
        }
    }

    fn msb(&mut self, code: u32, count: u8) {
        for index in (0..count).rev() {
            self.push_bit(((code >> index) & 1) as u8);
        }
    }

    fn finish(self) -> Vec<u8> {
        // A partially filled byte was already appended by push_bit; the
        // remaining high bits stay zero.
        self.bytes
    }
}

/// Raw fixed-Huffman DEFLATE of `1 + 258 * backrefs` copies of `byte`: one
/// literal followed by maximum-length back-references at distance one. This
/// yields a genuinely compressed stream (wire size far below decoded size),
/// which the stored-block helpers above cannot produce.
fn deflate_repeat_fixed(byte: u8, backrefs: usize) -> Vec<u8> {
    assert!(byte <= 143, "fixed-Huffman literal helper supports 0..=143");
    let mut writer = BitWriter::new();
    writer.lsb(1, 1); // BFINAL
    writer.lsb(1, 2); // BTYPE = 01 (fixed Huffman)
    writer.msb(0x30 + u32::from(byte), 8);
    for _ in 0..backrefs {
        writer.msb(0xC5, 8); // length code 285 = 258 bytes, no extra bits
        writer.msb(0, 5); // distance code 0 = distance 1
    }
    writer.msb(0, 7); // end of block (symbol 256)
    writer.finish()
}

fn repeat_payload(byte: u8, backrefs: usize) -> Vec<u8> {
    vec![byte; 1 + 258 * backrefs]
}

fn gzip_repeat(byte: u8, backrefs: usize) -> Vec<u8> {
    let payload = repeat_payload(byte, backrefs);
    let mut out = vec![0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0xff];
    out.extend_from_slice(&deflate_repeat_fixed(byte, backrefs));
    out.extend_from_slice(&crc32(&payload).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out
}

fn zlib_repeat(byte: u8, backrefs: usize) -> Vec<u8> {
    let payload = repeat_payload(byte, backrefs);
    let mut out = vec![0x78, 0x01];
    out.extend_from_slice(&deflate_repeat_fixed(byte, backrefs));
    out.extend_from_slice(&adler32(&payload).to_be_bytes());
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

struct ManifestFixture {
    body: Vec<u8>,
    signature: String,
    public_key: String,
    direct_url: String,
    direct_payload: Vec<u8>,
    torrent_url: String,
}

fn manifest_fixture(base: &str, namespace: &str) -> ManifestFixture {
    let direct_url = format!("{base}/files/world.bin");
    let direct_payload = b"gzip-encoded world payload\n".to_vec();
    let direct_hash = sha256_hex(&direct_payload);
    let nsfid = nsfid_from_url(&direct_url).unwrap();
    let torrent_url = format!("{base}/fixtures/seeding-fixture.torrent");
    let manifest = json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": { nsfid: direct_hash } },
        "assets": {
            "torrents": {
                TORRENT_HASH: { "delivery": { "url": [torrent_url] } }
            },
            "direct_file": {
                direct_hash.clone(): {
                    "size": direct_payload.len(),
                    "delivery": { "url": [direct_url] }
                }
            }
        }
    });
    let body = serde_json::to_vec(&manifest).unwrap();
    let (signature, public_key) = sign_manifest(&body, namespace);
    ManifestFixture {
        body,
        signature,
        public_key,
        direct_url,
        direct_payload,
        torrent_url,
    }
}

fn install_manifest(
    server: &TestServer,
    base: &str,
    namespace: &str,
    encoding: Option<&str>,
) -> ManifestFixture {
    let fixture = manifest_fixture(base, namespace);
    let manifest_path = format!("/v012/{namespace}/latest.json");
    let signature_path = format!("/v012/{namespace}/latest.json.1.minisig");
    let encoded_body = match encoding {
        Some("gzip") => gzip_stored(&fixture.body),
        Some("deflate-zlib") => zlib_stored(&fixture.body),
        Some("deflate-raw") => raw_deflate_stored(&fixture.body),
        None => fixture.body.clone(),
        Some(other) => panic!("unknown encoding {other}"),
    };
    let header_value = match encoding {
        Some("gzip") => Some("gzip"),
        Some("deflate-zlib") | Some("deflate-raw") => Some("deflate"),
        None => None,
        Some(other) => panic!("unknown encoding {other}"),
    };
    match header_value {
        Some(value) => server.route_with_headers(
            &manifest_path,
            200,
            &[("Content-Encoding", value)],
            encoded_body,
        ),
        None => server.route(&manifest_path, 200, encoded_body),
    }
    server.route(&signature_path, 200, fixture.signature.clone().into_bytes());
    fixture
}

fn client_for(temp: &TempRoot, base: &str, namespace: &str, public_key: String) -> Client {
    Client::open(Config {
        providers: vec![provider(base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: test_options(),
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
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
            } else if child
                .file_name()
                .map(|name| name.to_string_lossy().ends_with(suffix))
                .unwrap_or(false)
            {
                found.push(child);
            }
        }
    }
    found
}

fn assert_no_partials(roots: &[&Path]) {
    for root in roots {
        let leftovers = files_with_suffix(root, ".part");
        assert!(
            leftovers.is_empty(),
            "leftover partial files under {}: {:?}",
            root.display(),
            leftovers
        );
    }
}

#[test]
fn http_client_decodes_gzip_and_deflate_and_rejects_damaged_streams() {
    let payload_gzip = b"gzip payload: the quick brown fox\n";
    let payload_zlib = b"zlib deflate payload: jumps over the lazy dog\n";
    let payload_raw = b"raw deflate payload: 0123456789\n";
    let server = TestServer::start();
    let base = server.base();

    server.route_with_headers(
        "/gzip",
        200,
        &[("Content-Encoding", "gzip")],
        gzip_stored(payload_gzip),
    );
    server.route_with_headers(
        "/deflate-zlib",
        200,
        &[("Content-Encoding", "deflate")],
        zlib_stored(payload_zlib),
    );
    server.route_with_headers(
        "/deflate-raw",
        200,
        &[("Content-Encoding", "deflate")],
        raw_deflate_stored(payload_raw),
    );

    let mut bad_gzip = gzip_stored(payload_gzip);
    let crc_at = bad_gzip.len() - 8;
    bad_gzip[crc_at] ^= 0xff;
    server.route_with_headers(
        "/gzip-bad-crc",
        200,
        &[("Content-Encoding", "gzip")],
        bad_gzip,
    );

    let mut truncated_gzip = gzip_stored(payload_gzip);
    truncated_gzip.truncate(truncated_gzip.len() - 6);
    server.route_with_headers(
        "/gzip-truncated",
        200,
        &[("Content-Encoding", "gzip")],
        truncated_gzip,
    );

    let mut bad_zlib = zlib_stored(payload_zlib);
    let last = bad_zlib.len() - 1;
    bad_zlib[last] ^= 0xff;
    server.route_with_headers(
        "/deflate-bad-adler",
        200,
        &[("Content-Encoding", "deflate")],
        bad_zlib,
    );

    let mut truncated_zlib = zlib_stored(payload_zlib);
    truncated_zlib.truncate(truncated_zlib.len() - 3);
    server.route_with_headers(
        "/deflate-truncated",
        200,
        &[("Content-Encoding", "deflate")],
        truncated_zlib,
    );

    let mut gzip_trailing = gzip_stored(payload_gzip);
    gzip_trailing.extend_from_slice(b"trailing garbage");
    server.route_with_headers(
        "/gzip-trailing",
        200,
        &[("Content-Encoding", "gzip")],
        gzip_trailing,
    );

    let mut zlib_trailing = zlib_stored(payload_zlib);
    zlib_trailing.extend_from_slice(b"x");
    server.route_with_headers(
        "/deflate-trailing",
        200,
        &[("Content-Encoding", "deflate")],
        zlib_trailing,
    );

    server.route_with_headers(
        "/gzip-404",
        404,
        &[("Content-Encoding", "gzip")],
        gzip_stored(b"missing"),
    );
    server.route("/plain", 200, b"plain body".to_vec());

    let http = test_http_client();
    let cancel = CancelHandle::new();

    assert_eq!(
        http.get(&format!("{base}/gzip"), 4096, &cancel).unwrap(),
        payload_gzip
    );
    assert_eq!(
        http.get(&format!("{base}/deflate-zlib"), 4096, &cancel)
            .unwrap(),
        payload_zlib
    );
    assert_eq!(
        http.get(&format!("{base}/deflate-raw"), 4096, &cancel)
            .unwrap(),
        payload_raw
    );
    assert_eq!(
        http.get(&format!("{base}/plain"), 4096, &cancel).unwrap(),
        b"plain body"
    );

    for (path, needle) in [
        ("/gzip-bad-crc", "checksum"),
        ("/gzip-truncated", "ended before the stream"),
        ("/deflate-bad-adler", "deflate"),
        ("/deflate-truncated", "deflate"),
        ("/gzip-trailing", "bytes after the end"),
        ("/deflate-trailing", "bytes after the end"),
    ] {
        let error = http
            .get(&format!("{base}{path}"), 4096, &cancel)
            .unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::SourceUnreachable,
            "{path} should fail as a damaged stream, not a cancellation: {error}"
        );
        assert_eq!(error.phase, ErrorPhase::Http, "{path}: {error}");
        assert!(
            error.message.contains(needle),
            "{path} error should mention {needle:?}: {error}"
        );
    }

    // Non-2xx responses never run body decoding; the status is preserved and
    // the compressed error page is not exposed as a decoded body.
    let response = http
        .get_response(&format!("{base}/gzip-404"), 4096, &cancel)
        .unwrap();
    assert_eq!(response.status, 404);
    assert!(response.body.is_empty());
    let error = http
        .get(&format!("{base}/gzip-404"), 4096, &cancel)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert!(
        error.message.contains("HTTP 404"),
        "unexpected message: {error}"
    );

    let requests = server.recorded();
    assert!(!requests.is_empty());
    for request in &requests {
        let accept = request
            .headers
            .get("accept-encoding")
            .unwrap_or_else(|| panic!("request to {} had no Accept-Encoding header", request.path));
        let tokens: Vec<&str> = accept
            .split(',')
            .map(|token| token.trim().split(';').next().unwrap_or("").trim())
            .filter(|token| !token.is_empty())
            .collect();
        assert!(
            tokens.contains(&"gzip"),
            "Accept-Encoding {:?} for {} does not offer gzip",
            accept,
            request.path
        );
        assert!(
            tokens.contains(&"deflate"),
            "Accept-Encoding {:?} for {} does not offer deflate",
            accept,
            request.path
        );
    }
}

#[test]
fn download_spec_size_and_hash_apply_to_decoded_bytes() {
    let server = TestServer::start();
    let base = server.base();
    let payload = b"decoded payload for size and hash checks\n";
    let compressed = gzip_stored(payload);
    server.route_with_headers(
        "/file-gzip",
        200,
        &[("Content-Encoding", "gzip")],
        compressed.clone(),
    );

    let temp = TempRoot::new("spec-decoded");
    let http = test_http_client();
    let cancel = CancelHandle::new();

    // exact_size and sha256 describe the decoded representation.
    let destination = temp.path().join("decoded.bin");
    let written = http
        .download_to_file(
            &format!("{base}/file-gzip"),
            &destination,
            &DownloadSpec {
                max_bytes: None,
                exact_size: Some(payload.len() as u64),
                sha256: Some(sha256_hex(payload)),
            },
            &cancel,
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, payload.len() as u64);
    assert_eq!(fs::read(&destination).unwrap(), payload);

    // The wire (compressed) length must not satisfy exact_size.
    let wire_sized = temp.path().join("wire-sized.bin");
    let error = http
        .download_to_file(
            &format!("{base}/file-gzip"),
            &wire_sized,
            &DownloadSpec {
                max_bytes: None,
                exact_size: Some(compressed.len() as u64),
                sha256: None,
            },
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure);
    assert!(
        !wire_sized.exists(),
        "failed exact_size check left the destination"
    );
    assert_no_partials(&[temp.path()]);

    // A sha256 of the compressed wire bytes must not verify the decoded file.
    let wire_hashed = temp.path().join("wire-hashed.bin");
    let error = http
        .download_to_file(
            &format!("{base}/file-gzip"),
            &wire_hashed,
            &DownloadSpec {
                max_bytes: None,
                exact_size: None,
                sha256: Some(sha256_hex(&compressed)),
            },
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure);
    assert!(!wire_hashed.exists());
    assert_no_partials(&[temp.path()]);
}

#[test]
fn gzip_encoded_manifest_torrent_and_direct_file_are_decoded_and_verified() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let fixture = install_manifest(&server, &base, namespace, Some("gzip"));
    server.route_with_headers(
        &fixture.torrent_url[base.len()..],
        200,
        &[("Content-Encoding", "gzip")],
        gzip_stored(TORRENT),
    );
    server.route_with_headers(
        &fixture.direct_url[base.len()..],
        200,
        &[("Content-Encoding", "gzip")],
        gzip_stored(&fixture.direct_payload),
    );

    let temp = TempRoot::new("gzip-e2e");
    let client = client_for(&temp, &base, namespace, fixture.public_key.clone());
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let torrent = client.get_torrent(TORRENT_HASH).unwrap();
    assert_eq!(torrent.meta.torrenthash, TORRENT_HASH);
    assert_eq!(torrent.meta.delivery_kind, DeliveryKind::Url);
    // The parser materialises padding files for the fixture's gaps, so the
    // raw file count includes pads; the two real payload files are the ones
    // the seeding tests care about.
    assert_eq!(torrent.meta.real_file_count, 2);
    assert!(torrent.meta.file_count >= 2);
    assert_eq!(
        torrent.meta.real_files().map(|file| file.size).sum::<i64>(),
        65
    );
    assert!(torrent.meta.total_size >= 65);
    assert!(!torrent.meta.from_cache);
    assert_eq!(
        fs::read(&torrent.meta.torrent_file).unwrap(),
        TORRENT,
        "cached torrent bytes should be the decoded original torrent"
    );
    let cached = client.get_torrent(TORRENT_HASH).unwrap();
    assert!(cached.meta.from_cache);
    assert_eq!(cached.meta.torrent_file, torrent.meta.torrent_file);

    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: fixture.direct_url.clone(),
                target_path: Some("gzip/world.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "results: {:?}", outcome.results);
    let BatchItem::File(file) = &outcome.results[0] else {
        panic!("expected direct file success, got {:?}", outcome.results[0]);
    };
    assert_eq!(
        PathBuf::from(&file.local_path),
        temp.downloads().join("gzip").join("world.bin")
    );
    assert_eq!(fs::read(&file.local_path).unwrap(), fixture.direct_payload);
    assert_no_partials(&[temp.path()]);

    let requests = server.recorded();
    assert!(
        requests
            .iter()
            .any(|request| request.path == format!("/v012/{namespace}/latest.json")),
        "manifest request missing: {:?}",
        requests.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    for request in &requests {
        let accept = request
            .headers
            .get("accept-encoding")
            .map(String::as_str)
            .unwrap_or("");
        assert!(
            accept.contains("gzip") && accept.contains("deflate"),
            "Accept-Encoding {:?} for {} should offer gzip, deflate",
            accept,
            request.path
        );
    }
}

#[test]
fn deflate_zlib_encoded_manifest_torrent_and_direct_file_are_decoded() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let fixture = install_manifest(&server, &base, namespace, Some("deflate-zlib"));
    server.route_with_headers(
        &fixture.torrent_url[base.len()..],
        200,
        &[("Content-Encoding", "deflate")],
        zlib_stored(TORRENT),
    );
    server.route_with_headers(
        &fixture.direct_url[base.len()..],
        200,
        &[("Content-Encoding", "deflate")],
        zlib_stored(&fixture.direct_payload),
    );

    let temp = TempRoot::new("deflate-e2e");
    let client = client_for(&temp, &base, namespace, fixture.public_key.clone());
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let torrent = client.get_torrent(TORRENT_HASH).unwrap();
    assert_eq!(fs::read(&torrent.meta.torrent_file).unwrap(), TORRENT);

    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: fixture.direct_url.clone(),
                target_path: Some("deflate/world.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "results: {:?}", outcome.results);
    let BatchItem::File(file) = &outcome.results[0] else {
        panic!("expected direct file success, got {:?}", outcome.results[0]);
    };
    assert_eq!(fs::read(&file.local_path).unwrap(), fixture.direct_payload);
    assert_no_partials(&[temp.path()]);
}

#[test]
fn raw_deflate_encoded_direct_file_is_decoded() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let fixture = install_manifest(&server, &base, namespace, None);
    server.route_with_headers(
        &fixture.direct_url[base.len()..],
        200,
        &[("Content-Encoding", "deflate")],
        raw_deflate_stored(&fixture.direct_payload),
    );

    let temp = TempRoot::new("raw-deflate");
    let client = client_for(&temp, &base, namespace, fixture.public_key.clone());
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let outcome = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: fixture.direct_url.clone(),
                target_path: Some("raw/world.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.ok_count(), 1, "results: {:?}", outcome.results);
    let BatchItem::File(file) = &outcome.results[0] else {
        panic!("expected direct file success, got {:?}", outcome.results[0]);
    };
    assert_eq!(fs::read(&file.local_path).unwrap(), fixture.direct_payload);
}

#[test]
fn truncated_and_corrupt_compressed_manifest_bodies_fail_without_cached_state() {
    // Truncated gzip manifest.
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let fixture = manifest_fixture(&base, namespace);
    let (signature, public_key) = sign_manifest(&fixture.body, namespace);
    let mut truncated = gzip_stored(&fixture.body);
    truncated.truncate(truncated.len() - 6);
    server.route_with_headers(
        &format!("/v012/{namespace}/latest.json"),
        200,
        &[("Content-Encoding", "gzip")],
        truncated,
    );
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        signature.clone().into_bytes(),
    );
    let temp = TempRoot::new("bad-manifest-gzip");
    let client = client_for(&temp, &base, namespace, public_key.clone());
    let error = client.refresh_manifest().unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "error: {error}");
    assert_eq!(client.local_revision(), -1);
    // list_torrents() would refresh the still-broken manifest, so observe the
    // absence of cached state directly through the torrent store instead.
    let plan_error = client
        .plan_seed(TORRENT_HASH)
        .expect_err("a rejected manifest must not cache torrents");
    assert_eq!(plan_error.code, ErrorCode::NotFound, "{plan_error}");
    assert!(files_with_suffix(&temp.cache(), ".torrent").is_empty());
    assert_no_partials(&[temp.path()]);

    // Corrupt gzip trailer (CRC) manifest.
    let mut corrupt = gzip_stored(&fixture.body);
    let crc_at = corrupt.len() - 8;
    corrupt[crc_at] ^= 0xff;
    server.route_with_headers(
        &format!("/v012/{namespace}/latest.json"),
        200,
        &[("Content-Encoding", "gzip")],
        corrupt,
    );
    let error = client.refresh_manifest().unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "error: {error}");
    assert_eq!(client.local_revision(), -1);
    assert_no_partials(&[temp.path()]);

    // Truncated zlib deflate manifest.
    let mut truncated_zlib = zlib_stored(&fixture.body);
    truncated_zlib.truncate(truncated_zlib.len() - 4);
    server.route_with_headers(
        &format!("/v012/{namespace}/latest.json"),
        200,
        &[("Content-Encoding", "deflate")],
        truncated_zlib,
    );
    let error = client.refresh_manifest().unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "error: {error}");
    assert_eq!(client.local_revision(), -1);
    assert_no_partials(&[temp.path()]);
}

#[test]
fn corrupt_compressed_torrent_and_direct_file_fail_without_leaving_artifacts() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let fixture = install_manifest(&server, &base, namespace, None);

    // Torrent URL returns a gzip body with a bad CRC.
    let mut bad_torrent = gzip_stored(TORRENT);
    let crc_at = bad_torrent.len() - 8;
    bad_torrent[crc_at] ^= 0xff;
    server.route_with_headers(
        &fixture.torrent_url[base.len()..],
        200,
        &[("Content-Encoding", "gzip")],
        bad_torrent,
    );
    // Direct file URL returns a truncated gzip body.
    let mut bad_direct = gzip_stored(&fixture.direct_payload);
    bad_direct.truncate(bad_direct.len() - 5);
    server.route_with_headers(
        &fixture.direct_url[base.len()..],
        200,
        &[("Content-Encoding", "gzip")],
        bad_direct,
    );
    // Second direct file URL returns a zlib body with a corrupt adler32.
    let second_url = format!("{base}/files/second.bin");
    let second_payload = b"second direct payload\n".to_vec();
    let second_hash = sha256_hex(&second_payload);
    let second_nsfid = nsfid_from_url(&second_url).unwrap();
    let mut bad_zlib = zlib_stored(&second_payload);
    let last = bad_zlib.len() - 1;
    bad_zlib[last] ^= 0xff;
    server.route_with_headers(
        "/files/second.bin",
        200,
        &[("Content-Encoding", "deflate")],
        bad_zlib,
    );

    // Publish the second file in a second provider-free route by amending the
    // manifest: install a fresh manifest that includes both direct files.
    let mut manifest: serde_json::Value = serde_json::from_slice(&fixture.body).unwrap();
    manifest["nsci"]["raw_kv"][second_nsfid] = json!(second_hash.clone());
    manifest["assets"]["direct_file"][second_hash.clone()] = json!({
        "size": second_payload.len(),
        "delivery": { "url": [second_url] }
    });
    let body = serde_json::to_vec(&manifest).unwrap();
    let (signature, public_key) = sign_manifest(&body, namespace);
    server.route(&format!("/v012/{namespace}/latest.json"), 200, body);
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        signature.into_bytes(),
    );

    let temp = TempRoot::new("bad-compressed-payload");
    let mut options = test_options();
    options.fail_fast = Some(false);
    let client = Client::open(Config {
        providers: vec![provider(&base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let error = client.get_torrent(TORRENT_HASH).unwrap_err();
    assert_ne!(
        error.code,
        ErrorCode::Cancelled,
        "unexpected cancellation: {error}"
    );
    // list_torrents() reflects manifest declarations, not cached torrent
    // bytes, so check the store and cache directory directly.
    let plan_error = client
        .plan_seed(TORRENT_HASH)
        .expect_err("a failed compressed torrent must not be cached");
    assert_eq!(plan_error.code, ErrorCode::NotFound, "{plan_error}");
    assert!(
        files_with_suffix(&temp.cache(), ".torrent").is_empty(),
        "no torrent file should be written for a failed decode"
    );
    assert_no_partials(&[temp.path()]);

    let outcome = client
        .download_files(
            &[
                FileRequest {
                    nsfid_or_url: fixture.direct_url.clone(),
                    target_path: Some("bad/world.bin".to_string()),
                },
                FileRequest {
                    nsfid_or_url: second_url.clone(),
                    target_path: Some("bad/second.bin".to_string()),
                },
            ],
            None,
            None,
        )
        .unwrap();
    assert_eq!(outcome.failure_count(), 2, "results: {:?}", outcome.results);
    for item in &outcome.results {
        let BatchItem::Failure(failure) = item else {
            panic!("damaged compressed payload unexpectedly succeeded: {item:?}");
        };
        assert_ne!(failure.code, ErrorCode::Cancelled as i32);
    }
    assert!(!temp.downloads().join("bad").join("world.bin").exists());
    assert!(!temp.downloads().join("bad").join("second.bin").exists());
    assert_no_partials(&[temp.path()]);
}

#[test]
fn unknown_content_encodings_are_rejected() {
    let server = TestServer::start();
    let base = server.base();
    let payload = b"encoded payload".to_vec();
    server.route_with_headers("/br", 200, &[("Content-Encoding", "br")], payload.clone());
    server.route_with_headers(
        "/zstd",
        200,
        &[("Content-Encoding", "zstd")],
        payload.clone(),
    );
    server.route_with_headers(
        "/gzip-br",
        200,
        &[("Content-Encoding", "gzip, br")],
        gzip_stored(&payload),
    );
    server.route_with_headers(
        "/identity-gzip",
        200,
        &[("Content-Encoding", "identity, gzip")],
        gzip_stored(&payload),
    );
    server.route_with_headers(
        "/br-404",
        404,
        &[("Content-Encoding", "br")],
        b"missing".to_vec(),
    );

    let http = test_http_client();
    let cancel = CancelHandle::new();
    for (path, token) in [
        ("/br", "br-encoded"),
        ("/zstd", "zstd-encoded"),
        ("/gzip-br", "br-encoded"),
    ] {
        let error = http
            .get(&format!("{base}{path}"), 4096, &cancel)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::SourceUnreachable, "{path}: {error}");
        assert_eq!(error.phase, ErrorPhase::Http, "{path}: {error}");
        assert!(
            error.message.contains(token),
            "{path} error should name {token:?}: {error}"
        );
    }

    // `identity` is not a coding and the remaining token is still decoded.
    assert_eq!(
        http.get(&format!("{base}/identity-gzip"), 4096, &cancel)
            .unwrap(),
        payload
    );

    // Non-2xx responses short-circuit before any decoding is attempted.
    let response = http
        .get_response(&format!("{base}/br-404"), 4096, &cancel)
        .unwrap();
    assert_eq!(response.status, 404);
    assert!(response.body.is_empty());

    // Direct downloads reject unknown encodings and clean up their part file.
    let temp = TempRoot::new("unknown-encoding");
    let destination = temp.path().join("br.bin");
    let error = http
        .download_to_file(
            &format!("{base}/br"),
            &destination,
            &DownloadSpec {
                max_bytes: None,
                exact_size: None,
                sha256: None,
            },
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error}");
    assert!(
        error.message.contains("br-encoded"),
        "unexpected message: {error}"
    );
    assert!(!destination.exists());
    assert_no_partials(&[temp.path()]);

    // A manifest body with an unknown encoding fails refresh without leaving
    // cached state behind.
    let namespace = "brsandbox";
    let fixture = manifest_fixture(&base, namespace);
    server.route_with_headers(
        &format!("/v012/{namespace}/latest.json"),
        200,
        &[("Content-Encoding", "br")],
        gzip_stored(&fixture.body),
    );
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        fixture.signature.clone().into_bytes(),
    );
    let temp = TempRoot::new("unknown-encoding-manifest");
    let client = client_for(&temp, &base, namespace, fixture.public_key.clone());
    let error = client.refresh_manifest().unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error}");
    assert!(
        error.message.contains("br-encoded"),
        "unexpected manifest error: {error}"
    );
    assert_eq!(client.local_revision(), -1);
    assert_no_partials(&[temp.path()]);
}

#[test]
fn decompressed_size_limits_are_enforced() {
    let server = TestServer::start();
    let base = server.base();
    let backrefs = 4;
    let payload = repeat_payload(b'a', backrefs);
    assert_eq!(payload.len(), 1033);
    let gzip_body = gzip_repeat(b'a', backrefs);
    let zlib_body = zlib_repeat(b'a', backrefs);
    assert!(
        gzip_body.len() < 64,
        "helper gzip body should compress well: {} bytes",
        gzip_body.len()
    );
    assert!(
        zlib_body.len() < 64,
        "helper zlib body should compress well: {} bytes",
        zlib_body.len()
    );
    server.route_with_headers("/gzip-big", 200, &[("Content-Encoding", "gzip")], gzip_body);
    server.route_with_headers(
        "/deflate-big",
        200,
        &[("Content-Encoding", "deflate")],
        zlib_body,
    );

    let http = test_http_client();
    let cancel = CancelHandle::new();

    // Positive baseline: the decoded payload is what callers observe.
    assert_eq!(
        http.get(&format!("{base}/gzip-big"), payload.len() as u64, &cancel)
            .unwrap(),
        payload
    );
    assert_eq!(
        http.get(
            &format!("{base}/deflate-big"),
            payload.len() as u64,
            &cancel
        )
        .unwrap(),
        payload
    );

    // The per-request memory limit counts decoded bytes, not wire bytes.
    for url in [format!("{base}/gzip-big"), format!("{base}/deflate-big")] {
        let error = http.get(&url, 64, &cancel).unwrap_err();
        assert_eq!(error.code, ErrorCode::IntegrityFailure, "{url}: {error}");
        assert_eq!(error.phase, ErrorPhase::Http, "{url}: {error}");
        assert!(
            error
                .message
                .contains("decoded body is larger than the configured limit of 64 bytes"),
            "{url}: {error}"
        );
    }

    // The client-wide in-memory limit is applied the same way.
    let small = HttpClient::with_settings(HttpSettings {
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            ..ProxyConfig::default()
        },
        request_timeout: Some(Duration::from_secs(5)),
        max_body_bytes: 64,
        ..HttpSettings::default()
    })
    .unwrap();
    let error = small
        .get(&format!("{base}/gzip-big"), 4096, &cancel)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure, "{error}");
    assert!(
        error.message.contains("configured limit of 64 bytes"),
        "unexpected message: {error}"
    );

    // Download specs describe the decoded representation.
    let temp = TempRoot::new("decoded-limits");
    let spec_limited = temp.path().join("limited.bin");
    let error = http
        .download_to_file(
            &format!("{base}/gzip-big"),
            &spec_limited,
            &DownloadSpec {
                max_bytes: Some(64),
                exact_size: None,
                sha256: None,
            },
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Http, "{error}");
    assert!(
        error
            .message
            .contains("exceeded the allowed size of 64 bytes"),
        "unexpected message: {error}"
    );
    assert!(!spec_limited.exists());
    assert_no_partials(&[temp.path()]);

    let exact_too_small = temp.path().join("exact-small.bin");
    let error = http
        .download_to_file(
            &format!("{base}/gzip-big"),
            &exact_too_small,
            &DownloadSpec {
                max_bytes: None,
                exact_size: Some(1000),
                sha256: None,
            },
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure, "{error}");
    assert!(
        error
            .message
            .contains("exceeded the allowed size of 1000 bytes"),
        "unexpected message: {error}"
    );
    assert!(!exact_too_small.exists());
    assert_no_partials(&[temp.path()]);

    // The hard per-file limit also stops decoded output.
    let hard = HttpClient::with_settings(HttpSettings {
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            ..ProxyConfig::default()
        },
        request_timeout: Some(Duration::from_secs(5)),
        max_file_bytes: 512,
        ..HttpSettings::default()
    })
    .unwrap();
    let hard_target = temp.path().join("hard.bin");
    let error = hard
        .download_to_file(
            &format!("{base}/gzip-big"),
            &hard_target,
            &DownloadSpec {
                max_bytes: None,
                exact_size: None,
                sha256: None,
            },
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error}");
    assert!(
        error.message.contains("accepted maximum"),
        "unexpected message: {error}"
    );
    assert!(!hard_target.exists());
    assert_no_partials(&[temp.path()]);

    // An exact decoded size and hash succeed and rename the part into place.
    let good = temp.path().join("good.bin");
    let written = http
        .download_to_file(
            &format!("{base}/deflate-big"),
            &good,
            &DownloadSpec {
                max_bytes: None,
                exact_size: Some(payload.len() as u64),
                sha256: Some(sha256_hex(&payload)),
            },
            &cancel,
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, payload.len() as u64);
    assert_eq!(fs::read(&good).unwrap(), payload);
    assert_no_partials(&[temp.path()]);
}
