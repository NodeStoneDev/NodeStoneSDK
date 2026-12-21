use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nodestone_core::config::{MetadataVerification, Options, ProxyConfig, TlsConfig};
use nodestone_core::http::HttpClient;
use nodestone_core::metadata::{sha1_file, MetadataState, VerifyVerdict};
use nodestone_core::CancelHandle;

struct TestServer {
    addr: SocketAddr,
    routes: Arc<HashMap<String, Vec<u8>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start_with(build: impl FnOnce(&str) -> HashMap<String, Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let routes = Arc::new(build(&base));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                handle_connection(stream, &server_routes);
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
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        drop(self.routes.clone());
    }
}

fn handle_connection(mut stream: TcpStream, routes: &HashMap<String, Vec<u8>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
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
    let path = String::from_utf8_lossy(&request)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let (status, body) = match routes.get(&path) {
        Some(body) => (200, body.clone()),
        None => (404, b"not found".to_vec()),
    };
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

struct TempRoot {
    root: PathBuf,
}

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

impl TempRoot {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "nodestone-metadata-{name}-{}-{stamp}-{sequence}",
            std::process::id(),
        ));
        fs::create_dir_all(root.join("store")).unwrap();
        fs::create_dir_all(root.join("downloads")).unwrap();
        TempRoot { root }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn server_routes(base: &str, content: &[u8]) -> HashMap<String, Vec<u8>> {
    let sha1 = {
        let temp = TempRoot::new("sha");
        let path = temp.root.join("probe.bin");
        fs::write(&path, content).unwrap();
        sha1_file(&path).unwrap()
    };
    let file_url = format!("{base}/files/a.bin");
    let version_url = format!("{base}/v1/packages/1.20.json");
    let manifest = format!(r#"{{"versions":[{{"id":"1.20","url":"{version_url}"}}]}}"#);
    let version = format!(
        r#"{{"id":"1.20","downloads":{{}},"libraries":[{{"name":"test:lib:1.0","downloads":{{"artifact":{{"url":"{file_url}","sha1":"{sha1}","size":{}}}}}}}]}}"#,
        content.len()
    );
    let mut routes = HashMap::new();
    routes.insert(
        "/mc/game/version_manifest_v2.json".to_string(),
        manifest.into_bytes(),
    );
    routes.insert("/v1/packages/1.20.json".to_string(), version.into_bytes());
    routes
}

#[test]
fn match_unknown_skip_and_mismatch_verdicts() {
    let content = b"metadata parity fixture";
    let probe = TempRoot::new("probe");
    let server = TestServer::start_with(|base| server_routes(base, content));
    let base = server.base();
    let file_url = format!("{base}/files/a.bin");
    let temp = TempRoot::new("verdicts");
    let path = temp.root.join("downloads").join("a.bin");
    fs::write(&path, content).unwrap();

    let options = Options {
        metadata_base_url: base.clone(),
        metadata_verification: MetadataVerification::Auto,
        ..Options::default()
    };
    let http = HttpClient::with_config(
        Some("nodestone-test"),
        Some(Duration::from_secs(5)),
        &ProxyConfig::default(),
        &TlsConfig::default(),
    )
    .unwrap();
    let cancel = CancelHandle::new();
    let mut state = MetadataState::new();
    let outcome = state
        .verify_file(
            &options,
            &temp.root.join("store"),
            &temp.root.join("downloads"),
            &http,
            &["1.20".to_string()],
            &file_url,
            &path,
            &cancel,
        )
        .unwrap();
    assert_eq!(outcome.verdict(), VerifyVerdict::Match);
    let expected = sha1_file(&path).unwrap();
    assert_eq!(outcome.source, "1.20");
    assert_eq!(outcome.expected, expected);
    assert_eq!(outcome.actual, expected);

    let unknown = state
        .verify_file(
            &options,
            &temp.root.join("store"),
            &temp.root.join("downloads"),
            &http,
            &["1.20".to_string()],
            "https://example.invalid/not-named.bin",
            &path,
            &cancel,
        )
        .unwrap();
    assert_eq!(unknown.verdict(), VerifyVerdict::Unknown);
    assert_eq!(unknown.source, "no metadata names this URL");

    let skipped = state
        .verify_file(
            &Options {
                metadata_verification: MetadataVerification::Disabled,
                ..options.clone()
            },
            &temp.root.join("store"),
            &temp.root.join("downloads"),
            &http,
            &["1.20".to_string()],
            &file_url,
            &path,
            &cancel,
        )
        .unwrap();
    assert_eq!(skipped.verdict(), VerifyVerdict::Skipped);

    let no_ids = state
        .verify_file(
            &options,
            &temp.root.join("store"),
            &temp.root.join("downloads"),
            &http,
            &[],
            &file_url,
            &path,
            &cancel,
        )
        .unwrap();
    assert_eq!(no_ids.verdict(), VerifyVerdict::Skipped);

    // A changed file must no longer match the digest the metadata publishes.
    fs::write(&path, b"tampered contents").unwrap();
    let mismatch = state
        .verify_file(
            &options,
            &temp.root.join("store"),
            &temp.root.join("downloads"),
            &http,
            &["1.20".to_string()],
            &file_url,
            &path,
            &cancel,
        )
        .unwrap();
    assert_eq!(mismatch.verdict(), VerifyVerdict::Mismatch);
    assert_eq!(mismatch.expected, expected);
    assert_ne!(mismatch.actual, expected);
    let _ = probe;
}

#[test]
fn verification_cache_is_persisted_to_nsverify() {
    let content = b"cache fixture";
    let probe = TempRoot::new("probe-cache");
    let server = TestServer::start_with(|base| server_routes(base, content));
    let base = server.base();
    let file_url = format!("{base}/files/a.bin");
    let temp = TempRoot::new("cache");
    let downloads = temp.root.join("downloads");
    let store = temp.root.join("store");
    let path = downloads.join("a.bin");
    fs::write(&path, content).unwrap();
    let options = Options {
        metadata_base_url: base,
        metadata_verification: MetadataVerification::Auto,
        ..Options::default()
    };
    let http = HttpClient::with_config(
        Some("nodestone-test"),
        Some(Duration::from_secs(5)),
        &ProxyConfig::default(),
        &TlsConfig::default(),
    )
    .unwrap();
    let cancel = CancelHandle::new();
    let mut state = MetadataState::new();
    let outcome = state
        .verify_file(
            &options,
            &store,
            &downloads,
            &http,
            &["1.20".to_string()],
            &file_url,
            &path,
            &cancel,
        )
        .unwrap();
    assert_eq!(outcome.verdict(), VerifyVerdict::Match);
    let mut logs = Vec::new();
    state.flush(&downloads, &mut |level, message| {
        logs.push((level, message));
    });
    assert!(logs.is_empty(), "unexpected flush logs: {logs:?}");
    let cache_path = downloads.join(".nsverify.json");
    assert!(cache_path.exists());
    let text = fs::read_to_string(&cache_path).unwrap();
    assert!(text.contains("a.bin"), "cache document: {text}");
    let _ = probe;
}
