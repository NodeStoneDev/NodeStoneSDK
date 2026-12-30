//! Integration tests for the private libtorrent engine wrapper.
//!
//! The fixture `tests/fixtures/nse-fixture.torrent` is a v1-only, trackerless
//! torrent with two files (docs/hello.txt, data/blob.bin). It was generated
//! offline from content that this test reconstructs byte for byte, so a
//! complete loopback download only needs the loopback interface.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nodestone_engine::{
    engine_abi_version, libtorrent_version, parse_torrent, probe_network_cost, AddTorrentOptions,
    EngineError, MagnetOptions, NatTraversal, NetworkCost, ProxyMode, RuntimeSettings, Session,
    SessionConfig, TorrentId, TorrentInfo, TorrentState, TorrentStatus, WebSeedMirrorHost,
    WebSeedMirrorMount,
};

const TORRENT: &[u8] = include_bytes!("fixtures/nse-fixture.torrent");
/// Nodestone (NCP) v2 fixture shared with the format tests: two files under
/// the `libraries.minecraft.net` and `piston-meta.mojang.com` origin hosts.
const NS_FIXTURE_TORRENT: &[u8] =
    include_bytes!("../../nodestone-core/tests/fixtures/seeding-fixture.torrent");
const NS_ALPHA: &[u8] = b"nodestone seeding fixture: alpha\n";
const NS_BETA: &[u8] = b"nodestone seeding fixture: beta\n";
const FIXTURE_NAME: &str = "nse-fixture";
const FIXTURE_HASH_V1: &str = "6c2a7d4b4887980451d5d7a34e65d191a31dc356";
const HELLO: &[u8] = b"Hello from the nodestone-engine fixture.\n";
const BLOB_LEN: usize = 20_000;
const PIECE_LENGTH: usize = 16_384;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
static NEXT_PORT_BLOCK: AtomicU16 = AtomicU16::new(0);

fn blob_byte(index: usize) -> u8 {
    ((index * 7 + 3) & 0xff) as u8
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!(
            "nse-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// A disjoint 32-port block per session, randomised once per test process so
/// simultaneous `cargo test` invocations rarely collide with each other.
fn port_range() -> (u16, u16) {
    static BASE: OnceLock<u16> = OnceLock::new();
    let base = *BASE.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        20_000 + ((nanos % 200) as u16) * 100
    });
    let block = NEXT_PORT_BLOCK.fetch_add(1, Ordering::SeqCst);
    let start = base + block * 40;
    (start, start + 30)
}

fn base_config(root: &Path) -> SessionConfig {
    let (start, end) = port_range();
    SessionConfig {
        download_dir: root.join("download"),
        listen_port_start: start,
        listen_port_end: end,
        enable_dht: false,
        enable_lsd: false,
        proxy_mode: ProxyMode::Disabled,
        nat_traversal: NatTraversal::Off,
        ..SessionConfig::default()
    }
}

fn runtime_defaults() -> RuntimeSettings {
    RuntimeSettings {
        user_agent: None,
        enable_dht: false,
        enable_lsd: false,
        download_rate_limit: 0,
        enable_peers: true,
        enable_web_seeds: true,
        enable_trackers: true,
        upload_blocked: false,
        source_filter: 0,
        max_web_seed_connections: 0,
        web_seed_stall_timeout_seconds: 15,
        web_seed_stall_rate_bytes: 1,
        web_seed_dwell_seconds: 8,
        web_seed_stall_limit: 24,
        connections_limit: 0,
        nat_traversal: NatTraversal::Off,
    }
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut condition: F) -> bool {
    let start = Instant::now();
    loop {
        if condition() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn write_content(dir: &Path) {
    let hello_path = dir.join(FIXTURE_NAME).join("docs").join("hello.txt");
    fs::create_dir_all(hello_path.parent().unwrap()).unwrap();
    let mut hello = fs::File::create(&hello_path).unwrap();
    hello.write_all(HELLO).unwrap();
    drop(hello);

    let blob_path = dir.join(FIXTURE_NAME).join("data").join("blob.bin");
    fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
    let mut blob = fs::File::create(&blob_path).unwrap();
    let bytes: Vec<u8> = (0..BLOB_LEN).map(blob_byte).collect();
    blob.write_all(&bytes).unwrap();
}

fn read_content(dir: &Path) {
    let hello_path = dir.join(FIXTURE_NAME).join("docs").join("hello.txt");
    let blob_path = dir.join(FIXTURE_NAME).join("data").join("blob.bin");
    // libtorrent reports completion before its disk thread necessarily has
    // materialised every file, especially on Windows. Wait for both files at
    // their final sizes instead of only checking hello.txt first.
    let materialised = wait_until(Duration::from_secs(10), || {
        let hello_ready = fs::metadata(&hello_path)
            .map(|m| m.is_file() && m.len() == HELLO.len() as u64)
            .unwrap_or(false);
        let blob_ready = fs::metadata(&blob_path)
            .map(|m| m.is_file() && m.len() == BLOB_LEN as u64)
            .unwrap_or(false);
        hello_ready && blob_ready
    });
    assert!(
        materialised,
        "leecher files never materialised: hello={:?} blob={:?}",
        fs::metadata(&hello_path).ok().map(|m| m.len()),
        fs::metadata(&blob_path).ok().map(|m| m.len())
    );
    let hello = fs::read(&hello_path).unwrap();
    assert_eq!(hello, HELLO, "hello.txt content");
    let expected_blob: Vec<u8> = (0..BLOB_LEN).map(blob_byte).collect();
    // The file reaches its full length before libtorrent's disk thread has
    // necessarily written every piece, especially on loaded CI runners.
    let blob_ready = wait_until(Duration::from_secs(10), || {
        fs::read(&blob_path)
            .map(|blob| blob == expected_blob)
            .unwrap_or(false)
    });
    assert!(
        blob_ready,
        "blob.bin content did not match before the deadline"
    );
}

/// A loopback HTTP server that serves the two NCP fixture files from mirror
/// routes and honours byte ranges (libtorrent web seeds use ranged requests).
struct MirrorServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    peak_connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl MirrorServer {
    fn start() -> MirrorServer {
        MirrorServer::start_with_delay(Duration::ZERO)
    }

    fn start_with_delay(response_delay: Duration) -> MirrorServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mirror server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("mirror server address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let active_connections = Arc::new(AtomicUsize::new(0));
        let peak_connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_active = Arc::clone(&active_connections);
        let thread_peak = Arc::clone(&peak_connections);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = Arc::clone(&thread_requests);
                        let active = Arc::clone(&thread_active);
                        let peak = Arc::clone(&thread_peak);
                        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(current, Ordering::SeqCst);
                        thread::spawn(move || {
                            handle_mirror_request(stream, &requests, response_delay, &active);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        MirrorServer {
            addr,
            requests,
            peak_connections,
            stop,
            thread: Some(thread),
        }
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn peak_connections(&self) -> usize {
        self.peak_connections.load(Ordering::SeqCst)
    }
}

impl Drop for MirrorServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_mirror_request(
    mut stream: TcpStream,
    requests: &Mutex<Vec<String>>,
    response_delay: Duration,
    active: &AtomicUsize,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while request.len() < 64 * 1024 {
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
    // libtorrent may open and close speculative web-seed lane connections
    // without sending a request. Those are not HTTP requests and must not be
    // recorded as a bogus "/" path.
    let Some(target) = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(str::to_owned)
    else {
        active.fetch_sub(1, Ordering::SeqCst);
        return;
    };
    requests.lock().unwrap().push(target.clone());

    let body: &[u8] = match target.as_str() {
        "/mirror-alpha/fixture/alpha.txt" => NS_ALPHA,
        // Mount `from = "fixture"` strips that prefix from the subpath, so
        // the mirror URL keeps only the tail below the mount point.
        "/mirror-beta/beta.txt" => NS_BETA,
        _ => {
            active.fetch_sub(1, Ordering::SeqCst);
            let response =
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
            let _ = stream.write_all(response);
            let _ = stream.flush();
            return;
        }
    };

    let requested_range = text.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        let value = lower.trim().strip_prefix("range:")?.trim();
        let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
        let start: usize = start.trim().parse().ok()?;
        let end = if end.trim().is_empty() {
            body.len().saturating_sub(1)
        } else {
            end.trim().parse::<usize>().ok()?
        };
        Some((start, end))
    });

    let response = if let Some((start, end)) = requested_range {
        if start >= body.len() || start > end {
            active.fetch_sub(1, Ordering::SeqCst);
            let response = format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            return;
        }
        let end = end.min(body.len() - 1);
        let slice = &body[start..=end];
        let mut response = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
            body.len(),
            slice.len()
        )
        .into_bytes();
        response.extend_from_slice(slice);
        response
    } else {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\nContent-Type: application/octet-stream\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    };
    if !response_delay.is_zero() {
        thread::sleep(response_delay);
    }
    // Release the occupancy before the client can observe the response and
    // open its next connection, so cleanup lag is not counted as an extra
    // concurrent connection.
    active.fetch_sub(1, Ordering::SeqCst);
    let _ = stream.write_all(&response);
    let _ = stream.flush();
}

fn describe(status: &TorrentStatus) -> String {
    format!(
        "state={:?} has_metadata={} seeding={} finished={} paused={} errc={} progress={:.3} total={} done={} wanted={} wanted_done={} peers={} seeds={}",
        status.state,
        status.has_metadata,
        status.is_seeding,
        status.is_finished,
        status.is_paused,
        status.errc,
        status.progress,
        status.total,
        status.total_done,
        status.total_wanted,
        status.total_wanted_done,
        status.num_peers,
        status.num_seeds,
    )
}

#[test]
fn report_versions_and_static_assertions() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Session>();
    assert_send_sync::<TorrentInfo>();
    assert_send_sync::<TorrentId>();

    assert_eq!(engine_abi_version(), 3);
    let version = libtorrent_version();
    assert!(
        version.starts_with("2.1"),
        "unexpected libtorrent version {version:?}"
    );
}

#[test]
fn probe_network_cost_reports_platform_cost() {
    let free = probe_network_cost().expect("free probe");
    let associated = Session::probe_network_cost().expect("associated probe");
    assert!(matches!(
        free,
        NetworkCost::Unknown | NetworkCost::Unmetered | NetworkCost::Metered
    ));
    assert!(matches!(
        associated,
        NetworkCost::Unknown | NetworkCost::Unmetered | NetworkCost::Metered
    ));
    if !cfg!(windows) {
        assert_eq!(free, NetworkCost::Unknown);
        assert_eq!(associated, NetworkCost::Unknown);
    }
}

#[test]
fn parses_fixture_and_rejects_garbage() {
    let info = parse_torrent(TORRENT).expect("fixture parses");
    assert_eq!(info.name(), FIXTURE_NAME);
    assert_eq!(info.hash_v1(), Some(FIXTURE_HASH_V1));
    assert_eq!(info.hash_v2(), None);
    assert_eq!(info.total_size(), 20_041);
    assert_eq!(info.piece_length(), PIECE_LENGTH as u32);
    assert_eq!(info.num_files(), 2);

    let files = info.files().expect("files");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].index, 0);
    // libtorrent reports paths relative to the save path, so a multi-file
    // torrent's paths include the torrent's root directory name.
    assert_eq!(files[0].path, "nse-fixture/docs/hello.txt");
    assert_eq!(files[0].size, HELLO.len() as u64);
    assert_eq!(files[0].offset, 0);
    assert!(!files[0].pad_file);
    assert_eq!(files[1].index, 1);
    assert_eq!(files[1].path, "nse-fixture/data/blob.bin");
    assert_eq!(files[1].size, BLOB_LEN as u64);
    assert_eq!(files[1].offset, HELLO.len() as u64);
    assert!(!files[1].pad_file);

    let id = info.id().expect("id");
    assert_eq!(id.as_str(), FIXTURE_HASH_V1);
    assert_eq!(TorrentId::from_str(FIXTURE_HASH_V1).unwrap(), id);

    let garbage = TorrentInfo::parse(b"this is definitely not a torrent file");
    assert!(
        matches!(garbage, Err(EngineError::InvalidTorrent(_))),
        "garbage must be rejected as InvalidTorrent, got {:?}",
        garbage.err()
    );
    assert!(matches!(
        TorrentInfo::parse(b""),
        Err(EngineError::InvalidArgument(_))
    ));
    assert!(matches!(
        TorrentId::from_str("NOT-HEX"),
        Err(EngineError::InvalidArgument(_))
    ));
}

#[test]
fn session_lifecycle_and_error_mapping() {
    let temp = TempDir::new("lifecycle");
    let root = temp.path();
    // Nested directories do not exist yet: the engine has to create them.
    let download_dir = root.join("nested").join("download");
    let state_dir = root.join("nested").join("state");

    let mut config = base_config(root);
    config.download_dir = download_dir.clone();
    config.state_dir = Some(state_dir.clone());
    config.user_agent = Some("nse-test/1.0".to_owned());
    config.extra_trackers = vec!["http://127.0.0.1:1/announce".to_owned()];

    let session = Session::new(&config).expect("create session");
    assert!(download_dir.is_dir(), "download_dir must be created");
    assert!(state_dir.is_dir(), "state_dir must be created");
    let port = session.listen_port().expect("listen port");
    assert!(
        port >= config.listen_port_start && port <= config.listen_port_end,
        "unexpected listen port {port}"
    );

    // Empty torrent bytes are rejected before reaching the shim.
    let mut options = AddTorrentOptions::new(&download_dir);
    assert!(matches!(
        session.add_torrent(b"", &options),
        Err(EngineError::InvalidArgument(_))
    ));

    // Malformed torrent bytes.
    assert!(matches!(
        session.add_torrent(b"garbage bytes", &options),
        Err(EngineError::InvalidTorrent(_))
    ));

    // Unknown torrent id.
    let unknown = TorrentId::from_str(&"0".repeat(40)).unwrap();
    assert!(matches!(
        session.torrent_status(&unknown),
        Err(EngineError::NotFound(_))
    ));
    assert!(matches!(
        session.torrent_info(&unknown),
        Err(EngineError::NotFound(_))
    ));

    // Out-of-range selected file index.
    options.selected_files = Some(vec![99]);
    assert!(matches!(
        session.add_torrent(TORRENT, &options),
        Err(EngineError::OutOfRange(_))
    ));

    // Add valid torrent, then a duplicate.
    let options = AddTorrentOptions::new(&download_dir);
    let id = session.add_torrent(TORRENT, &options).expect("add torrent");
    assert_eq!(id.as_str(), FIXTURE_HASH_V1);
    assert!(matches!(
        session.add_torrent(TORRENT, &options),
        Err(EngineError::Duplicate(_))
    ));

    // Metadata export round-trips.
    let info = session.torrent_info(&id).expect("torrent info");
    assert_eq!(info.name(), FIXTURE_NAME);
    assert_eq!(info.id(), Some(id.clone()));
    let exported = session.torrent_metadata(&id).expect("export metadata");
    let reparsed = TorrentInfo::parse(&exported).expect("exported metadata parses");
    assert_eq!(reparsed.name(), FIXTURE_NAME);
    assert_eq!(reparsed.hash_v1(), Some(FIXTURE_HASH_V1));
    assert_eq!(reparsed.files().unwrap().len(), 2);
    assert_eq!(reparsed.total_size(), 20_041);

    // Priority validation.
    assert!(session.set_file_priorities(&id, None).is_ok());
    assert!(session.set_file_priorities(&id, Some(&[0, 1])).is_ok());
    assert!(session.set_file_priorities(&id, Some(&[])).is_ok());
    assert!(matches!(
        session.set_file_priorities(&id, Some(&[7])),
        Err(EngineError::OutOfRange(_))
    ));

    // Bad magnet is refused without crashing.
    assert!(session
        .add_magnet(
            "this is not a magnet link",
            &MagnetOptions::new(&download_dir)
        )
        .is_err());

    // Bad rename index.
    assert!(matches!(
        session.rename_file(&id, 99, Path::new("whatever.txt")),
        Err(EngineError::OutOfRange(_))
    ));

    // Pause / resume / status.
    session.pause_torrent(&id).expect("pause");
    assert!(
        wait_until(Duration::from_secs(5), || session
            .torrent_status(&id)
            .map(|s| s.is_paused)
            .unwrap_or(false)),
        "torrent never reported paused: {:?}",
        session.torrent_status(&id)
    );
    session.resume_torrent(&id).expect("resume");
    assert!(
        wait_until(Duration::from_secs(5), || session
            .torrent_status(&id)
            .map(|s| !s.is_paused)
            .unwrap_or(false)),
        "torrent never reported resumed: {:?}",
        session.torrent_status(&id)
    );

    // Remove, then the id is gone.
    session.remove_torrent(&id, false).expect("remove");
    assert!(matches!(
        session.torrent_status(&id),
        Err(EngineError::NotFound(_))
    ));

    // Resuming an unknown torrent is NotFound, not a crash.
    session.shutdown().expect("shutdown");
    assert!(session.shutdown().is_ok(), "shutdown must be idempotent");
    assert!(matches!(
        session.torrent_status(&id),
        Err(EngineError::NotRunning(_))
    ));
    assert!(matches!(
        session.add_torrent(TORRENT, &options),
        Err(EngineError::NotRunning(_))
    ));
    assert!(session.listen_port().is_err());
    assert!(session.set_upload_rate_limit(1024 * 1024).is_err());
}

#[test]
fn file_selection_controls_wanted_bytes() {
    let temp = TempDir::new("selection");
    let root = temp.path();
    let download_dir = root.join("download");
    let mut config = base_config(root);
    config.download_dir = download_dir.clone();
    let session = Session::new(&config).expect("session");

    // File selection at add time: only the first file is wanted. libtorrent
    // tracks wanted bytes per piece, and file 0 shares piece 0 with file 1,
    // so piece 0 (16384 bytes) is wanted.
    let mut options = AddTorrentOptions::new(&download_dir);
    options.selected_files = Some(vec![0]);
    let id = session
        .add_torrent(TORRENT, &options)
        .expect("add with selection");
    assert!(
        wait_until(Duration::from_secs(10), || session
            .torrent_status(&id)
            .map(|s| s.total_wanted == PIECE_LENGTH as u64)
            .unwrap_or(false)),
        "selecting file 0 must want piece 0 only: {:?}",
        session.torrent_status(&id)
    );

    // Selection updates after add are applied asynchronously. File 1 spans
    // both pieces, so the whole torrent is wanted again.
    session
        .set_file_priorities(&id, Some(&[1]))
        .expect("select file 1");
    assert!(
        wait_until(Duration::from_secs(10), || session
            .torrent_status(&id)
            .map(|s| s.total_wanted == 20_041)
            .unwrap_or(false)),
        "selecting file 1 must want both pieces: {:?}",
        session.torrent_status(&id)
    );

    session
        .set_file_priorities(&id, Some(&[]))
        .expect("select none");
    assert!(
        wait_until(Duration::from_secs(10), || session
            .torrent_status(&id)
            .map(|s| s.total_wanted == 0)
            .unwrap_or(false)),
        "selecting no file must want nothing: {:?}",
        session.torrent_status(&id)
    );

    session.set_file_priorities(&id, None).expect("select all");
    assert!(
        wait_until(Duration::from_secs(10), || session
            .torrent_status(&id)
            .map(|s| s.total_wanted == 20_041)
            .unwrap_or(false)),
        "selecting all files must want the whole torrent: {:?}",
        session.torrent_status(&id)
    );

    session.shutdown().expect("shutdown");
}

#[test]
fn session_defaults_match_050_contract() {
    let config = SessionConfig::default();
    assert!(config.enable_dht);
    assert!(!config.enable_lsd);
    assert_eq!(config.listen_port_start, 0);
    assert_eq!(config.max_web_seed_connections, 0);
    assert_eq!(config.web_seed_stall_timeout_seconds, 15);
    assert_eq!(config.web_seed_stall_rate_bytes, 1);
    assert_eq!(config.web_seed_dwell_seconds, 8);
    assert_eq!(config.web_seed_stall_limit, 24);
    assert_eq!(config.proxy_mode, ProxyMode::Auto);
    assert!(config.proxy_url.is_none());
    assert!(config.no_proxy.is_none());
    assert_eq!(config.nat_traversal, NatTraversal::Auto);
}

#[test]
fn nat_traversal_settings_and_port_mapping_snapshot() {
    let temp = TempDir::new("nat");
    let root = temp.path();
    let mut config = base_config(root);
    config.nat_traversal = NatTraversal::Auto;
    let session = Session::new(&config).expect("session with nat auto");
    let state = session.port_mapping().expect("port mapping snapshot");
    assert_eq!(state.nat_traversal, NatTraversal::Auto);
    assert!(matches!(
        state.transport.as_str(),
        "none" | "natpmp" | "upnp"
    ));

    let mut runtime = nodestone_engine::RuntimeSettings {
        user_agent: None,
        enable_dht: false,
        enable_lsd: false,
        download_rate_limit: 0,
        enable_peers: true,
        enable_web_seeds: true,
        enable_trackers: true,
        upload_blocked: false,
        source_filter: 0,
        max_web_seed_connections: 0,
        web_seed_stall_timeout_seconds: 15,
        web_seed_stall_rate_bytes: 1,
        web_seed_dwell_seconds: 8,
        web_seed_stall_limit: 24,
        connections_limit: 0,
        nat_traversal: NatTraversal::Upnp,
    };
    session.apply_settings(&runtime).expect("apply nat upnp");
    assert_eq!(
        session.port_mapping().expect("snapshot").nat_traversal,
        NatTraversal::Upnp
    );
    runtime.nat_traversal = NatTraversal::Off;
    session.apply_settings(&runtime).expect("apply nat off");
    assert_eq!(
        session.port_mapping().expect("snapshot").nat_traversal,
        NatTraversal::Off
    );

    let started = Instant::now();
    session.shutdown().expect("shutdown");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown with NAT took {:?}",
        started.elapsed()
    );
    assert!(matches!(
        session.port_mapping(),
        Err(EngineError::NotRunning(_))
    ));
}

#[test]
fn session_config_validates_stall_and_proxy_fields() {
    let temp = TempDir::new("config-validation");
    let root = temp.path();

    let mut config = base_config(root);
    config.proxy_mode = ProxyMode::Explicit;
    assert!(matches!(
        Session::new(&config),
        Err(EngineError::InvalidArgument(_))
    ));

    config.proxy_url = Some(String::new());
    assert!(matches!(
        Session::new(&config),
        Err(EngineError::InvalidArgument(_))
    ));

    // https:// cannot be spoken to libtorrent as a proxy transport.
    config.proxy_url = Some("https://proxy.invalid:443".to_owned());
    match Session::new(&config) {
        Err(EngineError::InvalidArgument(message)) => {
            assert!(
                message.contains("https://"),
                "unexpected message: {message}"
            )
        }
        Ok(_) => panic!("https proxy should be rejected, but session was created"),
        Err(error) => panic!("https proxy should be rejected, got {error}"),
    }

    // SOCKS5 password without a user name cannot be sent.
    config.proxy_url = Some("socks5://:secret@proxy.invalid:1080".to_owned());
    assert!(matches!(
        Session::new(&config),
        Err(EngineError::InvalidArgument(_))
    ));

    // Explicit URL and no_proxy are rejected outside explicit mode.
    let mut config = base_config(root);
    config.proxy_url = Some("http://127.0.0.1:8080".to_owned());
    assert!(matches!(
        Session::new(&config),
        Err(EngineError::InvalidArgument(_))
    ));
    let mut config = base_config(root);
    config.proxy_mode = ProxyMode::Disabled;
    config.no_proxy = Some("localhost".to_owned());
    assert!(matches!(
        Session::new(&config),
        Err(EngineError::InvalidArgument(_))
    ));

    for field in 0..4 {
        let mut config = base_config(root);
        match field {
            0 => config.web_seed_stall_timeout_seconds = -1,
            1 => config.web_seed_stall_rate_bytes = -1,
            2 => config.web_seed_dwell_seconds = -1,
            _ => config.web_seed_stall_limit = -1,
        }
        assert!(matches!(
            Session::new(&config),
            Err(EngineError::InvalidArgument(_))
        ));
    }

    // Valid explicit endpoints (http with credentials, socks5h with remote DNS).
    let mut config = base_config(root);
    config.proxy_mode = ProxyMode::Explicit;
    config.proxy_url = Some("http://user:pass@127.0.0.1:8080".to_owned());
    config.no_proxy = Some("localhost, .internal".to_owned());
    config.web_seed_stall_timeout_seconds = 20;
    config.web_seed_stall_rate_bytes = 2;
    config.web_seed_dwell_seconds = 5;
    config.web_seed_stall_limit = 9;
    let session = Session::new(&config).expect("valid http explicit proxy");
    session.shutdown().expect("shutdown");

    let mut config = base_config(root);
    config.proxy_mode = ProxyMode::Explicit;
    config.proxy_url = Some("socks5h://user:pass@127.0.0.1:1080".to_owned());
    let session = Session::new(&config).expect("valid socks5h explicit proxy");
    session.shutdown().expect("shutdown");
}

#[test]
fn auto_proxy_reads_environment_and_fails_loudly() {
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
        "https_proxy",
        "HTTPS_PROXY",
        "http_proxy",
        "HTTP_PROXY",
        "all_proxy",
        "ALL_PROXY",
        "no_proxy",
        "NO_PROXY",
    ]
    .iter()
    .map(|name| (*name, std::env::var_os(name)))
    .collect();
    let restore = || {
        for (name, value) in &saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    };

    let temp = TempDir::new("auto-proxy");
    let root = temp.path();

    // Malformed auto proxy configuration must fail, not connect directly.
    std::env::set_var("https_proxy", "https://proxy.invalid:443");
    let mut config = base_config(root);
    config.proxy_mode = ProxyMode::Auto;
    match Session::new(&config) {
        Err(EngineError::InvalidArgument(message)) => {
            assert!(
                message.contains("https://"),
                "unexpected message: {message}"
            )
        }
        Ok(_) => panic!("malformed auto proxy should fail, but session was created"),
        Err(error) => panic!("malformed auto proxy should fail, got {error}"),
    }

    // Disabled ignores the same environment entirely.
    config.proxy_mode = ProxyMode::Disabled;
    let session = Session::new(&config).expect("disabled proxy ignores environment");
    session.shutdown().expect("shutdown");

    // A usable environment endpoint is accepted in auto mode.
    std::env::set_var("https_proxy", "http://127.0.0.1:9");
    std::env::set_var("no_proxy", "localhost, .internal");
    config.proxy_mode = ProxyMode::Auto;
    let session = Session::new(&config).expect("valid auto proxy");
    session.shutdown().expect("shutdown");
    restore();
}

#[test]
fn session_totals_empty_and_tracks_torrent_count() {
    let temp = TempDir::new("session-totals");
    let root = temp.path();
    let config = base_config(root);
    let session = Session::new(&config).expect("session");

    let empty = session.session_totals().expect("empty totals");
    assert_eq!(empty.torrent_count, 0);
    assert_eq!(empty.num_peers, 0);
    assert_eq!(empty.num_seeds, 0);
    assert_eq!(empty.total_upload, 0);
    assert_eq!(empty.total_download, 0);
    assert_eq!(empty.upload_rate, 0);
    assert_eq!(empty.download_rate, 0);

    let mut options = AddTorrentOptions::new(root.join("download"));
    options.paused = true;
    let id = session.add_torrent(TORRENT, &options).expect("add torrent");
    let totals = session.session_totals().expect("totals with torrent");
    assert_eq!(totals.torrent_count, 1);
    assert_eq!(totals.total_download, 0);

    session.remove_torrent(&id, false).expect("remove");
    let totals = session.session_totals().expect("totals after remove");
    assert_eq!(totals.torrent_count, 0);

    session.shutdown().expect("shutdown");
    assert!(matches!(
        session.session_totals(),
        Err(EngineError::NotRunning(_))
    ));
}

#[test]
fn fastresume_and_session_state_persist() {
    let temp = TempDir::new("fastresume");
    let root = temp.path();
    let state_dir = root.join("state");
    let download_dir = root.join("download");

    let mut config = base_config(root);
    config.download_dir = download_dir.clone();
    config.state_dir = Some(state_dir.clone());

    let session = Session::new(&config).expect("create session");
    let options = AddTorrentOptions::new(&download_dir);
    let id = session.add_torrent(TORRENT, &options).expect("add");
    // Let libtorrent settle on the torrent before requesting resume data.
    assert!(wait_until(Duration::from_secs(10), || session
        .torrent_status(&id)
        .map(|s| s.has_metadata)
        .unwrap_or(false)));
    session.shutdown().expect("shutdown persists state");

    let resume_path = state_dir
        .join("fastresume")
        .join(format!("{}.resume", id.as_str()));
    let session_state_path = state_dir.join("session.state");
    assert!(
        resume_path.is_file(),
        "fastresume file missing at {}",
        resume_path.display()
    );
    let resume_bytes = fs::read(&resume_path).expect("read resume");
    assert!(!resume_bytes.is_empty(), "resume data must not be empty");
    assert!(
        session_state_path.is_file(),
        "session.state missing at {}",
        session_state_path.display()
    );
    let state_bytes = fs::read(&session_state_path).expect("read session state");
    assert!(!state_bytes.is_empty(), "session.state must not be empty");

    // A fresh session accepts the saved resume data for the same torrent.
    let session2 = Session::new(&config).expect("create second session");
    let mut options2 = AddTorrentOptions::new(&download_dir);
    options2.resume_data = Some(resume_bytes);
    let id2 = session2
        .add_torrent(TORRENT, &options2)
        .expect("add with resume data");
    assert_eq!(id2, id);
    session2.shutdown().expect("shutdown second session");

    // Garbage resume data is rejected.
    let mut config3 = base_config(root);
    config3.download_dir = root.join("download3");
    let session3 = Session::new(&config3).expect("create third session");
    let mut options3 = AddTorrentOptions::new(root.join("download3"));
    options3.resume_data = Some(b"this is not resume data".to_vec());
    let result = session3.add_torrent(TORRENT, &options3);
    assert!(
        matches!(result, Err(EngineError::ResumeInvalid(_))),
        "garbage resume data must be ResumeInvalid, got {result:?}"
    );
    session3.shutdown().expect("shutdown third session");
}

#[test]
fn loopback_seed_and_download() {
    let temp = TempDir::new("loopback");
    let root = temp.path();
    let seed_dir = root.join("seed");
    let leech_dir = root.join("leech");
    fs::create_dir_all(&seed_dir).unwrap();
    write_content(&seed_dir);

    // --- Seeder session ---
    let mut seed_config = base_config(root);
    seed_config.download_dir = seed_dir.clone();
    let seeder = Session::new(&seed_config).expect("seeder session");
    let mut seed_options = AddTorrentOptions::new(&seed_dir);
    seed_options.force_recheck = true;
    let seed_id = seeder
        .add_torrent(TORRENT, &seed_options)
        .expect("seed add");
    let seed_port = seeder.listen_port().expect("seeder listen port");

    let seeded = wait_until(Duration::from_secs(20), || {
        let s = seeder.torrent_status(&seed_id).unwrap();
        s.is_seeding && s.total_done == s.total_wanted && s.total_wanted == 20_041
    });
    assert!(
        seeded,
        "seeder never reached seeding: {:?}",
        seeder.torrent_status(&seed_id).map(|s| describe(&s))
    );
    let status = seeder.torrent_status(&seed_id).unwrap();
    assert!(status.has_metadata);
    assert_eq!(status.total, 20_041);
    assert_eq!(status.total_wanted_done, 20_041);

    // --- Leecher session ---
    let mut leech_config = base_config(root);
    leech_config.download_dir = leech_dir.clone();
    let leecher = Session::new(&leech_config).expect("leecher session");
    let mut leech_options = AddTorrentOptions::new(&leech_dir);
    leech_options.initial_peers = vec![format!("{}:{}", Ipv4Addr::LOCALHOST, seed_port)];
    let leech_id = leecher
        .add_torrent(TORRENT, &leech_options)
        .expect("leech add");
    assert_eq!(leech_id, seed_id, "v1 id is the info hash");

    let downloaded = wait_until(Duration::from_secs(30), || {
        let s = leecher.torrent_status(&leech_id).unwrap();
        s.is_finished && s.total_wanted_done == s.total_wanted && s.total_wanted == 20_041
    });
    assert!(
        downloaded,
        "leecher never finished: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );

    // The leecher eventually reports seeding as well.
    let leech_seeding = wait_until(Duration::from_secs(15), || {
        leecher
            .torrent_status(&leech_id)
            .map(|s| s.is_seeding || s.state == TorrentState::Seeding)
            .unwrap_or(false)
    });
    assert!(
        leech_seeding,
        "leecher never entered seeding: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );

    // The disk thread may materialise the files slightly after the swarm
    // status flips to finished/seeding, so give it a moment.
    let hello_on_disk = leech_dir.join(FIXTURE_NAME).join("docs").join("hello.txt");
    assert!(
        wait_until(Duration::from_secs(5), || hello_on_disk.is_file()),
        "leecher never created {}",
        hello_on_disk.display()
    );
    read_content(&leech_dir);

    // The seeder must have uploaded the payload (and at least 1 byte).
    let uploaded = wait_until(Duration::from_secs(5), || {
        seeder
            .torrent_status(&seed_id)
            .map(|s| s.total_upload >= 20_041)
            .unwrap_or(false)
    });
    let seed_status = seeder.torrent_status(&seed_id).unwrap();
    assert!(
        uploaded,
        "seeder did not report uploaded payload: {:?}",
        describe(&seed_status)
    );
    assert!(seed_status.is_seeding);

    // Check that a status object for the leecher carries plausible counters.
    let leech_status = leecher.torrent_status(&leech_id).unwrap();
    assert_eq!(leech_status.errc, 0);
    assert!(leech_status.total_download >= 20_041);
    assert!(leech_status.progress > 0.999);

    seeder.shutdown().expect("shutdown seeder");
    leecher.shutdown().expect("shutdown leecher");
}

#[test]
fn runtime_peer_switch_blocks_and_resumes_loopback_transfer() {
    let temp = TempDir::new("peer-switch");
    let root = temp.path();
    let seed_dir = root.join("seed");
    let leech_dir = root.join("leech");
    fs::create_dir_all(&seed_dir).unwrap();
    write_content(&seed_dir);

    let mut seed_config = base_config(root);
    seed_config.download_dir = seed_dir.clone();
    let seeder = Session::new(&seed_config).expect("seeder session");
    let mut seed_options = AddTorrentOptions::new(&seed_dir);
    seed_options.force_recheck = true;
    let seed_id = seeder
        .add_torrent(TORRENT, &seed_options)
        .expect("seed add");
    let seed_port = seeder.listen_port().expect("seeder listen port");
    assert!(wait_until(Duration::from_secs(20), || {
        seeder
            .torrent_status(&seed_id)
            .map(|status| status.is_seeding)
            .unwrap_or(false)
    }));

    let mut leech_config = base_config(root);
    leech_config.download_dir = leech_dir.clone();
    leech_config.enable_peers = false;
    let leecher = Session::new(&leech_config).expect("leecher session");
    let mut leech_options = AddTorrentOptions::new(&leech_dir);
    leech_options.initial_peers = vec![format!("{}:{}", Ipv4Addr::LOCALHOST, seed_port)];
    let leech_id = leecher
        .add_torrent(TORRENT, &leech_options)
        .expect("leech add");

    thread::sleep(Duration::from_secs(1));
    let blocked = leecher.torrent_status(&leech_id).expect("leech status");
    assert_eq!(
        blocked.total_download,
        0,
        "peer transport must stay silent while disabled: {}",
        describe(&blocked)
    );

    let mut runtime = runtime_defaults();
    runtime.enable_peers = true;
    leecher
        .apply_settings(&runtime)
        .expect("re-enable peer transport");
    assert!(
        wait_until(Duration::from_secs(30), || {
            leecher
                .torrent_status(&leech_id)
                .map(|status| status.is_finished)
                .unwrap_or(false)
        }),
        "download did not resume after re-enabling peers: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );
    read_content(&leech_dir);
    leecher.shutdown().expect("shutdown leecher");
    seeder.shutdown().expect("shutdown seeder");
}

#[test]
fn upload_hard_block_holds_peer_payload_at_zero_until_cleared() {
    let temp = TempDir::new("upload-block");
    let root = temp.path();
    let seed_dir = root.join("seed");
    let leech_dir = root.join("leech");
    fs::create_dir_all(&seed_dir).unwrap();
    write_content(&seed_dir);

    let mut seed_config = base_config(root);
    seed_config.download_dir = seed_dir.clone();
    let seeder = Session::new(&seed_config).expect("seeder session");
    let mut seed_options = AddTorrentOptions::new(&seed_dir);
    seed_options.force_recheck = true;
    let seed_id = seeder
        .add_torrent(TORRENT, &seed_options)
        .expect("seed add");
    let seed_port = seeder.listen_port().expect("seeder listen port");
    assert!(wait_until(Duration::from_secs(20), || {
        seeder
            .torrent_status(&seed_id)
            .map(|status| status.is_seeding)
            .unwrap_or(false)
    }));

    // The peer transport stays connected while piece payload upload is
    // hard-blocked. Wire control and extension traffic may still flow.
    seeder
        .set_upload_state(0, true)
        .expect("block upload payload");
    let mut leech_config = base_config(root);
    leech_config.download_dir = leech_dir.clone();
    let leecher = Session::new(&leech_config).expect("leecher session");
    let mut leech_options = AddTorrentOptions::new(&leech_dir);
    leech_options.initial_peers = vec![format!("{}:{}", Ipv4Addr::LOCALHOST, seed_port)];
    let leech_id = leecher
        .add_torrent(TORRENT, &leech_options)
        .expect("leech add");
    assert!(
        wait_until(Duration::from_secs(15), || {
            leecher
                .torrent_status(&leech_id)
                .map(|status| status.num_peers > 0)
                .unwrap_or(false)
        }),
        "leecher never connected to the blocked seeder: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );
    thread::sleep(Duration::from_millis(1500));
    let blocked_leecher = leecher.torrent_status(&leech_id).expect("leech status");
    let blocked_seeder = seeder.torrent_status(&seed_id).expect("seeder status");
    let blocked_totals = seeder.session_totals().expect("seeder totals");
    assert_eq!(
        blocked_leecher.total_done,
        0,
        "blocked upload leaked piece payload: {}",
        describe(&blocked_leecher)
    );
    assert_eq!(
        blocked_leecher.progress,
        0.0,
        "blocked upload advanced file progress: {}",
        describe(&blocked_leecher)
    );
    assert_eq!(
        blocked_seeder.total,
        blocked_leecher.total,
        "both peers must still describe the torrent while upload is blocked: {}",
        describe(&blocked_seeder)
    );
    assert_eq!(blocked_totals.torrent_count, 1, "{blocked_totals:?}");
    assert!(!blocked_leecher.is_finished);

    seeder
        .set_upload_state(0, false)
        .expect("clear upload block");
    assert!(
        wait_until(Duration::from_secs(30), || {
            leecher
                .torrent_status(&leech_id)
                .map(|status| status.is_finished)
                .unwrap_or(false)
        }),
        "download did not resume after lifting the hard block: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );
    read_content(&leech_dir);
    leecher.shutdown().expect("shutdown leecher");
    seeder.shutdown().expect("shutdown seeder");
}

#[test]
fn diagnostics_events_capture_libtorrent_alerts_and_session_stats() {
    let temp = TempDir::new("diag-events");
    let session = Session::new(&base_config(temp.path())).expect("session");
    session
        .set_diagnostics_enabled(true)
        .expect("enable diagnostics");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        // Snapshotting in diagnostic mode requests libtorrent session stats.
        let _ = session.diagnostics_json().expect("diagnostics snapshot");
        let events = session
            .diagnostics_events_json()
            .expect("diagnostics events");
        if events.contains("\"type\":\"session_stats\"") {
            found = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        found,
        "engine diagnostics should surface libtorrent session stats alerts"
    );

    session
        .set_diagnostics_enabled(false)
        .expect("disable diagnostics");
    assert_eq!(
        session
            .diagnostics_events_json()
            .expect("events while disabled"),
        "[]"
    );
}

#[test]
fn diagnostics_loopback_download_keeps_progress_alerts_without_chatter() {
    let temp = TempDir::new("diag-loopback");
    let root = temp.path();
    let seed_dir = root.join("seed");
    let leech_dir = root.join("leech");
    fs::create_dir_all(&seed_dir).unwrap();
    write_content(&seed_dir);

    let mut seed_config = base_config(root);
    seed_config.download_dir = seed_dir.clone();
    let seeder = Session::new(&seed_config).expect("seeder session");
    let mut seed_options = AddTorrentOptions::new(&seed_dir);
    seed_options.force_recheck = true;
    let seed_id = seeder
        .add_torrent(TORRENT, &seed_options)
        .expect("seed add");
    let seed_port = seeder.listen_port().expect("seeder listen port");
    assert!(
        wait_until(Duration::from_secs(20), || {
            let s = seeder.torrent_status(&seed_id).unwrap();
            s.is_seeding && s.total_done == s.total_wanted && s.total_wanted == 20_041
        }),
        "seeder never reached seeding: {:?}",
        seeder.torrent_status(&seed_id).map(|s| describe(&s))
    );

    let mut leech_config = base_config(root);
    leech_config.download_dir = leech_dir.clone();
    let leecher = Session::new(&leech_config).expect("leecher session");
    leecher
        .set_diagnostics_enabled(true)
        .expect("enable diagnostics");
    let mut leech_options = AddTorrentOptions::new(&leech_dir);
    leech_options.initial_peers = vec![format!("{}:{}", Ipv4Addr::LOCALHOST, seed_port)];
    let leech_id = leecher
        .add_torrent(TORRENT, &leech_options)
        .expect("leech add");
    let downloaded = wait_until(Duration::from_secs(30), || {
        let s = leecher.torrent_status(&leech_id).unwrap();
        s.is_finished && s.total_wanted_done == s.total_wanted && s.total_wanted == 20_041
    });
    assert!(
        downloaded,
        "leecher never finished: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );

    let events = leecher
        .diagnostics_events_json()
        .expect("diagnostics events");
    for kind in ["piece_finished", "file_completed"] {
        let needle = format!("\"type\":\"{kind}\"");
        assert!(
            events.contains(&needle),
            "diagnostics missing {kind}: {events}"
        );
    }
    assert!(
        events.contains("\"type\":\"block_finished\"")
            || events.contains("\"type\":\"block_downloading\""),
        "diagnostics missing block progress: {events}"
    );
    for chatter in [
        "peer_log",
        "torrent_log",
        "picker_log",
        "session_log",
        "dht_log",
        "port_mapping_log",
        "incoming_request",
    ] {
        let needle = format!("\"type\":\"{chatter}\"");
        assert!(
            !events.contains(&needle),
            "diagnostics must not capture chatter {chatter}: {events}"
        );
    }

    leecher
        .set_diagnostics_enabled(false)
        .expect("disable diagnostics");
    assert_eq!(
        leecher
            .diagnostics_events_json()
            .expect("events after disabling"),
        "[]"
    );
    seeder.shutdown().expect("shutdown seeder");
    leecher.shutdown().expect("shutdown leecher");
}

#[test]
fn runtime_web_seed_switch_blocks_and_resumes_mirror_download() {
    let server = MirrorServer::start();
    let temp = TempDir::new("web-seed-switch");
    let mut config = base_config(temp.path());
    config.source_filter = 1;
    config.enable_web_seeds = false;
    config.enable_peers = false;
    let session = Session::new(&config).expect("session");
    let save = temp.path().join("download");
    let alpha_base = format!("http://{}/mirror-alpha", server.addr());
    let beta_base = format!("http://{}/mirror-beta", server.addr());
    let mut options = AddTorrentOptions::new(&save);
    options.web_seed_mirrors = vec![
        WebSeedMirrorHost {
            host: "libraries.minecraft.net".to_owned(),
            mounts: vec![WebSeedMirrorMount {
                from: String::new(),
                to: vec![alpha_base],
            }],
        },
        WebSeedMirrorHost {
            host: "piston-meta.mojang.com".to_owned(),
            mounts: vec![WebSeedMirrorMount {
                from: "fixture/".to_owned(),
                to: vec![beta_base],
            }],
        },
    ];
    let id = session
        .add_torrent(NS_FIXTURE_TORRENT, &options)
        .expect("add NCP torrent");

    thread::sleep(Duration::from_secs(1));
    assert!(
        server.requests().is_empty(),
        "web-seed requests must stay silent while disabled: {:?}",
        server.requests()
    );

    let mut runtime = runtime_defaults();
    runtime.source_filter = 1;
    runtime.enable_peers = false;
    runtime.enable_web_seeds = true;
    session
        .apply_settings(&runtime)
        .expect("re-enable web seeds");
    let finished = wait_until(Duration::from_secs(20), || {
        session
            .torrent_status(&id)
            .map(|status| status.is_finished || status.progress > 0.999)
            .unwrap_or(false)
    });
    assert!(
        finished,
        "mirror download did not resume after enabling web seeds: {:?}",
        session.torrent_status(&id).map(|s| describe(&s))
    );
    assert!(
        !server.requests().is_empty(),
        "web-seed requests must appear after enabling web seeds"
    );
    session.shutdown().expect("shutdown");
}

#[test]
fn remove_with_delete_files_and_resume_rejects_wrong_torrent() {
    let temp = TempDir::new("delete");
    let root = temp.path();
    let seed_dir = root.join("seed");
    fs::create_dir_all(&seed_dir).unwrap();
    write_content(&seed_dir);

    let mut config = base_config(root);
    config.download_dir = seed_dir.clone();
    let session = Session::new(&config).expect("session");
    let mut options = AddTorrentOptions::new(&seed_dir);
    options.force_recheck = true;
    let id = session.add_torrent(TORRENT, &options).expect("add");
    assert!(wait_until(Duration::from_secs(20), || {
        session
            .torrent_status(&id)
            .map(|s| s.is_seeding)
            .unwrap_or(false)
    }));
    session
        .remove_torrent(&id, true)
        .expect("remove with delete_files");

    // libtorrent deletes the files asynchronously; wait for the torrent root
    // directory to disappear.
    let root_dir = seed_dir.join(FIXTURE_NAME);
    assert!(
        wait_until(Duration::from_secs(10), || !root_dir
            .join("docs")
            .join("hello.txt")
            .exists()),
        "hello.txt was not deleted by remove_torrent(delete_files=true)"
    );
    session.shutdown().expect("shutdown");
}

#[test]
fn web_seed_mirrors_supply_mirror_urls_for_download() {
    let server = MirrorServer::start();
    let temp = TempDir::new("mirrors");
    let mut config = base_config(temp.path());
    // Only mirror WebSeeds may be contacted, so a completed download proves
    // the prepared mount table reached libtorrent's Nodestone seed builder.
    config.source_filter = 1;
    let session = Session::new(&config).expect("session");
    let save = temp.path().join("download");
    let alpha_base = format!("http://{}/mirror-alpha", server.addr());
    let beta_base = format!("http://{}/mirror-beta", server.addr());
    let mut options = AddTorrentOptions::new(&save);
    options.web_seed_mirrors = vec![
        WebSeedMirrorHost {
            host: "libraries.minecraft.net".to_owned(),
            mounts: vec![WebSeedMirrorMount {
                from: String::new(),
                to: vec![alpha_base.clone()],
            }],
        },
        WebSeedMirrorHost {
            host: "piston-meta.mojang.com".to_owned(),
            mounts: vec![WebSeedMirrorMount {
                from: "fixture/".to_owned(),
                to: vec![beta_base.clone()],
            }],
        },
    ];
    let id = session
        .add_torrent(NS_FIXTURE_TORRENT, &options)
        .expect("add NCP torrent with manifest mirrors");
    assert_eq!(
        id.as_str(),
        "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0"
    );

    let finished = wait_until(Duration::from_secs(20), || {
        session
            .torrent_status(&id)
            .map(|status| status.is_finished || status.progress > 0.999)
            .unwrap_or(false)
    });
    assert!(
        finished,
        "mirror web seed download never finished: {:?}",
        session.torrent_status(&id).map(|s| describe(&s))
    );

    let alpha_path = save
        .join("nodestone-seed-fixture")
        .join("libraries.minecraft.net")
        .join("fixture")
        .join("alpha.txt");
    let beta_path = save
        .join("nodestone-seed-fixture")
        .join("piston-meta.mojang.com")
        .join("fixture")
        .join("beta.txt");
    let materialised = wait_until(Duration::from_secs(10), || {
        fs::read(&alpha_path)
            .map(|b| b == NS_ALPHA)
            .unwrap_or(false)
            && fs::read(&beta_path).map(|b| b == NS_BETA).unwrap_or(false)
    });
    assert!(
        materialised,
        "mirror-downloaded files missing or wrong: alpha={:?} beta={:?}",
        fs::read(&alpha_path).ok(),
        fs::read(&beta_path).ok()
    );

    let requests = server.requests();
    assert!(
        requests
            .iter()
            .any(|path| path == "/mirror-alpha/fixture/alpha.txt"),
        "alpha mirror URL was not requested: {requests:?}"
    );
    assert!(
        requests.iter().any(|path| path == "/mirror-beta/beta.txt"),
        "beta mirror URL was not requested: {requests:?}"
    );
    assert!(
        requests.iter().all(|path| path.starts_with("/mirror-")),
        "unexpected non-mirror requests: {requests:?}"
    );
    session.shutdown().expect("shutdown");
}

#[test]
fn max_connections_option_caps_torrent_connections() {
    // Holding mirror responses open gives libtorrent's web-seed lanes time to
    // ramp up. Without a per-torrent cap this fixture opens many speculative
    // connections (observed peaks well above 2); with max_connections = 2
    // both the HTTP mirror and the torrent status must stay within the cap.
    const CAP: usize = 2;
    let server = MirrorServer::start_with_delay(Duration::from_millis(1500));
    let temp = TempDir::new("max-connections");
    let mut config = base_config(temp.path());
    config.source_filter = 1;
    config.enable_peers = false;
    let session = Session::new(&config).expect("session");
    let save = temp.path().join("download");
    let alpha_base = format!("http://{}/mirror-alpha", server.addr());
    let beta_base = format!("http://{}/mirror-beta", server.addr());
    let mut options = AddTorrentOptions::new(&save);
    options.max_connections = Some(CAP as i32);
    options.web_seed_mirrors = vec![
        WebSeedMirrorHost {
            host: "libraries.minecraft.net".to_owned(),
            mounts: vec![WebSeedMirrorMount {
                from: String::new(),
                to: vec![alpha_base],
            }],
        },
        WebSeedMirrorHost {
            host: "piston-meta.mojang.com".to_owned(),
            mounts: vec![WebSeedMirrorMount {
                from: "fixture/".to_owned(),
                to: vec![beta_base],
            }],
        },
    ];
    let id = session
        .add_torrent(NS_FIXTURE_TORRENT, &options)
        .expect("add NCP torrent with connection cap");

    let mut max_status_peers = 0u32;
    let finished = wait_until(Duration::from_secs(20), || {
        let status = session.torrent_status(&id).expect("status");
        max_status_peers = max_status_peers.max(status.num_peers);
        status.is_finished || status.progress > 0.999
    });
    assert!(
        finished,
        "capped mirror download never finished: {:?}",
        session.torrent_status(&id).map(|s| describe(&s))
    );

    let peak_connections = server.peak_connections();
    assert!(
        (1..=CAP).contains(&peak_connections),
        "mirror observed {peak_connections} concurrent connections under cap {CAP}"
    );
    assert!(
        max_status_peers <= CAP as u32,
        "torrent status reported {max_status_peers} peers under cap {CAP}"
    );
    session.shutdown().expect("shutdown");
}

#[test]
fn download_rate_limit_throttles_loopback_peer_transfer() {
    let temp = TempDir::new("rate-limit");
    let root = temp.path();
    let seed_dir = root.join("seed");
    let leech_dir = root.join("leech");
    fs::create_dir_all(&seed_dir).unwrap();
    write_content(&seed_dir);

    let mut seed_config = base_config(root);
    seed_config.download_dir = seed_dir.clone();
    let seeder = Session::new(&seed_config).expect("seeder session");
    let mut seed_options = AddTorrentOptions::new(&seed_dir);
    seed_options.force_recheck = true;
    let seed_id = seeder
        .add_torrent(TORRENT, &seed_options)
        .expect("seed add");
    let seed_port = seeder.listen_port().expect("seeder listen port");
    assert!(wait_until(Duration::from_secs(20), || {
        seeder
            .torrent_status(&seed_id)
            .map(|status| status.is_seeding)
            .unwrap_or(false)
    }));

    let mut leech_config = base_config(root);
    leech_config.download_dir = leech_dir.clone();
    leech_config.download_rate_limit = 8 * 1024;
    let leecher = Session::new(&leech_config).expect("leecher session");
    let mut leech_options = AddTorrentOptions::new(&leech_dir);
    leech_options.initial_peers = vec![format!("{}:{}", Ipv4Addr::LOCALHOST, seed_port)];
    let started = Instant::now();
    let leech_id = leecher
        .add_torrent(TORRENT, &leech_options)
        .expect("leech add");
    let finished = wait_until(Duration::from_secs(20), || {
        leecher
            .torrent_status(&leech_id)
            .map(|status| status.is_finished || status.progress > 0.999)
            .unwrap_or(false)
    });
    let elapsed = started.elapsed();
    assert!(
        finished,
        "throttled transfer did not finish: {:?}",
        leecher.torrent_status(&leech_id).map(|s| describe(&s))
    );
    assert!(
        elapsed >= Duration::from_millis(1500),
        "8 KiB/s download limit did not throttle a 20 KiB loopback transfer: {elapsed:?}"
    );
    let status = leecher.torrent_status(&leech_id).expect("leech status");
    assert!(status.total_download >= 20_041);

    seeder.shutdown().expect("shutdown seeder");
    leecher.shutdown().expect("shutdown leecher");
}
