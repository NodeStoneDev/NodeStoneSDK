//! Offline end-to-end coverage for roadmap item 6 (recovery / long-running
//! special cases) plus the cross-process restart part of item 4.
//!
//! Covered here:
//! - cross-process restart: one process downloads a direct file and seeds a
//!   torrent under a private `session_state_path`, a second process restarts
//!   offline from the same directory (cached manifest, verified local file,
//!   fastresume blob + fingerprint) and keeps seeding;
//! - a fastresume fingerprint mismatch (tampered size) forces a recheck of the
//!   already-present content, repairs the fingerprint and recreates the blob;
//! - a corrupt fastresume blob next to a still-valid fingerprint (pins the
//!   current behaviour, see the test comment for the gap);
//! - repeated client create/destroy cycles over the same state directory;
//! - the disk-full preflight (`DiskFull`) for a direct file that announces an
//!   impossible size, without writing anything;
//! - `service_seed` for a torrent whose content is missing: no metadata is
//!   fetched and the seed eventually reports `Stalled`, after which
//!   `service_seed` fails with "seeding stalled"; missing torrent files and
//!   unknown hashes are rejected up front.
//!
//! Everything talks only to loopback mock servers or local files, and every
//! wait has a bounded timeout. No test needs public network access.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blake2::digest::Digest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::Sha256;

use nodestone_core::config::{Config, Options, Provider};
use nodestone_core::error::ErrorCode;
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{BatchItem, FileRequest, Progress, ProgressScope, SeedState};
use nodestone_core::util::base64_encode;
use nodestone_core::Client;

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const ALPHA_BODY: &[u8] = b"nodestone seeding fixture: alpha\n";
const BETA_BODY: &[u8] = b"nodestone seeding fixture: beta\n";
const PAYLOAD: &[u8] = b"nodestone recovery payload: verified after a cross-process restart\n";
const PAYLOAD_URL: &str = "http://ns-recovery.invalid/recovered/payload.bin";
const HUGE_HASH: &str = "4444444444444444444444444444444444444444444444444444444444444444";
const HUGE_URL: &str = "http://ns-recovery.invalid/huge.bin";
const NAMESPACE: &str = "recns";
const DEAD_BASE: &str = "http://127.0.0.1:1";

// ---------------------------------------------------------------------------
// Local loopback HTTP mock server
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum Reply {
    Full {
        status: u16,
        body: Vec<u8>,
    },
    /// Answers with a 200 status line and a huge `Content-Length`, then closes
    /// without sending a body. Used to trigger the disk-space preflight.
    HeadersOnly {
        content_length: u64,
    },
}

struct MiniServer {
    addr: SocketAddr,
    routes: Arc<Mutex<HashMap<String, Reply>>>,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MiniServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Arc<Mutex<HashMap<String, Reply>>> = Arc::new(Mutex::new(HashMap::new()));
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
                handle_connection(stream, &server_routes, &server_log);
                if server_stop.load(Ordering::SeqCst) {
                    break;
                }
            }
        });
        MiniServer {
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
        self.routes.lock().unwrap().insert(
            path.to_string(),
            Reply::Full {
                status,
                body: body.into(),
            },
        );
    }

    fn headers_only(&self, path: &str, content_length: u64) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_string(), Reply::HeadersOnly { content_length });
    }

    fn hits(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Drop for MiniServer {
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
    routes: &Arc<Mutex<HashMap<String, Reply>>>,
    log: &Arc<Mutex<Vec<String>>>,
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
    let reply = routes
        .lock()
        .unwrap()
        .get(&target)
        .cloned()
        .unwrap_or(Reply::Full {
            status: 404,
            body: b"not found".to_vec(),
        });
    match reply {
        Reply::Full { status, body } => {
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
        Reply::HeadersOnly { content_length } => {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.flush();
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
            "nodestone-recovery-{name}-{}-{nonce}",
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

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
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

fn valid_provider_key() -> String {
    let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
    let mut public_blob = b"ED".to_vec();
    public_blob.extend_from_slice(&[7u8; 8]);
    public_blob.extend_from_slice(signing_key.verifying_key().as_bytes());
    base64_encode(&public_blob)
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

fn serve_manifest(server: &MiniServer, revision: i64, raw_kv: Value, direct_file: Value) -> String {
    let body = manifest_body(NAMESPACE, revision, raw_kv, json!({}), direct_file);
    let (signature, public_key) = sign_manifest(&body, NAMESPACE);
    let path = format!("/v012/{NAMESPACE}/latest.json");
    server.normal(&path, 200, body);
    server.normal(
        &format!("{path}.{revision}.minisig"),
        200,
        signature.into_bytes(),
    );
    public_key
}

/// Disjoint listen-port ranges per client, so parallel tests never fight over
/// the default 6881..6891 window.
fn next_ports() -> (i32, i32) {
    static NEXT: AtomicI32 = AtomicI32::new(0);
    let block = NEXT.fetch_add(1, Ordering::SeqCst);
    let base = 28_000 + (std::process::id() as i32 % 200) * 40;
    let start = base + block * 20;
    (start, start + 9)
}

#[allow(clippy::too_many_arguments)]
fn client_config(
    cache: &Path,
    download: &Path,
    state: &Path,
    base: &str,
    key: &str,
    ports: (i32, i32),
    fail_fast: Option<bool>,
    stall_timeout_seconds: i32,
) -> Config {
    Config {
        providers: vec![Provider {
            namespace: NAMESPACE.to_string(),
            urls: vec![base.to_string()],
            keys: vec![key.to_string()],
            allow_legacy_signatures: false,
        }],
        cache_dir: cache.to_path_buf(),
        download_dir: download.to_path_buf(),
        options: Options {
            enable_dht: Some(false),
            enable_lsd: Some(false),
            manifest_ttl_seconds: -1,
            listen_port_start: ports.0,
            listen_port_end: ports.1,
            session_state_path: Some(state.to_path_buf()),
            fail_fast,
            stall_timeout_seconds,
            ..Options::default()
        },
    }
}

fn fingerprint_path(state: &Path, hash: &str) -> PathBuf {
    state
        .join("fastresume")
        .join(format!("{hash}.fingerprint.json"))
}

fn resume_path(state: &Path, hash: &str) -> PathBuf {
    state.join("fastresume").join(format!("{hash}.resume"))
}

// ---------------------------------------------------------------------------
// Child-process helper: re-enters this test binary in a private process
// ---------------------------------------------------------------------------

fn env_var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing child environment variable {name}"))
}

fn env_ports() -> (i32, i32) {
    let start: i32 = env_var("NSE_RECOVERY_PORT_START").parse().unwrap();
    let end: i32 = env_var("NSE_RECOVERY_PORT_END").parse().unwrap();
    (start, end)
}

fn child_wait_finished(client: &Client, hash: &str, timeout: Duration) {
    assert!(
        wait_for(
            || client
                .seed_status()
                .map(|statuses| {
                    statuses.iter().any(|status| {
                        status.torrenthash == hash && status.state == SeedState::Finished
                    })
                })
                .unwrap_or(false),
            timeout,
        ),
        "child: seeding {hash} did not finish within {timeout:?}; status={:?}",
        client.seed_status()
    );
}

/// Runs only when the parent re-enters the test binary with
/// `NSE_RECOVERY_PHASE` set; under a normal `cargo test` run this is a no-op.
#[test]
fn recovery_child_entry() {
    let Ok(phase) = std::env::var("NSE_RECOVERY_PHASE") else {
        return;
    };
    let root = PathBuf::from(env_var("NSE_RECOVERY_ROOT"));
    let key = env_var("NSE_RECOVERY_KEY");
    let ports = env_ports();
    let base = std::env::var("NSE_RECOVERY_BASE").unwrap_or_else(|_| DEAD_BASE.to_string());
    let cache = root.join("cache");
    let download = root.join("download");
    let state = root.join("state");
    let seed_layout = root.join("seed-layout");
    let torrent_path = root.join("fixture.torrent");
    let payload_path = download.join("recovered").join("payload.bin");
    let requests = vec![FileRequest {
        nsfid_or_url: PAYLOAD_URL.to_string(),
        target_path: Some("recovered/payload.bin".to_string()),
    }];

    match phase.as_str() {
        "first" => {
            let client = Client::open(client_config(
                &cache,
                &download,
                &state,
                &base,
                &key,
                ports,
                Some(false),
                30,
            ))
            .unwrap();
            assert_eq!(client.refresh_manifest().unwrap(), 1);
            let outcome = client.download_files(&requests, None, None).unwrap();
            assert_eq!(outcome.failures().count(), 0, "{outcome:?}");
            assert_eq!(std::fs::read(&payload_path).unwrap(), PAYLOAD);
            let hash = client
                .seed_torrent(
                    torrent_path.to_str().unwrap(),
                    Some(seed_layout.to_str().unwrap()),
                )
                .unwrap();
            assert_eq!(hash, TORRENT_HASH);
            child_wait_finished(&client, TORRENT_HASH, Duration::from_secs(20));
            client.shutdown();
            println!("NSE_RECOVERY_FIRST=ok");
        }
        "recover" => {
            // No manifest server: everything must come from the cached store
            // and the existing files under the same state directory.
            let client = Client::open(client_config(
                &cache,
                &download,
                &state,
                &base,
                &key,
                ports,
                Some(false),
                30,
            ))
            .unwrap();
            assert_eq!(client.provider_revision(NAMESPACE).unwrap(), 1);
            let outcome = client.download_files(&requests, None, None).unwrap();
            assert_eq!(outcome.failures().count(), 0, "{outcome:?}");
            assert_eq!(outcome.results.len(), 1);
            match &outcome.results[0] {
                BatchItem::File(file) => {
                    assert_eq!(PathBuf::from(&file.local_path), payload_path);
                    assert_eq!(std::fs::read(&file.local_path).unwrap(), PAYLOAD);
                }
                other => panic!("expected the recovered file, got {other:?}"),
            }
            let hash = client
                .seed_torrent(
                    torrent_path.to_str().unwrap(),
                    Some(seed_layout.to_str().unwrap()),
                )
                .unwrap();
            assert_eq!(hash, TORRENT_HASH);
            child_wait_finished(&client, TORRENT_HASH, Duration::from_secs(20));
            assert_eq!(
                client.seed_state(TORRENT_HASH).unwrap(),
                SeedState::Finished
            );
            client.shutdown();
            println!("NSE_RECOVERY_RECOVER=ok");
        }
        "seed_attempt" => {
            let client = Client::open(client_config(
                &cache,
                &download,
                &state,
                &base,
                &key,
                ports,
                Some(false),
                30,
            ))
            .unwrap();
            let result = client.seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_layout.to_str().unwrap()),
            );
            match result {
                Ok(hash) => {
                    child_wait_finished(&client, &hash, Duration::from_secs(20));
                    println!("NSE_RECOVERY_SEED=ok:{hash}");
                }
                Err(error) => {
                    println!("NSE_RECOVERY_SEED=err:{:?}:{}", error.code, error.message);
                }
            }
            client.shutdown();
        }
        other => panic!("unknown recovery child phase {other}"),
    }
}

fn run_child(
    phase: &str,
    root: &Path,
    key: &str,
    base: Option<&str>,
    ports: (i32, i32),
    timeout: Duration,
) -> String {
    let exe = std::env::current_exe().expect("current test executable");
    let mut command = Command::new(exe);
    command
        .args([
            "--exact",
            "recovery_child_entry",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("NSE_RECOVERY_PHASE", phase)
        .env("NSE_RECOVERY_ROOT", root)
        .env("NSE_RECOVERY_KEY", key)
        .env("NSE_RECOVERY_PORT_START", ports.0.to_string())
        .env("NSE_RECOVERY_PORT_END", ports.1.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match base {
        Some(base) => {
            command.env("NSE_RECOVERY_BASE", base);
        }
        None => {
            command.env_remove("NSE_RECOVERY_BASE");
        }
    }
    let mut child = command.spawn().expect("spawn recovery child");
    let started = Instant::now();
    loop {
        match child.try_wait().expect("poll recovery child") {
            Some(status) => {
                let output = child.wait_with_output().expect("collect recovery child");
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                assert!(
                    status.success(),
                    "recovery child phase {phase} failed ({status})\nstdout:\n{stdout}\nstderr:\n{stderr}"
                );
                return stdout;
            }
            None => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let output = child.wait_with_output().expect("collect killed child");
                    panic!(
                        "recovery child phase {phase} timed out after {timeout:?}\nstdout:\n{}\nstderr:\n{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn seed_line(stdout: &str) -> &str {
    // libtest prints "test recovery_child_entry ... " without a newline before
    // captured test output, so the marker can share a line with that prefix.
    let start = stdout
        .find("NSE_RECOVERY_SEED=")
        .unwrap_or_else(|| panic!("no seed marker in child output:\n{stdout}"));
    let rest = &stdout[start..];
    let end = rest.find('\n').unwrap_or(rest.len());
    &rest[..end]
}

// ---------------------------------------------------------------------------
// 1. Cross-process restart recovery and fastresume fingerprint mismatch
// ---------------------------------------------------------------------------

#[test]
fn cross_process_restart_recovers_and_fingerprint_mismatch_rechecks() {
    let temp = TempRoot::new("restart");
    let root = temp.path();
    std::fs::write(root.join("fixture.torrent"), TORRENT).unwrap();
    write_seed_content(&root.join("seed-layout"));

    let server = MiniServer::start();
    let base = server.base();
    let payload_hash = sha256_hex(PAYLOAD);
    let nsfid = nsfid_from_url(PAYLOAD_URL).unwrap();
    let key = serve_manifest(
        &server,
        1,
        json!({ nsfid: payload_hash }),
        json!({
            payload_hash: {
                "size": PAYLOAD.len(),
                "delivery": { "url": [format!("{base}/files/payload.bin")] }
            }
        }),
    );
    server.normal("/files/payload.bin", 200, PAYLOAD.to_vec());

    let ports = next_ports();
    let first = run_child(
        "first",
        root,
        &key,
        Some(&base),
        ports,
        Duration::from_secs(60),
    );
    assert!(first.contains("NSE_RECOVERY_FIRST=ok"), "{first}");

    let payload_path = root.join("download").join("recovered").join("payload.bin");
    assert_eq!(std::fs::read(&payload_path).unwrap(), PAYLOAD);
    let state = root.join("state");
    let fingerprint = fingerprint_path(&state, TORRENT_HASH);
    let resume = resume_path(&state, TORRENT_HASH);
    assert!(
        fingerprint.is_file(),
        "the first process must persist the seeding fingerprint"
    );
    assert!(
        resume.is_file(),
        "the first process must persist the fastresume blob"
    );
    assert!(
        std::fs::metadata(&resume).unwrap().len() > 0,
        "the fastresume blob must not be empty"
    );
    let original: Value = serde_json::from_slice(&std::fs::read(&fingerprint).unwrap()).unwrap();
    assert_eq!(original["torrenthash"], TORRENT_HASH);
    let files = original["files"]
        .as_array()
        .expect("fingerprint files array");
    assert_eq!(files.len(), 2, "both fixture files must be fingerprinted");
    assert!(files.iter().any(|file| file["size"] == ALPHA_BODY.len()));
    assert!(files.iter().any(|file| file["size"] == BETA_BODY.len()));
    // The manifest server is gone: the second process must restart entirely
    // offline from the cached manifest, the session state directory and the
    // already-downloaded file.
    drop(server);
    let ports = next_ports();
    let recovered = run_child("recover", root, &key, None, ports, Duration::from_secs(60));
    assert!(recovered.contains("NSE_RECOVERY_RECOVER=ok"), "{recovered}");
    assert_eq!(std::fs::read(&payload_path).unwrap(), PAYLOAD);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&fingerprint).unwrap()).unwrap(),
        original,
        "a matching fingerprint must be kept untouched across a restart"
    );
    let resume_after = std::fs::read(&resume).unwrap();
    assert!(
        resume_after.starts_with(b"d") && resume_after.len() > 16,
        "the restarted process must keep a bencoded libtorrent fastresume blob"
    );
    assert_eq!(
        std::fs::read(root.join("seed-layout/libraries.minecraft.net/fixture/alpha.txt")).unwrap(),
        ALPHA_BODY
    );
    assert_eq!(
        std::fs::read(root.join("seed-layout/piston-meta.mojang.com/fixture/beta.txt")).unwrap(),
        BETA_BODY
    );

    // Tamper with the fingerprint (a size that no longer matches the file on
    // disk). The next process must treat the resume blob as stale, recheck the
    // existing content instead of trusting the resume, repair the fingerprint
    // and recreate the fastresume blob on shutdown.
    let mut tampered = original.clone();
    let recorded = tampered["files"][0]["size"].as_u64().unwrap();
    tampered["files"][0]["size"] = json!(recorded + 7);
    let tampered_bytes = serde_json::to_vec_pretty(&tampered).unwrap();
    std::fs::write(&fingerprint, &tampered_bytes).unwrap();

    let ports = next_ports();
    let rechecked = run_child("recover", root, &key, None, ports, Duration::from_secs(60));
    assert!(rechecked.contains("NSE_RECOVERY_RECOVER=ok"), "{rechecked}");
    assert_eq!(std::fs::read(&payload_path).unwrap(), PAYLOAD);
    let repaired: Value = serde_json::from_slice(&std::fs::read(&fingerprint).unwrap()).unwrap();
    assert_eq!(
        repaired, original,
        "the mismatch must be repaired from the actual file metadata"
    );
    assert_ne!(std::fs::read(&fingerprint).unwrap(), tampered_bytes);
    assert_eq!(
        std::fs::read(root.join("seed-layout/libraries.minecraft.net/fixture/alpha.txt")).unwrap(),
        ALPHA_BODY,
        "the recheck must not modify the seeded content"
    );
    assert!(
        resume.is_file(),
        "shutdown after the recheck recreates the blob"
    );
    assert!(std::fs::metadata(&resume).unwrap().len() > 0);
}

// ---------------------------------------------------------------------------
// 2. Corrupt fastresume blob next to a still-valid fingerprint
// ---------------------------------------------------------------------------

#[test]
fn corrupt_resume_blob_with_valid_fingerprint_falls_back_to_recheck() {
    let temp = TempRoot::new("corrupt-resume");
    let root = temp.path();
    std::fs::write(root.join("fixture.torrent"), TORRENT).unwrap();
    write_seed_content(&root.join("seed-layout"));
    let key = valid_provider_key();
    let state = root.join("state");
    let resume = resume_path(&state, TORRENT_HASH);
    let fingerprint = fingerprint_path(&state, TORRENT_HASH);

    let first = run_child(
        "seed_attempt",
        root,
        &key,
        None,
        next_ports(),
        Duration::from_secs(60),
    );
    assert!(
        seed_line(&first).starts_with("NSE_RECOVERY_SEED=ok:"),
        "{first}"
    );
    assert!(fingerprint.is_file());
    assert!(resume.is_file());

    // Keep the fingerprint valid but destroy the resume data it guards.
    std::fs::write(&resume, b"this is not a libtorrent fastresume blob").unwrap();
    let second = run_child(
        "seed_attempt",
        root,
        &key,
        None,
        next_ports(),
        Duration::from_secs(60),
    );
    let line = seed_line(&second).to_string();
    assert!(line.starts_with("NSE_RECOVERY_SEED=ok:"), "{line}");
    assert!(
        fingerprint.is_file(),
        "the fingerprint is rewritten after retry"
    );
    let repaired = std::fs::read(&resume).unwrap();
    assert!(
        !repaired.is_empty() && repaired != b"this is not a libtorrent fastresume blob",
        "shutdown after the recheck recreates the resume blob"
    );
}

// ---------------------------------------------------------------------------
// 3. Repeated client create/destroy cycles over one state directory
// ---------------------------------------------------------------------------

#[test]
fn repeated_client_create_destroy_is_stable() {
    let temp = TempRoot::new("repeat");
    let root = temp.path();
    let torrent_path = root.join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();
    let seed_layout = root.join("seed-layout");
    write_seed_content(&seed_layout);
    let cache = root.join("cache");
    let download = root.join("download");
    let state = root.join("state");
    let key = valid_provider_key();

    for iteration in 1..=4 {
        let client = Client::open(client_config(
            &cache,
            &download,
            &state,
            DEAD_BASE,
            &key,
            next_ports(),
            Some(false),
            30,
        ))
        .unwrap();
        let hash = client
            .seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_layout.to_str().unwrap()),
            )
            .unwrap();
        assert_eq!(hash, TORRENT_HASH, "iteration {iteration}");
        assert!(
            wait_for(
                || client
                    .seed_status()
                    .map(|statuses| statuses.iter().any(|status| {
                        status.torrenthash == TORRENT_HASH && status.state == SeedState::Finished
                    }))
                    .unwrap_or(false),
                Duration::from_secs(15),
            ),
            "iteration {iteration}: seeding did not finish; status={:?}",
            client.seed_status()
        );
        assert_eq!(
            client.seed_state(TORRENT_HASH).unwrap(),
            SeedState::Finished,
            "iteration {iteration}"
        );
        if iteration % 2 == 1 {
            // Alternating stop_seed() exercises the cleanup path (it discards
            // the fingerprint and fastresume blob) before the next cycle.
            client.stop_seed(TORRENT_HASH).unwrap();
            assert_eq!(client.seed_status().unwrap().len(), 0);
            assert!(!fingerprint_path(&state, TORRENT_HASH).exists());
            assert!(!resume_path(&state, TORRENT_HASH).exists());
        }
        client.shutdown();
        drop(client);
    }

    // The final iteration (even) shut down without stopping the seed, so both
    // fastresume artifacts and the original seeded content are still intact.
    assert!(fingerprint_path(&state, TORRENT_HASH).is_file());
    assert!(resume_path(&state, TORRENT_HASH).is_file());
    assert_eq!(
        std::fs::read(seed_layout.join("libraries.minecraft.net/fixture/alpha.txt")).unwrap(),
        ALPHA_BODY
    );
    assert_eq!(
        std::fs::read(seed_layout.join("piston-meta.mojang.com/fixture/beta.txt")).unwrap(),
        BETA_BODY
    );
}

// ---------------------------------------------------------------------------
// 4. Disk-full preflight
// ---------------------------------------------------------------------------

#[test]
fn disk_full_preflight_reports_diskfull_without_writing_files() {
    let temp = TempRoot::new("disk-full");
    let root = temp.path();
    let server = MiniServer::start();
    let base = server.base();
    let expected_free_failure = "not enough free disk space";
    let huge = 1u64 << 50; // 1 PiB: larger than any test volume.
    let nsfid = nsfid_from_url(HUGE_URL).unwrap();
    let key = serve_manifest(
        &server,
        1,
        json!({ nsfid: HUGE_HASH }),
        json!({
            HUGE_HASH: {
                "size": huge as i64,
                "delivery": { "url": [format!("{base}/files/huge.bin")] }
            }
        }),
    );
    server.headers_only("/files/huge.bin", huge);

    let requests = vec![FileRequest {
        nsfid_or_url: HUGE_URL.to_string(),
        target_path: Some("huge.bin".to_string()),
    }];

    // fail_fast=false: the failure is reported per item with the public code.
    let cache = root.join("cache-a");
    let download = root.join("download");
    let client = Client::open(client_config(
        &cache,
        &download,
        &root.join("state"),
        &base,
        &key,
        next_ports(),
        Some(false),
        30,
    ))
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let outcome = client.download_files(&requests, None, None).unwrap();
    assert_eq!(outcome.results.len(), 1, "{outcome:?}");
    match &outcome.results[0] {
        BatchItem::Failure(failure) => {
            assert_eq!(failure.code, ErrorCode::DiskFull as i32, "{failure:?}");
            assert_eq!(failure.code_name, "DiskFull");
            assert!(
                failure.message.contains(expected_free_failure),
                "{}",
                failure.message
            );
            assert_eq!(failure.input, HUGE_URL);
        }
        other => panic!("expected a DiskFull failure, got {other:?}"),
    }
    assert_eq!(outcome.failure_count(), 1);
    assert!(!outcome.is_total_success());
    assert!(
        !download.join("huge.bin").exists(),
        "no file may be created"
    );
    assert!(
        !download.join("huge.bin.part").exists(),
        "the partial file must be cleaned up"
    );

    // fail_fast=true: the same failure aborts the batch.
    let client_ff = Client::open(client_config(
        &root.join("cache-b"),
        &download.join("ff"),
        &root.join("state-b"),
        &base,
        &key,
        next_ports(),
        Some(true),
        30,
    ))
    .unwrap();
    assert_eq!(client_ff.refresh_manifest().unwrap(), 1);
    let error = client_ff
        .download_files(&requests, None, None)
        .expect_err("DiskFull must abort a fail_fast batch");
    assert_eq!(error.code, ErrorCode::DiskFull, "{error:?}");
    assert!(
        error.message.contains(expected_free_failure),
        "{}",
        error.message
    );
    assert!(!download.join("ff").join("huge.bin").exists());
    assert!(server.hits().iter().any(|hit| hit == "/files/huge.bin"));
}

// ---------------------------------------------------------------------------
// 5. service_seed without progress: metadata/file failures and stall state
// ---------------------------------------------------------------------------

#[test]
fn service_seed_stalls_without_progress_and_rejects_unknown_seeds() {
    let temp = TempRoot::new("seed-stall");
    let root = temp.path();
    let torrent_path = root.join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();
    // The torrent is known but none of its files exist, and no peer or mirror
    // can supply them: seeding is added as an incomplete torrent that can
    // never make progress.
    let empty_seed = root.join("empty-seed");
    std::fs::create_dir_all(&empty_seed).unwrap();
    let key = valid_provider_key();

    let client = Client::open(client_config(
        &root.join("cache"),
        &root.join("download"),
        &root.join("state"),
        DEAD_BASE,
        &key,
        next_ports(),
        Some(false),
        2, // stall_timeout_seconds drives the seed stall window
    ))
    .unwrap();

    // Missing metadata (no torrent file on disk) is rejected before touching
    // the engine.
    let missing = root.join("does-not-exist.torrent");
    let error = client
        .seed_torrent(missing.to_str().unwrap(), None)
        .expect_err("a missing torrent file must be rejected");
    assert_eq!(error.code, ErrorCode::TorrentUnavailable, "{error:?}");
    assert!(
        error.message.contains("torrent file not found"),
        "{}",
        error.message
    );

    // service_seed for a hash that was never added is rejected up front.
    let unknown = "0".repeat(64);
    let error = client
        .service_seed(&unknown, None, None)
        .expect_err("an unknown seed must be rejected");
    assert_eq!(error.code, ErrorCode::TorrentUnavailable, "{error:?}");
    assert!(
        error.message.contains("torrent is not being seeded"),
        "{}",
        error.message
    );
    let error = client
        .service_seed_for(&unknown, 1_000, None, None)
        .expect_err("service_seed_for must reject an unknown seed too");
    assert_eq!(error.code, ErrorCode::TorrentUnavailable, "{error:?}");

    let hash = client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(empty_seed.to_str().unwrap()),
        )
        .unwrap();
    assert_eq!(hash, TORRENT_HASH);

    let frames: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    let started = Instant::now();
    let status = client
        .service_seed_for(
            TORRENT_HASH,
            10_000,
            Some(&mut move |progress| {
                captured.lock().unwrap().push(progress);
            }),
            None,
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(
        status.state,
        SeedState::Stalled,
        "a seed with missing content and no peers must stall: {status:?}"
    );
    assert_eq!(status.torrenthash, TORRENT_HASH);
    assert!(
        elapsed >= Duration::from_millis(1_000),
        "the stall must wait for the configured window, not fire immediately: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "service_seed_for must return once the seed is terminal: {elapsed:?}"
    );
    let frames = frames.lock().unwrap();
    let last = frames
        .last()
        .expect("service_seed_for emits a terminal frame");
    assert!(last.terminal, "{last:?}");
    assert_eq!(last.scope, ProgressScope::Seed);
    assert_eq!(last.torrent_count, 1);
    drop(frames);

    assert_eq!(client.seed_state(TORRENT_HASH).unwrap(), SeedState::Stalled);

    // A blocking service call reports the stalled seed as an engine failure
    // with the hash in the message.
    let error = client
        .service_seed(TORRENT_HASH, None, None)
        .expect_err("a stalled seed must fail service_seed");
    assert_eq!(error.code, ErrorCode::DownloadFailed, "{error:?}");
    assert!(
        error.message.contains("seeding stalled") && error.message.contains(TORRENT_HASH),
        "{}",
        error.message
    );

    client.shutdown();
}
