use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blake2::digest::Digest;
use blake2::Blake2b512;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

use nodestone_core::config::{Config, Options, Provider, SourceFilter};
use nodestone_core::protocol::url::nsfid_from_url;
use nodestone_core::types::{BatchItem, FileRequest, Progress, ProgressScope};
use nodestone_core::util::base64_encode;
use nodestone_core::{CancelHandle, Client};

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const ALPHA_URL: &str = "http://libraries.minecraft.net/fixture/alpha.txt";
const BETA_URL: &str = "http://piston-meta.mojang.com/fixture/beta.txt";
const ALPHA_BODY: &[u8] = b"nodestone seeding fixture: alpha\n";
const BETA_BODY: &[u8] = b"nodestone seeding fixture: beta\n";

type RouteMap = HashMap<String, (u16, Vec<u8>)>;

struct TestServer {
    addr: SocketAddr,
    routes: Arc<Mutex<RouteMap>>,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let routes: Arc<Mutex<RouteMap>> = Arc::new(Mutex::new(HashMap::new()));
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_routes = Arc::clone(&routes);
        let server_requests = Arc::clone(&requests);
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
                let request_text = String::from_utf8_lossy(&request).into_owned();
                // Ignore speculative connections that close without sending a
                // request line instead of recording them as "/".
                let Some(path) = request_text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .map(str::to_owned)
                else {
                    continue;
                };
                server_requests.lock().unwrap().push(path.clone());
                let route = server_routes
                    .lock()
                    .unwrap()
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| (404, b"not found".to_vec()));
                let (mut status, mut body) = route;
                let mut reason = if status == 200 { "OK" } else { "Not Found" };
                let mut extra_headers = String::new();
                if status == 200 {
                    let full_len = body.len();
                    if let Some((start, end)) = parse_range_header(&request_text, full_len) {
                        body = body[start..=end].to_vec();
                        status = 206;
                        reason = "Partial Content";
                        extra_headers =
                            format!("Content-Range: bytes {start}-{end}/{full_len}\r\n");
                    }
                }
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n{extra_headers}Connection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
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
            .insert(path.to_string(), (status, body));
    }

    fn recorded_paths(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

fn parse_range_header(request: &str, len: usize) -> Option<(usize, usize)> {
    let value = request.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("range").then(|| value.trim())
    })?;
    let spec = value.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: usize = start.parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if end.is_empty() {
        len - 1
    } else {
        end.parse::<usize>().ok()?.min(len - 1)
    };
    (start <= end).then_some((start, end))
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
            "nodestone-torrent-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        TempRoot(root)
    }

    fn cache(&self) -> PathBuf {
        self.0.join("cache")
    }

    fn path(&self) -> &Path {
        &self.0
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

fn torrent_manifest(base: &str, namespace: &str) -> Vec<u8> {
    torrent_manifest_with_mirrors(base, namespace, None)
}

fn torrent_manifest_with_mirrors(
    base: &str,
    namespace: &str,
    web_seed_mirrors: Option<serde_json::Value>,
) -> Vec<u8> {
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let beta_nsfid = nsfid_from_url(BETA_URL).unwrap();
    let torrent_url = format!("{base}/fixtures/seeding-fixture.torrent");
    let mut manifest = json!({
        "filetype": "nscl",
        "namespace": namespace,
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": { alpha_nsfid: TORRENT_HASH, beta_nsfid: TORRENT_HASH } },
        "assets": {
            "torrents": {
                TORRENT_HASH: {
                    "delivery": { "url": [torrent_url] }
                }
            },
            "direct_file": {}
        }
    });
    if let Some(mirrors) = web_seed_mirrors {
        manifest["web_seed_mirrors"] = mirrors;
    }
    serde_json::to_vec(&manifest).unwrap()
}

#[test]
fn get_torrent_and_engine_download_rechecks_an_existing_file() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "sandbox";
    let manifest = torrent_manifest(&base, namespace);
    server.route(
        &format!("/v012/{namespace}/latest.json"),
        200,
        manifest.clone(),
    );
    let (signature, public_key) = sign_manifest(&manifest, namespace);
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        signature.into_bytes(),
    );
    server.route("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());

    let temp = TempRoot::new("engine");
    let provider = Provider {
        namespace: namespace.to_string(),
        urls: vec![base],
        keys: vec![public_key],
        allow_legacy_signatures: false,
    };
    let config = Config {
        providers: vec![provider],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options::default(),
    };
    let client = Client::open(config).unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    let listed = client.list_torrents().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].namespace, namespace);
    assert_eq!(listed[0].torrenthash, TORRENT_HASH);

    let delivery = client.get_torrent(TORRENT_HASH).unwrap();
    assert_eq!(delivery.meta.torrenthash, TORRENT_HASH);
    assert_eq!(delivery.meta.name, "nodestone-seed-fixture");
    assert_eq!(delivery.meta.real_file_count, 2);
    assert_eq!(delivery.meta.files.len(), 4);
    assert_eq!(
        delivery.meta.files[0].rel_path,
        "libraries.minecraft.net/fixture/alpha.txt"
    );
    assert_eq!(delivery.meta.files[0].size, 33);
    assert_eq!(delivery.local_path, None);

    let target = "custom/alpha-alt.txt";
    let destination = temp.downloads().join(target);
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::write(&destination, ALPHA_BODY).unwrap();

    let requests = vec![FileRequest {
        nsfid_or_url: ALPHA_URL.to_string(),
        target_path: Some(target.to_string()),
    }];
    let frames: Arc<Mutex<Vec<Progress>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    let outcome = client
        .download_files(
            &requests,
            Some(&mut move |progress| captured.lock().unwrap().push(progress)),
            Some(CancelHandle::new()),
        )
        .unwrap();
    assert_eq!(outcome.results.len(), 1, "{outcome:?}");
    let BatchItem::File(file) = &outcome.results[0] else {
        panic!("expected a downloaded file, got {:?}", outcome.results[0]);
    };
    assert_eq!(file.nsfid, nsfid_from_url(ALPHA_URL).unwrap());
    assert_eq!(file.local_path, destination.to_string_lossy());
    assert_eq!(file.torrenthash.as_deref(), Some(TORRENT_HASH));
    assert_eq!(std::fs::read(&destination).unwrap(), ALPHA_BODY);

    let frames = frames.lock().unwrap();
    assert!(!frames.is_empty());
    assert!(frames
        .windows(2)
        .all(|pair| pair[0].bytes_done <= pair[1].bytes_done));
    let last = frames.last().unwrap();
    assert_eq!(last.scope, ProgressScope::Batch);
    assert!(last.terminal);
    assert_eq!(last.files_done, 1);
    assert_eq!(last.bytes_done, 33);
}

#[test]
fn list_torrents_attributes_each_torrent_to_its_namespace() {
    let server = TestServer::start();
    let base = server.base();
    let fabric_hash = "b".repeat(64);
    let alpha_nsfid = nsfid_from_url(ALPHA_URL).unwrap();
    let minecraft_manifest = json!({
        "filetype": "nscl",
        "namespace": "minecraft",
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": { alpha_nsfid.clone(): TORRENT_HASH } },
        "assets": {
            "torrents": {
                TORRENT_HASH: { "delivery": { "url": [format!("{base}/fixtures/shared.torrent")] } }
            },
            "direct_file": {}
        }
    });
    let mut fabric_manifest = json!({
        "filetype": "nscl",
        "namespace": "modloader_fabric",
        "revision": 1,
        "generatedBy": "nodestone-test",
        "generateDate": "2026-01-01T00:00:00Z",
        "nsci": { "raw_kv": { alpha_nsfid: fabric_hash.as_str() } },
        "assets": {
            "torrents": {
                // The same torrent in both namespaces: it must be listed once,
                // under the first namespace that carries it.
                TORRENT_HASH: { "delivery": { "url": [format!("{base}/fixtures/shared.torrent")] } }
            },
            "direct_file": {}
        }
    });
    fabric_manifest["assets"]["torrents"][fabric_hash.as_str()] =
        json!({ "delivery": { "url": [format!("{base}/fixtures/fabric.torrent")] } });

    let minecraft_bytes = serde_json::to_vec(&minecraft_manifest).unwrap();
    let fabric_bytes = serde_json::to_vec(&fabric_manifest).unwrap();
    let (minecraft_sig, public_key) = sign_manifest(&minecraft_bytes, "minecraft");
    let (fabric_sig, fabric_key) = sign_manifest(&fabric_bytes, "modloader_fabric");
    assert_eq!(public_key, fabric_key);
    server.route("/v012/minecraft/latest.json", 200, minecraft_bytes);
    server.route(
        "/v012/minecraft/latest.json.1.minisig",
        200,
        minecraft_sig.into_bytes(),
    );
    server.route("/v012/modloader_fabric/latest.json", 200, fabric_bytes);
    server.route(
        "/v012/modloader_fabric/latest.json.1.minisig",
        200,
        fabric_sig.into_bytes(),
    );

    let temp = TempRoot::new("namespaces");
    let config = Config {
        providers: vec![
            Provider {
                namespace: "minecraft".to_string(),
                urls: vec![base.clone()],
                keys: vec![public_key.clone()],
                allow_legacy_signatures: false,
            },
            Provider {
                namespace: "modloader_fabric".to_string(),
                urls: vec![base],
                keys: vec![public_key],
                allow_legacy_signatures: false,
            },
        ],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options::default(),
    };
    let client = Client::open(config).unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);

    let listed = client.list_torrents().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].namespace, "minecraft");
    assert_eq!(listed[0].torrenthash, TORRENT_HASH);
    assert_eq!(listed[1].namespace, "modloader_fabric");
    assert_eq!(listed[1].torrenthash, fabric_hash);
}

#[test]
fn manifest_web_seed_mirrors_are_used_for_engine_downloads() {
    let server = TestServer::start();
    let base = server.base();
    let namespace = "mirror-download";
    // `from = "fixture/"` strips the mount prefix, so the mirror base gets
    // only the tail below the mount point.
    server.route("/mirror-alpha/alpha.txt", 200, ALPHA_BODY.to_vec());
    let manifest = torrent_manifest_with_mirrors(
        &base,
        namespace,
        Some(json!({
            "libraries.minecraft.net": [{
                "from": "fixture/",
                "to": ["${PROVIDER_URL}/mirror-alpha"]
            }]
        })),
    );
    server.route(
        &format!("/v012/{namespace}/latest.json"),
        200,
        manifest.clone(),
    );
    let (signature, public_key) = sign_manifest(&manifest, namespace);
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        signature.into_bytes(),
    );
    server.route("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());

    let temp = TempRoot::new("mirror-download");
    let provider = Provider {
        namespace: namespace.to_string(),
        urls: vec![base],
        keys: vec![public_key],
        allow_legacy_signatures: false,
    };
    let client = Client::open(Config {
        providers: vec![provider],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options {
            source_filter: SourceFilter::MirrorOnly,
            ..Options::default()
        },
    })
    .unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    assert_eq!(client.web_seed_mirror_sources().len(), 1);

    let requests = vec![FileRequest {
        nsfid_or_url: ALPHA_URL.to_string(),
        target_path: None,
    }];
    let outcome = client
        .download_files(&requests, None, Some(CancelHandle::new()))
        .unwrap();
    assert_eq!(outcome.results.len(), 1, "{outcome:?}");
    let BatchItem::File(file) = &outcome.results[0] else {
        panic!("expected a downloaded file, got {:?}", outcome.results[0]);
    };
    assert_eq!(file.nsfid, nsfid_from_url(ALPHA_URL).unwrap());
    assert_eq!(file.torrenthash.as_deref(), Some(TORRENT_HASH));
    assert_eq!(
        PathBuf::from(&file.local_path),
        temp.downloads()
            .join("libraries.minecraft.net")
            .join("fixture")
            .join("alpha.txt")
    );
    assert_eq!(std::fs::read(&file.local_path).unwrap(), ALPHA_BODY);

    let paths = server.recorded_paths();
    assert!(
        paths.iter().any(|path| path == "/mirror-alpha/alpha.txt"),
        "the manifest mirror must serve the selected file: {paths:?}"
    );
    assert!(
        !paths.iter().any(|path| path == "/fixture/alpha.txt"),
        "mirror-only mode must not contact the origin web seed: {paths:?}"
    );
}

#[test]
fn recognizes_both_real_torrent_files() {
    assert_eq!(ALPHA_BODY.len(), 33);
    assert_eq!(BETA_BODY.len(), 32);
    assert_eq!(TORRENT.len(), 532);
}

fn seed_version_setup(temp: &TempRoot, server: &TestServer) -> (Client, PathBuf, PathBuf, PathBuf) {
    let namespace = "seed-version-test";
    let base = server.base();
    let manifest = torrent_manifest(&base, namespace);
    server.route(
        &format!("/v012/{namespace}/latest.json"),
        200,
        manifest.clone(),
    );
    let (signature, public_key) = sign_manifest(&manifest, namespace);
    server.route(
        &format!("/v012/{namespace}/latest.json.1.minisig"),
        200,
        signature.into_bytes(),
    );
    server.route("/fixtures/seeding-fixture.torrent", 200, TORRENT.to_vec());

    let provider = Provider {
        namespace: namespace.to_string(),
        urls: vec![base],
        keys: vec![public_key],
        allow_legacy_signatures: false,
    };
    let config = Config {
        providers: vec![provider],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options::default(),
    };
    let client = Client::open(config).unwrap();
    assert_eq!(client.refresh_manifest().unwrap(), 1);
    client.get_torrent(TORRENT_HASH).unwrap();

    let game_dir = temp.path().join("game");
    let version_dir = game_dir.join("versions/1.0");
    let libraries_dir = game_dir.join("libraries");
    let assets_dir = game_dir.join("assets");
    std::fs::create_dir_all(&version_dir).unwrap();
    std::fs::create_dir_all(libraries_dir.join("fixture")).unwrap();
    std::fs::create_dir_all(&assets_dir).unwrap();
    let version_document = json!({
        "id": "1.0",
        "libraries": [
            {
                "name": "test:alpha:1.0",
                "downloads": {
                    "artifact": {
                        "url": ALPHA_URL,
                        "path": "fixture/alpha.txt",
                        "size": 33
                    }
                }
            },
            {
                "name": "test:beta:1.0",
                "downloads": {
                    "artifact": {
                        "url": BETA_URL,
                        "path": "fixture/beta.txt",
                        "size": 32
                    }
                }
            }
        ]
    });
    let version_json = version_dir.join("1.0.json");
    std::fs::write(
        &version_json,
        serde_json::to_vec(&version_document).unwrap(),
    )
    .unwrap();
    std::fs::write(libraries_dir.join("fixture/alpha.txt"), ALPHA_BODY).unwrap();
    std::fs::write(libraries_dir.join("fixture/beta.txt"), BETA_BODY).unwrap();
    (client, version_json, libraries_dir, assets_dir)
}

fn wait_for_state(client: &Client, expected: nodestone_core::types::SeedState) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let statuses = client.seed_status().unwrap();
        if statuses.iter().any(|status| status.state == expected) {
            return;
        }
        if std::time::Instant::now() >= deadline {
            panic!("state {expected:?} was not reached: {statuses:?}");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn seed_version_seeds_installed_files_in_place() {
    let server = TestServer::start();
    let temp = TempRoot::new("seed-version");
    let (client, version_json, libraries_dir, assets_dir) = seed_version_setup(&temp, &server);
    let options = nodestone_core::types::SeedVersionOptions {
        version_json: version_json.to_string_lossy().into_owned(),
        seed_dir: String::new(),
        assets_dir: assets_dir.to_string_lossy().into_owned(),
        libraries_dir: libraries_dir.to_string_lossy().into_owned(),
        fetch_missing_metadata: false,
    };
    let result = client
        .seed_version(&options, Some(CancelHandle::new()))
        .unwrap();
    assert_eq!(result.version_id, "1.0");
    assert_eq!(result.torrents_added, 1);
    assert_eq!(result.torrent_hashes, vec![TORRENT_HASH.to_string()]);
    assert_eq!(result.files_seeded, 2);
    assert_eq!(result.files_missing, 0);
    assert_eq!(result.files_unknown, 0);
    assert!(result.missing.is_empty());
    assert!(result.unknown.is_empty());

    assert_eq!(
        std::fs::read(libraries_dir.join("fixture/alpha.txt")).unwrap(),
        ALPHA_BODY
    );
    assert_eq!(
        std::fs::read(libraries_dir.join("fixture/beta.txt")).unwrap(),
        BETA_BODY
    );
    wait_for_state(&client, nodestone_core::types::SeedState::Finished);
    let statuses = client.seed_status().unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].total_size, 65);
    assert_eq!(statuses[0].total_done, 65);
    assert_eq!(statuses[0].total_download, 0);
    client.stop_seed(TORRENT_HASH).unwrap();
}

#[test]
fn seed_version_respects_gate_and_reports_wrong_sized_files() {
    let server = TestServer::start();
    let temp = TempRoot::new("seed-version-gate");
    let (client, version_json, libraries_dir, assets_dir) = seed_version_setup(&temp, &server);
    let options = nodestone_core::types::SeedVersionOptions {
        version_json: version_json.to_string_lossy().into_owned(),
        seed_dir: String::new(),
        assets_dir: assets_dir.to_string_lossy().into_owned(),
        libraries_dir: libraries_dir.to_string_lossy().into_owned(),
        fetch_missing_metadata: false,
    };

    client
        .set_network_cost(nodestone_core::config::NetworkCost::Metered)
        .unwrap();
    let error = client.seed_version(&options, None).unwrap_err();
    assert_eq!(error.code, nodestone_core::error::ErrorCode::UploadDisabled);
    client
        .set_upload_policy(nodestone_core::config::UploadPolicy {
            seed_on_metered: true,
            ..client.upload_policy()
        })
        .unwrap();

    // Wrong sized file: named by the version document, but not a usable seed.
    std::fs::write(libraries_dir.join("fixture/beta.txt"), b"short").unwrap();
    let result = client.seed_version(&options, None).unwrap();
    assert_eq!(result.version_id, "1.0");
    assert_eq!(result.torrents_added, 1);
    assert_eq!(result.files_seeded, 1);
    assert_eq!(result.files_missing, 1);
    assert_eq!(result.files_unknown, 0);
    assert_eq!(
        result.missing,
        vec!["piston-meta.mojang.com/fixture/beta.txt".to_string()]
    );
    assert_eq!(
        std::fs::read(libraries_dir.join("fixture/beta.txt")).unwrap(),
        b"short"
    );
    wait_for_state(&client, nodestone_core::types::SeedState::Finished);
    let statuses = client.seed_status().unwrap();
    assert_eq!(statuses[0].total_size, 33);
    assert_eq!(statuses[0].total_download, 0);
    client.stop_seed(TORRENT_HASH).unwrap();
}
