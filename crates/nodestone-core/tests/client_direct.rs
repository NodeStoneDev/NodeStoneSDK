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
use nodestone_core::{CancelHandle, Client, DiagnosticEvent};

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
    server.route(&format!("/v012/{namespace}/latest.json"), 200, body.clone());
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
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

#[test]
fn v012_manifest_resolves_nsci_files_and_exposes_mirror_tables() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "v012";
    let file_url = format!("{base}/files/world-v012.bin");
    let file_bytes = b"v012 world";
    let file_hash = sha256_hex(file_bytes);
    let nsfid = nsfid_from_url(&file_url).unwrap();
    server.route("/files/world-v012.bin", 200, file_bytes.to_vec());

    let index_body = serde_json::to_vec(&json!({
        "revision": 1,
        "raw_kv": { nsfid.clone(): file_hash.clone() }
    }))
    .unwrap();
    let index_hash = sha256_hex(&index_body);
    let manifest = json!({
        "filetype": "nscl/v0.12",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": format!("sha256:{index_hash}"),
        "web_seed_mirrors": {
            "seed.example": [{
                "from": "files/",
                "to": ["https://cdn.example/${NAMESPACE}/${REVISION}"],
                "note": "primary cdn"
            }]
        },
        "assets": {
            "torrents": {},
            "direct_file": {
                index_hash.clone(): {
                    "size": index_body.len(),
                    "delivery": { "integrated": { "payload": base64_encode(&index_body) } }
                },
                file_hash.clone(): {
                    "size": file_bytes.len(),
                    "delivery": { "url": ["${PROVIDER_URL}/files/world-v012.bin"] }
                }
            }
        }
    });
    let body = serde_json::to_vec(&manifest).unwrap();
    let (signature, public_key) = sign_manifest(&body, namespace);
    server.route(&format!("/v012/{namespace}/latest.json"), 200, body);
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        signature.into_bytes(),
    );

    let temp = TempRoot::new("v012-integration");
    let config = Config {
        providers: vec![Provider {
            namespace: namespace.to_string(),
            urls: vec![base.clone()],
            keys: vec![public_key],
            allow_legacy_signatures: false,
        }],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options {
            fail_fast: Some(false),
            ..Options::default()
        },
    };
    let client = Client::open(config).unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let outcome = client
        .fetch_files(std::slice::from_ref(&file_url), None, None)
        .unwrap();
    let BatchItem::File(file) = &outcome.results[0] else {
        panic!("v012 file did not download: {:?}", outcome.results[0]);
    };
    assert_eq!(file.torrenthash.as_deref(), Some(file_hash.as_str()));
    assert_eq!(
        PathBuf::from(&file.local_path),
        temp.downloads().join("world-v012.bin")
    );
    assert_eq!(std::fs::read(&file.local_path).unwrap(), file_bytes);

    let sources = client.web_seed_mirror_sources();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].namespace, namespace);
    assert_eq!(sources[0].vars.provider_url(), base);
    assert_eq!(sources[0].vars.namespace(), namespace);
    assert_eq!(sources[0].vars.revision(), 1);
    let mounts = sources[0].mirrors.mounts("seed.example").unwrap();
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].from, "files/");
    assert_eq!(mounts[0].note.as_deref(), Some("primary cdn"));

    let original = "https://seed.example/files/a/b.jar";
    let expected = format!("https://cdn.example/{namespace}/1/a/b.jar");
    assert_eq!(
        sources[0].candidates(original, None),
        vec![original.to_string(), expected.clone()]
    );
    assert_eq!(
        client.web_seed_candidates(original),
        vec![original.to_string(), expected]
    );
}

#[test]
fn fetch_files_tier2_downloads_arbitrary_urls_without_manifest_hashes() {
    let server = TestServer::start();
    let base = server.base();
    server.route("/open/plain.bin", 200, b"plain tier two".to_vec());
    server.route(
        "/open/signed.txt?token=abc",
        200,
        b"query tier two".to_vec(),
    );
    let (_sig, public_key) = sign_manifest(b"unused", "tier2");

    let temp = TempRoot::new("tier2");
    let config = Config {
        providers: vec![Provider {
            namespace: "tier2".to_string(),
            urls: vec![format!("{base}/missing-provider")],
            keys: vec![public_key],
            allow_legacy_signatures: false,
        }],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options {
            fail_fast: Some(false),
            ..Options::default()
        },
    };
    let client = Client::open(config).unwrap();
    let plain_url = format!("{base}/open/plain.bin");
    let query_url = format!("{base}/open/signed.txt?token=abc");
    let events: Arc<Mutex<Vec<DiagnosticEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&events);
    client.set_diagnostic_sink(Some(Arc::new(move |event| {
        sink_events.lock().unwrap().push(event);
    })));

    let outcome = client
        .fetch_files(&[plain_url.clone(), query_url.clone()], None, None)
        .unwrap();
    assert_eq!(outcome.ok_count(), 2);
    assert_eq!(outcome.failure_count(), 0);
    assert_eq!(outcome.files_verified, 0);
    assert_eq!(outcome.files_unverifiable, 0);

    let BatchItem::File(plain) = &outcome.results[0] else {
        panic!("plain URL did not download: {:?}", outcome.results[0]);
    };
    assert_eq!(plain.torrenthash, None);
    assert_eq!(plain.orig_url.as_deref(), Some(plain_url.as_str()));
    assert!(plain.nsfid.starts_with("url:"));
    assert_eq!(
        PathBuf::from(&plain.local_path),
        temp.downloads().join("plain.bin")
    );
    assert_eq!(std::fs::read(&plain.local_path).unwrap(), b"plain tier two");

    let BatchItem::File(query) = &outcome.results[1] else {
        panic!("query URL did not download: {:?}", outcome.results[1]);
    };
    assert_eq!(query.torrenthash, None);
    assert_eq!(query.orig_url.as_deref(), Some(query_url.as_str()));
    assert_eq!(
        PathBuf::from(&query.local_path),
        temp.downloads().join("signed.txt")
    );
    assert_eq!(std::fs::read(&query.local_path).unwrap(), b"query tier two");
    {
        let events = events.lock().unwrap();
        let starts: Vec<_> = events
            .iter()
            .filter(|event| event.name == "http_request_start")
            .collect();
        let ends: Vec<_> = events
            .iter()
            .filter(|event| event.name == "http_request_end")
            .collect();
        let hops: Vec<_> = events
            .iter()
            .filter(|event| event.name == "http_hop_start")
            .collect();
        let responses: Vec<_> = events
            .iter()
            .filter(|event| event.name == "http_response")
            .collect();
        assert_eq!(starts.len(), 2, "one start event per direct URL");
        assert_eq!(ends.len(), 2, "one end event per direct URL");
        assert_eq!(hops.len(), 2, "one hop start per direct URL");
        assert_eq!(responses.len(), 2, "one response per direct URL");
        assert!(starts.iter().all(|event| event.detail["url"]
            .as_str()
            .map(|url| !url.contains("token="))
            .unwrap_or(false)));
        assert!(starts.iter().any(|event| event.detail["url"]
            .as_str()
            .map(|url| url.ends_with("/open/signed.txt"))
            .unwrap_or(false)));
        assert!(
            ends.iter()
                .all(|event| event.detail["ok"] == true
                    && event.detail["bytes"].as_u64().unwrap() > 0)
        );
    }

    // Explicit destinations work for tier-2 URLs too.
    let targeted = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: plain_url.clone(),
                target_path: Some("custom/out.dat".to_string()),
            }],
            None,
            None,
        )
        .unwrap();
    let BatchItem::File(targeted_file) = &targeted.results[0] else {
        panic!("targeted URL did not download: {:?}", targeted.results[0]);
    };
    assert_eq!(
        PathBuf::from(&targeted_file.local_path),
        temp.downloads().join("custom").join("out.dat")
    );
    assert_eq!(
        std::fs::read(&targeted_file.local_path).unwrap(),
        b"plain tier two"
    );

    // Tier 2 never trusts a previous destination: a changed body replaces it.
    server.route("/open/plain.bin", 200, b"updated tier two".to_vec());
    let updated = client
        .fetch_files(std::slice::from_ref(&plain_url), None, None)
        .unwrap();
    assert_eq!(updated.ok_count(), 1);
    let BatchItem::File(plain_again) = &updated.results[0] else {
        panic!("updated URL did not download: {:?}", updated.results[0]);
    };
    assert_eq!(
        std::fs::read(&plain_again.local_path).unwrap(),
        b"updated tier two"
    );

    // Invalid non-URL input stays an invalid argument, never a network fetch.
    let invalid = client
        .fetch_files(&["not a url".to_string()], None, None)
        .unwrap();
    assert_eq!(invalid.failure_count(), 1);
    let BatchItem::Failure(failure) = &invalid.results[0] else {
        panic!("invalid input unexpectedly succeeded");
    };
    assert_eq!(failure.code, ErrorCode::InvalidArgument as i32);
}
