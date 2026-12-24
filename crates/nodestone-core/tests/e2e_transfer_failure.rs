//! Transfer-shape, cancellation, and write-failure parity tests.
//!
//! Every test is offline: scripted loopback HTTP servers and local temporary
//! directories only. Timings use short fixed timeouts and generous upper
//! bounds so the tests stay deterministic on slow or loaded machines.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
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
use nodestone_core::http::{DownloadSpec, HttpClient, HttpSettings};
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{BatchItem, FileRequest, Progress};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client, ErrorPhase};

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
            "nodestone-transfer-{name}-{}-{}",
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

/// A loopback TCP server whose per-connection behavior is scripted by the
/// test. The listener polls with a short sleep so dropping the server never
/// depends on a wake-up connection.
struct ScriptServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ScriptServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(TcpStream, u64) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicU64::new(0));
        let handler = Arc::new(handler);
        let thread_stop = Arc::clone(&stop);
        let thread_hits = Arc::clone(&hits);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let index = thread_hits.fetch_add(1, Ordering::SeqCst);
                        let handler = Arc::clone(&handler);
                        thread::spawn(move || handler(stream, index));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        ScriptServer {
            addr,
            stop,
            hits,
            thread: Some(thread),
        }
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn hits(&self) -> u64 {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for ScriptServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

type RouteMap = Arc<Mutex<HashMap<String, (u16, Vec<u8>)>>>;

fn route_add(routes: &RouteMap, path: &str, status: u16, body: impl Into<Vec<u8>>) {
    routes
        .lock()
        .unwrap()
        .insert(path.to_string(), (status, body.into()));
}

fn route_server() -> (ScriptServer, RouteMap) {
    let routes: RouteMap = Arc::new(Mutex::new(HashMap::new()));
    let shared = Arc::clone(&routes);
    let server = ScriptServer::start(move |mut stream, _| {
        let path = request_path(&mut stream);
        let route = shared.lock().unwrap().get(&path).cloned();
        match route {
            Some((status, body)) => serve_response(&mut stream, status, &body),
            None => serve_response(&mut stream, 404, b"not found"),
        }
    });
    (server, routes)
}

fn request_path(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut buffer = [0u8; 2048];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
            Err(_) => break,
        }
        if request.len() > 64 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&request);
    text.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string()
}

fn serve_response(stream: &mut TcpStream, status: u16, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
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

fn manifest_bytes(namespace: &str, raw_kv: Value, torrents: Value, direct_file: Value) -> Vec<u8> {
    let manifest = json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": raw_kv },
        "assets": {
            "torrents": torrents,
            "direct_file": direct_file
        }
    });
    serde_json::to_vec(&manifest).unwrap()
}

fn raw_kv(entries: &[(&str, &str)]) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        map.insert((*key).to_string(), Value::String((*value).to_string()));
    }
    Value::Object(map)
}

fn install_manifest(routes: &RouteMap, namespace: &str, body: &[u8]) -> String {
    let (signature, public_key) = sign_manifest(body, namespace);
    let revision =
        nodestone_core::protocol::manifest::unverified_revision(std::str::from_utf8(body).unwrap())
            .unwrap();
    route_add(
        routes,
        &format!("/v012/{namespace}/latest.json"),
        200,
        body.to_vec(),
    );
    route_add(
        routes,
        &format!("/v012/{namespace}/latest.json.{revision}.minisig"),
        200,
        signature.into_bytes(),
    );
    public_key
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

fn no_spec() -> DownloadSpec {
    DownloadSpec {
        max_bytes: None,
        exact_size: None,
        sha256: None,
    }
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

fn assert_no_parts(roots: &[&Path]) {
    for root in roots {
        let leftovers = files_with_suffix(root, ".part");
        assert!(
            leftovers.is_empty(),
            "partial files were left behind: {leftovers:?}"
        );
    }
}

fn relative_files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let child = entry.path();
            if child.is_dir() {
                stack.push(child);
            } else {
                let relative = child.strip_prefix(root).unwrap();
                let text = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                found.push(text);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn trickling_direct_download_reports_progress_and_completes() {
    let payload: Vec<u8> = (0..40_960u32)
        .map(|index| ((index.wrapping_mul(31) + 7) % 251) as u8)
        .collect();
    let payload_hash = sha256_hex(&payload);
    let routes: RouteMap = Arc::new(Mutex::new(HashMap::new()));
    let handler_routes = Arc::clone(&routes);
    let handler_payload = Arc::new(payload.clone());
    let server = ScriptServer::start(move |mut stream, _| {
        let path = request_path(&mut stream);
        if let Some((status, body)) = handler_routes.lock().unwrap().get(&path).cloned() {
            serve_response(&mut stream, status, &body);
            return;
        }
        if path == "/files/trickle.bin" {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                handler_payload.len()
            );
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            for chunk in handler_payload.chunks(8192) {
                if stream.write_all(chunk).is_err() {
                    return;
                }
                if stream.flush().is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(60));
            }
        } else {
            serve_response(&mut stream, 404, b"not found");
        }
    });
    let base = server.base();
    let namespace = "sandbox";
    let file_url = format!("{base}/files/trickle.bin");
    let file_nsfid = nsfid_from_url(&file_url).unwrap();
    let body = manifest_bytes(
        namespace,
        raw_kv(&[(&file_nsfid, &payload_hash)]),
        json!({}),
        json!({
            payload_hash.clone(): {
                "size": payload.len(),
                "delivery": { "url": [file_url] }
            }
        }),
    );
    let public_key = install_manifest(&routes, namespace, &body);

    let temp = TempRoot::new("trickle");
    let mut options = test_options();
    options.request_timeout_seconds = 2;
    options.connect_timeout_seconds = 2;
    options.stall_timeout_seconds = 5;
    let client = Client::open(Config {
        providers: vec![provider(&base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let mut frames: Vec<Progress> = Vec::new();
    let started = Instant::now();
    let outcome = {
        let mut progress = |frame: Progress| frames.push(frame);
        client
            .download_files(
                &[FileRequest {
                    nsfid_or_url: file_url.clone(),
                    target_path: Some("slow/trickle.bin".to_string()),
                }],
                Some(&mut progress),
                None,
            )
            .unwrap()
    };
    let elapsed = started.elapsed();

    assert_eq!(outcome.ok_count(), 1);
    assert_eq!(outcome.failure_count(), 0);
    assert!(
        elapsed >= Duration::from_millis(150),
        "download finished in {elapsed:?}, too fast to have trickled"
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "trickling download took too long: {elapsed:?}"
    );
    let target = temp.downloads().join("slow").join("trickle.bin");
    assert_eq!(fs::read(&target).unwrap(), payload);
    assert!(!frames.is_empty());
    assert!(
        frames
            .windows(2)
            .all(|pair| pair[0].bytes_done <= pair[1].bytes_done),
        "progress must not move backwards: {:?}",
        frames
            .iter()
            .map(|frame| frame.bytes_done)
            .collect::<Vec<_>>()
    );
    let total = payload.len() as i64;
    assert!(
        frames
            .iter()
            .any(|frame| frame.bytes_done > 0 && frame.bytes_done < total),
        "expected a partial progress frame, got {:?}",
        frames
            .iter()
            .map(|frame| frame.bytes_done)
            .collect::<Vec<_>>()
    );
    let terminal = frames.last().unwrap();
    assert!(terminal.terminal);
    assert_eq!(terminal.files_done, 1);
    assert_eq!(terminal.files_total, 1);
    assert_eq!(terminal.bytes_done, total);
    assert_eq!(terminal.bytes_total, total);
    assert_no_parts(&[temp.path()]);
}

#[test]
fn stalled_direct_body_times_out_and_leaves_no_partial_file() {
    let payload = vec![b'x'; 65_536];
    let payload_hash = sha256_hex(&payload);
    let routes: RouteMap = Arc::new(Mutex::new(HashMap::new()));
    let handler_routes = Arc::clone(&routes);
    let server = ScriptServer::start(move |mut stream, _| {
        let path = request_path(&mut stream);
        if let Some((status, body)) = handler_routes.lock().unwrap().get(&path).cloned() {
            serve_response(&mut stream, status, &body);
            return;
        }
        if path == "/files/stalled.bin" {
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n";
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            if stream.write_all(&[b'x'; 4096]).is_err() {
                return;
            }
            let _ = stream.flush();
            // Hold the connection open without sending the rest of the body.
            thread::sleep(Duration::from_millis(4000));
        } else {
            serve_response(&mut stream, 404, b"not found");
        }
    });
    let base = server.base();
    let namespace = "sandbox";
    let file_url = format!("{base}/files/stalled.bin");
    let file_nsfid = nsfid_from_url(&file_url).unwrap();
    let body = manifest_bytes(
        namespace,
        raw_kv(&[(&file_nsfid, &payload_hash)]),
        json!({}),
        json!({
            payload_hash.clone(): {
                "size": payload.len(),
                "delivery": { "url": [file_url] }
            }
        }),
    );
    let public_key = install_manifest(&routes, namespace, &body);

    let temp = TempRoot::new("stalled");
    let mut options = test_options();
    options.request_timeout_seconds = 1;
    options.connect_timeout_seconds = 2;
    options.stall_timeout_seconds = 10;
    // Exercise the default fail-fast mode so the stalled transfer surfaces as a
    // top-level error; the fail_fast=false default returns per-item results.
    options.fail_fast = Some(true);
    let client = Client::open(Config {
        providers: vec![provider(&base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let started = Instant::now();
    let error = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: file_url.clone(),
                target_path: Some("slow/stalled.bin".to_string()),
            }],
            None,
            None,
        )
        .expect_err("a stalled direct response body must fail");
    let elapsed = started.elapsed();

    assert_eq!(error.code, ErrorCode::SourceUnreachable, "{error}");
    assert_eq!(error.phase, ErrorPhase::Http, "{error}");
    assert!(
        error.message.contains("timed out"),
        "timeout error should say it timed out: {}",
        error.message
    );
    assert!(
        elapsed >= Duration::from_millis(700),
        "timeout fired too early: {elapsed:?} ({} request(s))",
        server.hits()
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "timeout took too long: {elapsed:?} ({} request(s))",
        server.hits()
    );
    assert!(server.hits() >= 1);
    assert!(!temp.downloads().join("slow").join("stalled.bin").exists());
    assert_no_parts(&[temp.path()]);
}

#[test]
fn cancelling_a_trickling_direct_download_stops_promptly_and_cleans_up() {
    let payload: Vec<u8> = (0..1_048_576u32)
        .map(|index| ((index.wrapping_mul(17) + 3) % 251) as u8)
        .collect();
    let payload_hash = sha256_hex(&payload);
    let routes: RouteMap = Arc::new(Mutex::new(HashMap::new()));
    let handler_routes = Arc::clone(&routes);
    let handler_payload = Arc::new(payload.clone());
    let server = ScriptServer::start(move |mut stream, _| {
        let path = request_path(&mut stream);
        if let Some((status, body)) = handler_routes.lock().unwrap().get(&path).cloned() {
            serve_response(&mut stream, status, &body);
            return;
        }
        if path == "/files/cancel.bin" {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                handler_payload.len()
            );
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let _ = stream.flush();
            for chunk in handler_payload.chunks(4096) {
                if stream.write_all(chunk).is_err() {
                    return;
                }
                if stream.flush().is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
        } else {
            serve_response(&mut stream, 404, b"not found");
        }
    });
    let base = server.base();
    let namespace = "sandbox";
    let file_url = format!("{base}/files/cancel.bin");
    let file_nsfid = nsfid_from_url(&file_url).unwrap();
    let body = manifest_bytes(
        namespace,
        raw_kv(&[(&file_nsfid, &payload_hash)]),
        json!({}),
        json!({
            payload_hash.clone(): {
                "size": payload.len(),
                "delivery": { "url": [file_url] }
            }
        }),
    );
    let public_key = install_manifest(&routes, namespace, &body);

    let temp = TempRoot::new("cancel");
    let mut options = test_options();
    options.request_timeout_seconds = 5;
    options.connect_timeout_seconds = 2;
    let client = Client::open(Config {
        providers: vec![provider(&base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let cancel = CancelHandle::new();
    let cancel_in_progress = cancel.clone();
    let mut frames: Vec<Progress> = Vec::new();
    let started = Instant::now();
    let error = {
        let mut progress = |frame: Progress| {
            frames.push(frame);
            if frame.bytes_done > 0 {
                cancel_in_progress.cancel();
            }
        };
        client
            .download_files(
                &[FileRequest {
                    nsfid_or_url: file_url.clone(),
                    target_path: Some("slow/cancel.bin".to_string()),
                }],
                Some(&mut progress),
                Some(cancel),
            )
            .expect_err("a cancelled download must fail with Cancelled")
    };
    let elapsed = started.elapsed();

    assert_eq!(error.code, ErrorCode::Cancelled, "{error}");
    assert!(
        elapsed < Duration::from_secs(3),
        "cancelling a trickling download took too long: {elapsed:?}"
    );
    assert!(!temp.downloads().join("slow").join("cancel.bin").exists());
    assert_no_parts(&[temp.path()]);
    assert!(!frames.is_empty());
    assert!(
        frames
            .windows(2)
            .all(|pair| pair[0].bytes_done <= pair[1].bytes_done),
        "progress must not move backwards after cancellation"
    );
}

#[test]
fn http_download_write_failures_report_storage_errors_and_leave_no_partials() {
    let (server, routes) = route_server();
    let base = server.base();
    let fresh = b"fresh content".to_vec();
    let tampered = b"tampered".to_vec();
    route_add(&routes, "/ok.bin", 200, fresh.clone());
    route_add(&routes, "/corrupt.bin", 200, tampered);

    let temp = TempRoot::new("http-write-fail");
    let work = temp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    let blocker = work.join("blocker");
    fs::write(&blocker, b"i am a file").unwrap();
    let dir_target = work.join("dir-target");
    fs::create_dir_all(&dir_target).unwrap();
    fs::write(dir_target.join("keep.txt"), b"keep").unwrap();
    let existing = work.join("existing.bin");
    fs::write(&existing, b"original contents").unwrap();

    let http = test_http_client();
    let cancel = CancelHandle::new();

    // Baseline: an ordinary download succeeds and leaves no partial file.
    let ok_spec = DownloadSpec {
        max_bytes: None,
        exact_size: Some(fresh.len() as u64),
        sha256: Some(sha256_hex(&fresh)),
    };
    let ok_destination = work.join("ok.bin");
    let written = http
        .download_to_file(
            &format!("{base}/ok.bin"),
            &ok_destination,
            &ok_spec,
            &cancel,
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, fresh.len() as u64);
    assert_eq!(fs::read(&ok_destination).unwrap(), fresh);
    assert_no_parts(&[work.as_path()]);

    // A parent that is a regular file must fail with the parent path in the
    // diagnostic, and must not disturb the blocking file.
    let blocked_target = work.join("blocker").join("child.bin");
    let error = http
        .download_to_file(
            &format!("{base}/ok.bin"),
            &blocked_target,
            &no_spec(),
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::StorageFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Io, "{error}");
    assert!(
        error.message.contains("blocker"),
        "write error should name the blocked parent: {}",
        error.message
    );
    assert_eq!(fs::read(&blocker).unwrap(), b"i am a file");
    assert!(!blocked_target.exists());
    assert_no_parts(&[work.as_path()]);

    // A destination that already exists as a directory must fail cleanly and
    // preserve the directory contents.
    let error = http
        .download_to_file(
            &format!("{base}/ok.bin"),
            &dir_target,
            &no_spec(),
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::StorageFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Io, "{error}");
    assert!(
        error.message.contains("dir-target"),
        "write error should name the destination: {}",
        error.message
    );
    assert_eq!(fs::read(dir_target.join("keep.txt")).unwrap(), b"keep");
    assert_no_parts(&[work.as_path()]);

    // A verification failure must not replace an existing destination.
    let expected = b"expected";
    let bad_spec = DownloadSpec {
        max_bytes: None,
        exact_size: Some(expected.len() as u64),
        sha256: Some(sha256_hex(expected)),
    };
    let error = http
        .download_to_file(
            &format!("{base}/corrupt.bin"),
            &existing,
            &bad_spec,
            &cancel,
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Verify, "{error}");
    assert!(
        error.message.contains("hashed to"),
        "unexpected verification error: {}",
        error.message
    );
    assert_eq!(fs::read(&existing).unwrap(), b"original contents");
    assert_no_parts(&[work.as_path()]);
}

#[test]
fn client_download_failures_do_not_corrupt_targets_or_leave_partials() {
    let (server, routes) = route_server();
    let base = server.base();
    let namespace = "sandbox";
    let good = b"good bytes".to_vec();
    let blocked = b"blocked bytes".to_vec();
    let integrated = b"okay".to_vec();
    let good_hash = sha256_hex(&good);
    let blocked_hash = sha256_hex(&blocked);
    let integrated_hash = sha256_hex(&integrated);
    let good_url = format!("{base}/files/good.bin");
    let blocked_url = format!("{base}/files/blocked.bin");
    let torrent_url = format!("{base}/fixtures/seeding-fixture.torrent");
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let beta_nsfid = nsfid_from_url(BETA_URL).unwrap();
    let good_nsfid = nsfid_from_url(&good_url).unwrap();
    let blocked_nsfid = nsfid_from_url(&blocked_url).unwrap();
    route_add(&routes, "/files/good.bin", 200, good.clone());
    route_add(&routes, "/files/blocked.bin", 200, blocked.clone());
    route_add(&routes, "/fixtures/seeding-fixture.torrent", 200, TORRENT);
    let body = manifest_bytes(
        namespace,
        raw_kv(&[
            (&alpha_nsfid, TORRENT_HASH),
            (&beta_nsfid, TORRENT_HASH),
            (&good_nsfid, &good_hash),
            (&blocked_nsfid, &blocked_hash),
        ]),
        json!({
            TORRENT_HASH: { "delivery": { "url": [torrent_url] } }
        }),
        json!({
            good_hash.clone(): {
                "size": good.len(),
                "delivery": { "url": [good_url] }
            },
            blocked_hash.clone(): {
                "size": blocked.len(),
                "delivery": { "url": [blocked_url] }
            },
            integrated_hash.clone(): {
                "size": integrated.len(),
                "delivery": { "integrated": { "payload": base64_encode(&integrated) } }
            }
        }),
    );
    let public_key = install_manifest(&routes, namespace, &body);

    let temp = TempRoot::new("client-write-fail");
    let options = Options {
        fail_fast: Some(false),
        ..test_options()
    };
    let client = Client::open(Config {
        providers: vec![provider(&base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let downloads = temp.downloads();
    fs::create_dir_all(&downloads).unwrap();
    let blocker = downloads.join("blocker");
    fs::write(&blocker, b"i am a file").unwrap();
    let adir = downloads.join("adir");
    fs::create_dir_all(&adir).unwrap();
    fs::write(adir.join("keep.txt"), b"keep").unwrap();

    let integrated_id = format!("sha256:{integrated_hash}");
    let requests = vec![
        FileRequest {
            nsfid_or_url: good_url.clone(),
            target_path: Some("good.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: blocked_url.clone(),
            target_path: Some("blocker/child.bin".to_string()),
        },
        FileRequest {
            nsfid_or_url: integrated_id.clone(),
            target_path: Some("adir".to_string()),
        },
        FileRequest {
            nsfid_or_url: ALPHA_URL.to_string(),
            target_path: Some("blocker/child.txt".to_string()),
        },
    ];
    let outcome = client.download_files(&requests, None, None).unwrap();
    assert_eq!(outcome.results.len(), 4, "{outcome:?}");
    assert_eq!(outcome.ok_count(), 1);
    assert_eq!(outcome.failure_count(), 3);

    let BatchItem::File(good_file) = &outcome.results[0] else {
        panic!("good direct file should succeed: {:?}", outcome.results[0]);
    };
    assert_eq!(
        PathBuf::from(&good_file.local_path),
        downloads.join("good.bin")
    );
    assert_eq!(fs::read(&good_file.local_path).unwrap(), good);

    let BatchItem::Failure(blocked_failure) = &outcome.results[1] else {
        panic!(
            "direct file under a file-valued parent should fail: {:?}",
            outcome.results[1]
        );
    };
    assert_eq!(blocked_failure.input, blocked_url);
    assert_eq!(blocked_failure.code, ErrorCode::StorageFailure as i32);
    assert_eq!(blocked_failure.phase, "io");
    assert!(
        blocked_failure.message.contains("blocker"),
        "error should name the blocked parent: {}",
        blocked_failure.message
    );

    let BatchItem::Failure(integrated_failure) = &outcome.results[2] else {
        panic!(
            "integrated file targeting a directory should fail: {:?}",
            outcome.results[2]
        );
    };
    assert_eq!(integrated_failure.input, integrated_id);
    assert_eq!(integrated_failure.code, ErrorCode::StorageFailure as i32);
    assert_eq!(integrated_failure.phase, "io");
    assert!(
        integrated_failure
            .message
            .contains("before fetching it again"),
        "unexpected error: {}",
        integrated_failure.message
    );
    assert!(
        integrated_failure.message.contains("cannot remove"),
        "unexpected error: {}",
        integrated_failure.message
    );

    let BatchItem::Failure(torrent_failure) = &outcome.results[3] else {
        panic!(
            "torrent file targeting a blocked path should fail: {:?}",
            outcome.results[3]
        );
    };
    assert_eq!(torrent_failure.input, ALPHA_URL);
    assert_eq!(torrent_failure.code, ErrorCode::StorageFailure as i32);
    assert_eq!(torrent_failure.phase, "io");
    assert!(
        torrent_failure
            .message
            .contains("cannot create the torrent download directory"),
        "unexpected error: {}",
        torrent_failure.message
    );

    assert_eq!(fs::read(&blocker).unwrap(), b"i am a file");
    assert_eq!(fs::read(adir.join("keep.txt")).unwrap(), b"keep");
    assert!(!downloads.join("blocker").join("child.bin").exists());
    assert!(!downloads.join("blocker").join("child.txt").exists());
    assert!(!downloads.join(".adir").exists());
    assert_eq!(
        relative_files(&downloads),
        vec!["adir/keep.txt", "blocker", "good.bin"]
    );
    assert_no_parts(&[temp.path()]);

    // The same storage failure aborts the batch in the default fail-fast mode.
    client
        .set_options(Options {
            fail_fast: Some(true),
            ..test_options()
        })
        .unwrap();
    let error = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: blocked_url.clone(),
                target_path: Some("blocker/child.bin".to_string()),
            }],
            None,
            None,
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::StorageFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Io, "{error}");
    assert!(
        error.message.contains("blocker"),
        "fail-fast error should name the blocked parent: {}",
        error.message
    );
    assert_eq!(
        relative_files(&downloads),
        vec!["adir/keep.txt", "blocker", "good.bin"]
    );
    assert_no_parts(&[temp.path()]);
}

#[test]
fn client_open_and_magnet_failures_report_storage_errors_without_side_effects() {
    // A cache_dir that is itself a regular file cannot host the client state.
    let temp = TempRoot::new("write-fail-open");
    let cache_blocker = temp.path().join("cache-blocked");
    fs::write(&cache_blocker, b"not a directory").unwrap();
    let (_, public_key) = sign_manifest(b"{}", "sandbox");
    let error = match Client::open(Config {
        providers: vec![provider("http://127.0.0.1:9", "sandbox", public_key)],
        cache_dir: cache_blocker.clone(),
        download_dir: temp.downloads(),
        options: test_options(),
    }) {
        Ok(_) => panic!("a file-valued cache_dir must fail to open"),
        Err(error) => error,
    };
    assert_eq!(error.code, ErrorCode::StorageFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Io, "{error}");
    assert!(
        error
            .message
            .starts_with("cannot create the cache directory"),
        "unexpected error: {}",
        error.message
    );
    assert_eq!(fs::read(&cache_blocker).unwrap(), b"not a directory");
    assert_no_parts(&[temp.path()]);

    // A session_state_path that is a regular file fails cleanly when magnet
    // metadata needs the session directory, and leaves no cached torrent.
    let (server, routes) = route_server();
    let base = server.base();
    let namespace = "sandbox";
    let magnet = format!("magnet:?xt=urn:btmh:1220{TORRENT_HASH}&dn=nodestone-seed-fixture");
    let body = manifest_bytes(
        namespace,
        json!({}),
        json!({
            TORRENT_HASH: { "delivery": { "magnetic": magnet } }
        }),
        json!({}),
    );
    let public_key = install_manifest(&routes, namespace, &body);

    let temp = TempRoot::new("write-fail-magnet");
    let session_blocker = temp.path().join("session-blocked");
    fs::write(&session_blocker, b"not a directory").unwrap();
    let options = Options {
        session_state_path: Some(session_blocker.clone()),
        ..test_options()
    };
    let client = Client::open(Config {
        providers: vec![provider(&base, namespace, public_key)],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let error = client
        .get_torrent(TORRENT_HASH)
        .expect_err("magnet metadata must fail when the session directory is blocked");
    assert_eq!(error.code, ErrorCode::StorageFailure, "{error}");
    assert_eq!(error.phase, ErrorPhase::Io, "{error}");
    assert!(
        error
            .message
            .contains("cannot create the session state directory"),
        "unexpected error: {}",
        error.message
    );
    assert_eq!(fs::read(&session_blocker).unwrap(), b"not a directory");
    // The manifest still lists the torrent declaration, but no torrent bytes
    // may have been cached by the failed metadata fetch.
    assert_eq!(client.list_torrents().unwrap().len(), 1);
    let plan_error = client
        .plan_seed(TORRENT_HASH)
        .expect_err("failed magnet metadata must not leave a cached torrent behind");
    assert_eq!(plan_error.code, ErrorCode::NotFound, "{plan_error}");
    assert!(files_with_suffix(temp.path(), ".torrent").is_empty());
    assert_no_parts(&[temp.path()]);
}
