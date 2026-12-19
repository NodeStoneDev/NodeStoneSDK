use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blake2::digest::Digest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::Sha256;

use nodestone_core::config::{Config, Options, Provider};
use nodestone_core::error::ErrorCode;
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{BatchItem, DeliveryKind, FileRequest, ProgressScope};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client};

type RouteMap = HashMap<String, (u16, Vec<u8>)>;

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<RouteMap>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Arc<Mutex<RouteMap>> = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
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
                let path = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, body) = server_routes
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| (404, b"not found".to_vec()));
                let reason = if status == 200 { "OK" } else { "Not Found" };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        TestServer {
            addr,
            routes,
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
            .insert(path.to_string(), (status, body));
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
            "nodestone-client-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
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

fn manifest_fixture(base: &str, namespace: &str) -> (Vec<u8>, String, String, String) {
    let file_url = format!("{base}/files/world.bin");
    let url_file = b"world!";
    let integrated_file = b"hello";
    let url_hash = sha256_hex(url_file);
    let integrated_hash = sha256_hex(integrated_file);
    let nsfid = nsfid_from_url(&file_url).unwrap();
    let manifest = json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": { nsfid: url_hash } },
        "assets": {
            "torrents": {},
            "direct_file": {
                url_hash.clone(): {
                    "size": url_file.len(),
                    "delivery": { "url": [file_url] }
                },
                integrated_hash.clone(): {
                    "size": integrated_file.len(),
                    "delivery": { "integrated": { "payload": "aGVsbG8=" } }
                }
            }
        }
    });
    let body = serde_json::to_vec(&manifest).unwrap();
    (body, file_url, url_hash, integrated_hash)
}

#[test]
fn downloads_direct_url_and_integrated_files_with_caller_callbacks() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let (body, file_url, url_hash, integrated_hash) = manifest_fixture(&base, namespace);
    server.route("/files/world.bin", 200, b"world!".to_vec());
    let (signature, public_key) = sign_manifest(&body, namespace);
    server.route(&format!("/v011/{namespace}/latest.json"), 200, body.clone());
    server.route(
        &format!("/v011/{namespace}/latest.json.minisig"),
        200,
        signature.into_bytes(),
    );

    let temp = TempRoot::new("direct");
    let provider = Provider {
        namespace: namespace.to_string(),
        urls: vec![base.clone()],
        keys: vec![public_key],
        allow_legacy_signatures: false,
    };
    let config = Config {
        providers: vec![provider],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options {
            // The mixed valid/invalid batch below asserts collected
            // per-item failures, which is the documented `fail_fast = false`
            // mode; the fail-fast path is asserted at the end of this test.
            fail_fast: Some(false),
            ..Options::default()
        },
    };
    let client = Client::open(config).unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    assert!(client.list_torrents().unwrap().is_empty());

    let requests = vec![
        FileRequest {
            nsfid_or_url: file_url.clone(),
            target_path: Some("nested/world.txt".to_string()),
        },
        FileRequest {
            nsfid_or_url: format!("sha256:{integrated_hash}"),
            target_path: Some("hello.txt".to_string()),
        },
        FileRequest {
            nsfid_or_url: "not a url".to_string(),
            target_path: None,
        },
    ];
    let caller = thread::current().id();
    let mut frames = Vec::new();
    let mut callback_threads = Vec::new();
    let outcome = {
        let mut progress = |progress| {
            frames.push(progress);
            callback_threads.push(thread::current().id());
        };
        client
            .download_files(&requests, Some(&mut progress), None)
            .unwrap()
    };

    assert_eq!(outcome.results.len(), 3);
    let BatchItem::File(world) = &outcome.results[0] else {
        panic!("world file did not succeed: {:?}", outcome.results[0]);
    };
    assert_eq!(
        PathBuf::from(&world.local_path),
        temp.downloads().join("nested").join("world.txt")
    );
    assert_eq!(std::fs::read(&world.local_path).unwrap(), b"world!");
    assert_eq!(world.torrenthash.as_deref(), Some(url_hash.as_str()));

    let BatchItem::File(hello) = &outcome.results[1] else {
        panic!("integrated file did not succeed: {:?}", outcome.results[1]);
    };
    assert_eq!(std::fs::read(&hello.local_path).unwrap(), b"hello");
    assert_eq!(hello.torrenthash.as_deref(), Some(integrated_hash.as_str()));

    let BatchItem::Failure(invalid) = &outcome.results[2] else {
        panic!("invalid identifier should be a per-item failure");
    };
    assert_eq!(invalid.input, "not a url");
    assert_eq!(invalid.code, ErrorCode::InvalidArgument as i32);
    assert_eq!(outcome.ok_count(), 2);
    assert_eq!(outcome.failure_count(), 1);

    assert_eq!(frames.len(), callback_threads.len());
    assert!(!frames.is_empty());
    assert!(callback_threads.iter().all(|id| *id == caller));
    assert!(frames
        .windows(2)
        .all(|pair| pair[0].bytes_done <= pair[1].bytes_done));
    let terminal = frames.last().unwrap();
    assert!(terminal.terminal);
    assert_eq!(terminal.scope, ProgressScope::Batch);
    assert_eq!(terminal.files_total, 3);
    assert_eq!(terminal.files_done, 3);
    assert_eq!(terminal.bytes_total, 11);
    assert_eq!(terminal.bytes_done, 11);

    let world_path = temp.downloads().join("nested").join("world.txt");
    std::fs::write(&world_path, b"corrupted").unwrap();
    let retry = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: file_url.clone(),
                target_path: Some("nested/world.txt".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    assert_eq!(retry.ok_count(), 1);
    assert_eq!(std::fs::read(&world_path).unwrap(), b"world!");

    let fetched = client
        .fetch_files(&["not a url".to_string()], None, None)
        .unwrap();
    assert_eq!(fetched.failure_count(), 1);
    assert_eq!(fetched.failures().next().unwrap().input, "not a url");

    let direct = client.get_torrent(&integrated_hash).unwrap();
    assert_eq!(direct.meta.delivery_kind, DeliveryKind::RawFile);
    assert_eq!(direct.meta.torrenthash, integrated_hash);
    let direct_path = direct.local_path.as_deref().unwrap();
    assert_eq!(std::fs::read(direct_path).unwrap(), b"hello");

    let targeted = client
        .get_torrent_with_target(&url_hash, "nested/direct-world.bin")
        .unwrap();
    let targeted_path = targeted.local_path.as_deref().unwrap();
    assert_eq!(
        PathBuf::from(targeted_path),
        temp.downloads().join("nested").join("direct-world.bin")
    );
    assert_eq!(std::fs::read(targeted_path).unwrap(), b"world!");
    assert_eq!(targeted.meta.delivery_kind, DeliveryKind::RawFile);
    assert_eq!(targeted.meta.total_size, 6);

    let by_url = client.get_torrent_for_url(&file_url).unwrap();
    assert_eq!(by_url.local_path.as_deref(), Some(targeted_path));
    assert_eq!(by_url.meta.torrenthash, url_hash);

    let cancelled = CancelHandle::new();
    cancelled.cancel();
    let error = client
        .fetch_files(std::slice::from_ref(&file_url), None, Some(cancelled))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);

    client
        .set_options(Options {
            fail_fast: Some(true),
            ..client.options()
        })
        .unwrap();
    let error = client
        .fetch_files(&["not a url".to_string()], None, None)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
}
