//! Safe, thin wrapper around the private `nse` libtorrent C ABI.
//!
//! This crate is the only part of NodeStone that links libtorrent. The C ABI
//! (see `native/engine/nse.h`) is callback-free: every operation is a
//! synchronous call and all state (`TorrentStatus`, seeding/downloading
//! classification, stall detection, rate limits) is observed by polling from
//! Rust. The engine reports only what libtorrent knows.
//!
//! Threading: `Session` and `TorrentInfo` are `Send + Sync`. Calls into the
//! session are serialized inside the shim.

mod ffi;

use std::ffi::{CStr, CString};
use std::fmt;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

// The native payload is consumed through Cargo metadata in build.rs; keep the
// dependency referenced here so Cargo exposes it to the build script without an
// unused-dependency warning.
use libtorrent_ns_sys as _;

use ffi::{
    NseAddTorrentParams, NseFileRename, NseRuntimeSettings, NseSessionConfig, NseSessionTotals,
    NseTorrentStatus, NseTorrentUpload, NseWebSeedMirrorHost, NseWebSeedMirrorMount,
};

/// Errors reported by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// A pointer, string, flag combination or path supplied by the caller was
    /// invalid (e.g. empty path, NUL in a string, malformed input).
    InvalidArgument(String),
    /// No torrent with the given id exists in this session.
    NotFound(String),
    /// A torrent with the same info hash is already in the session.
    Duplicate(String),
    /// The supplied `.torrent` bytes could not be parsed or used.
    InvalidTorrent(String),
    /// libtorrent returned an error.
    Libtorrent(String),
    /// The session has been shut down (or was never started).
    NotRunning(String),
    /// The torrent has no metadata yet (a magnet link that has not resolved).
    NoMetadata(String),
    /// A file index is outside the torrent's file list.
    OutOfRange(String),
    /// The requested operation is not supported by the engine.
    Unsupported(String),
    /// Resume data, persistence state or a state file could not be read.
    ResumeInvalid(String),
    /// A directory or file could not be created, renamed or written.
    Io(String),
    /// Internal shim failure (allocation, string conversion, ...).
    Internal(String),
    /// A caller-provided buffer was too small (internal to the ABI; the safe
    /// wrapper sizes its buffers itself).
    BufferTooSmall(String),
    /// The shim and libtorrent disagree on compile-time layout/trim level.
    AbiMismatch(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (label, message) = match self {
            EngineError::InvalidArgument(m) => ("invalid argument", m),
            EngineError::NotFound(m) => ("not found", m),
            EngineError::Duplicate(m) => ("duplicate torrent", m),
            EngineError::InvalidTorrent(m) => ("invalid torrent", m),
            EngineError::Libtorrent(m) => ("libtorrent error", m),
            EngineError::NotRunning(m) => ("session not running", m),
            EngineError::NoMetadata(m) => ("no metadata", m),
            EngineError::OutOfRange(m) => ("out of range", m),
            EngineError::Unsupported(m) => ("unsupported", m),
            EngineError::ResumeInvalid(m) => ("invalid resume data", m),
            EngineError::Io(m) => ("i/o error", m),
            EngineError::Internal(m) => ("internal error", m),
            EngineError::BufferTooSmall(m) => ("buffer too small", m),
            EngineError::AbiMismatch(m) => ("ABI mismatch", m),
        };
        write!(f, "{label}: {message}")
    }
}

impl std::error::Error for EngineError {}

/// Result alias used by this crate.
pub type Result<T> = std::result::Result<T, EngineError>;

fn last_error_message() -> String {
    let needed = unsafe { ffi::nse_last_error_message(ptr::null_mut(), 0) };
    if needed <= 1 {
        return String::new();
    }
    let mut buffer = vec![0u8; needed as usize + 1];
    let written = unsafe {
        ffi::nse_last_error_message(buffer.as_mut_ptr() as *mut c_char, buffer.len() as i32)
    };
    if written <= 0 {
        return String::new();
    }
    let length = (written as usize).min(buffer.len().saturating_sub(1));
    String::from_utf8_lossy(&buffer[..length]).into_owned()
}

#[allow(clippy::unnecessary_cast)] // c_char is i8 on x86_64 and u8 on some targets
fn c_char_array_to_string(buffer: &[c_char]) -> String {
    let bytes = buffer
        .iter()
        .take_while(|&&value| value != 0)
        .map(|&value| value as u8)
        .collect::<Vec<u8>>();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn error_from_code(code: i32) -> EngineError {
    let message = last_error_message();
    let message = if message.is_empty() {
        format!("error code {code}")
    } else {
        message
    };
    match code {
        ffi::NSE_ERR_INVALID_ARGUMENT => EngineError::InvalidArgument(message),
        ffi::NSE_ERR_NOT_FOUND => EngineError::NotFound(message),
        ffi::NSE_ERR_DUPLICATE => EngineError::Duplicate(message),
        ffi::NSE_ERR_INVALID_TORRENT => EngineError::InvalidTorrent(message),
        ffi::NSE_ERR_LIBTORRENT => EngineError::Libtorrent(message),
        ffi::NSE_ERR_NOT_RUNNING => EngineError::NotRunning(message),
        ffi::NSE_ERR_NO_METADATA => EngineError::NoMetadata(message),
        ffi::NSE_ERR_OUT_OF_RANGE => EngineError::OutOfRange(message),
        ffi::NSE_ERR_UNSUPPORTED => EngineError::Unsupported(message),
        ffi::NSE_ERR_RESUME_INVALID => EngineError::ResumeInvalid(message),
        ffi::NSE_ERR_IO => EngineError::Io(message),
        ffi::NSE_ERR_BUFFER_TOO_SMALL => EngineError::BufferTooSmall(message),
        ffi::NSE_ERR_ABI_MISMATCH => EngineError::AbiMismatch(message),
        _ => EngineError::Internal(format!("unknown engine error code {code}: {message}")),
    }
}

fn check(code: i32) -> Result<()> {
    if code == ffi::NSE_OK {
        Ok(())
    } else {
        Err(error_from_code(code))
    }
}

fn check_i64(value: i64) -> Result<i64> {
    if value < 0 {
        Err(error_from_code(value as i32))
    } else {
        Ok(value)
    }
}

fn ensure_abi() -> Result<()> {
    let version = engine_abi_version();
    if version != ffi::NSE_ABI_VERSION {
        return Err(EngineError::Unsupported(format!(
            "engine shim ABI version {version} does not match expected version {}",
            ffi::NSE_ABI_VERSION
        )));
    }
    Ok(())
}

/// ABI version implemented by the linked shim.
pub fn engine_abi_version() -> u32 {
    unsafe { ffi::nse_abi_version() }
}

/// libtorrent version string the shim was built against (for diagnostics).
pub fn libtorrent_version() -> &'static str {
    let pointer = unsafe { ffi::nse_libtorrent_version() };
    if pointer.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(pointer) }.to_str().unwrap_or("")
}

/// Platform network cost reported by [`probe_network_cost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkCost {
    /// The platform could not classify the link (or has no probe).
    Unknown,
    /// The link is not billed per byte or capped by a data allowance.
    Unmetered,
    /// The link is capped, per-byte, over or near its data limit, or roaming.
    Metered,
}

/// Probes the platform's current network cost.
///
/// On Windows this asks the Network List Manager (`INetworkCostManager`);
/// an offline machine is `Unmetered`, while COM/NLM failures are `Unknown`.
/// On Linux and macOS there is no platform probe and this always returns
/// `Unknown`, leaving the launcher to supply the cost explicitly. Callers
/// should cache the result rather than probe on every policy update.
pub fn probe_network_cost() -> Result<NetworkCost> {
    let mut raw = ffi::NSE_NETWORK_COST_UNKNOWN;
    check(unsafe { ffi::nse_probe_network_cost(&mut raw) })?;
    Ok(match raw {
        ffi::NSE_NETWORK_COST_UNMETERED => NetworkCost::Unmetered,
        ffi::NSE_NETWORK_COST_METERED => NetworkCost::Metered,
        _ => NetworkCost::Unknown,
    })
}

fn path_cstring(field: &str, path: &Path) -> Result<CString> {
    let text = path
        .to_str()
        .ok_or_else(|| EngineError::InvalidArgument(format!("{field}: path is not valid UTF-8")))?;
    CString::new(text)
        .map_err(|_| EngineError::InvalidArgument(format!("{field}: path contains a NUL byte")))
}

fn string_cstring(field: &str, value: &str) -> Result<CString> {
    CString::new(value)
        .map_err(|_| EngineError::InvalidArgument(format!("{field}: string contains a NUL byte")))
}

fn id_cstring(id: &TorrentId) -> Result<CString> {
    string_cstring("torrent id", id.as_str())
}

fn u32_to_i32(field: &str, value: u32) -> Result<i32> {
    i32::try_from(value)
        .map_err(|_| EngineError::InvalidArgument(format!("{field}: value {value} is too large")))
}

/// Identifies a torrent by its info hash: 64 lowercase hex characters for a
/// v2-capable torrent, 40 for a v1-only torrent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TorrentId(String);

impl TorrentId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TorrentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for TorrentId {
    type Err = EngineError;

    fn from_str(value: &str) -> Result<Self> {
        let valid = (value.len() == 40 || value.len() == 64)
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !valid {
            return Err(EngineError::InvalidArgument(format!(
                "torrent id must be 40 or 64 lowercase hex characters, got {value:?}"
            )));
        }
        Ok(TorrentId(value.to_owned()))
    }
}

/// How the session selects its proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProxyMode {
    /// Read `https_proxy`/`HTTPS_PROXY`/`http_proxy`/`HTTP_PROXY`/`all_proxy`/
    /// `ALL_PROXY`, then the Windows system proxy when enabled. Invalid
    /// configuration fails session creation instead of connecting directly.
    #[default]
    Auto,
    /// Never use a proxy and ignore all proxy configuration.
    Disabled,
    /// Always use `proxy_url` (http, socks5 or socks5h) with `no_proxy`.
    Explicit,
}

/// Router port-mapping selection for the libtorrent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NatTraversal {
    /// Do not attempt router port mapping.
    Off,
    /// Try UPnP and NAT-PMP (the SDK default).
    #[default]
    Auto,
    /// UPnP IGD only.
    Upnp,
    /// NAT-PMP only.
    Natpmp,
}

impl NatTraversal {
    fn as_ffi(self) -> i32 {
        match self {
            NatTraversal::Off => ffi::NSE_NAT_OFF,
            NatTraversal::Auto => ffi::NSE_NAT_AUTO,
            NatTraversal::Upnp => ffi::NSE_NAT_UPNP,
            NatTraversal::Natpmp => ffi::NSE_NAT_NATPMP,
        }
    }
}

/// Snapshot of the router port-mapping state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PortMappingState {
    pub nat_traversal: NatTraversal,
    /// True when libtorrent reported a successful TCP mapping.
    pub mapped: bool,
    /// `none`, `natpmp` or `upnp`.
    pub transport: String,
    pub external_port: u16,
    pub last_error: String,
    pub external_address: String,
}

/// Session configuration.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Default directory new torrents are written to when an add request
    /// leaves `save_path` empty.
    pub download_dir: PathBuf,
    /// Directory for `session.state` and `fastresume/<id>.resume`.
    /// `None` disables all persistence.
    pub state_dir: Option<PathBuf>,
    /// `user_agent` setting; `None` keeps libtorrent's default.
    pub user_agent: Option<String>,
    /// Extra tracker URLs added to every torrent.
    pub extra_trackers: Vec<String>,
    /// First port to try (0 lets the OS pick; matching 0.4).
    pub listen_port_start: u16,
    /// Last port to try (0 or less than `listen_port_start` means only
    /// `listen_port_start`).
    pub listen_port_end: u16,
    /// Enables DHT (defaults to `true`).
    pub enable_dht: bool,
    pub enable_lsd: bool,
    /// Upload rate limit in bytes per second; 0 means unlimited.
    pub upload_rate_limit: u64,
    /// Download rate limit in bytes per second for peer and web-seed traffic;
    /// 0 means unlimited.
    pub download_rate_limit: u64,
    /// Allow BitTorrent peer transport.
    pub enable_peers: bool,
    /// Allow HTTP web seeds (torrent url-list and NS web seeds).
    pub enable_web_seeds: bool,
    /// Enable tracker announces and scrapes.
    pub enable_trackers: bool,
    /// Suppress torrent piece payload uploads while keeping peer wire control
    /// and metadata traffic available.
    pub upload_blocked: bool,
    /// Web seed source filter: 0 = origin and mirrors, 1 = mirrors only,
    /// 2 = origin only.
    pub source_filter: i32,
    /// Maximum concurrent web seed connections; 0 uses the default (64).
    pub max_web_seed_connections: i32,
    /// Seconds without payload progress before a web seed is demoted;
    /// 0 disables the stall check.
    pub web_seed_stall_timeout_seconds: i32,
    /// Payload bytes per second a web seed must sustain over the stall window.
    pub web_seed_stall_rate_bytes: i32,
    /// Seconds a demoted seed stays behind healthy candidates; 0 = no dwell.
    pub web_seed_dwell_seconds: i32,
    /// Demotions before a seed is retired; 0 = unlimited.
    pub web_seed_stall_limit: i32,
    /// Proxy selection mode.
    pub proxy_mode: ProxyMode,
    /// Explicit-mode proxy URL (`http://`, `socks5://` or `socks5h://`,
    /// optional `user:password@` and port). Must be `None` otherwise.
    pub proxy_url: Option<String>,
    /// Explicit-mode comma-separated web-seed proxy exemptions. Must be
    /// `None` otherwise.
    pub no_proxy: Option<String>,
    /// Router port-mapping mode (default [`NatTraversal::Auto`]).
    pub nat_traversal: NatTraversal,
    /// Optional PEM bundle with extra CA certificates for libtorrent's TLS
    /// connections (trackers and web seeds). `None` keeps the default system
    /// trust store only.
    pub tls_ca_bundle: Option<PathBuf>,
}

/// Session tuning knobs that may be changed while the session is running.
#[derive(Debug, Clone)]
pub struct RuntimeSettings {
    /// `None` leaves the current user agent unchanged.
    pub user_agent: Option<String>,
    pub enable_dht: bool,
    pub enable_lsd: bool,
    pub download_rate_limit: u64,
    pub enable_peers: bool,
    pub enable_web_seeds: bool,
    pub enable_trackers: bool,
    pub upload_blocked: bool,
    pub source_filter: i32,
    pub max_web_seed_connections: i32,
    pub web_seed_stall_timeout_seconds: i32,
    pub web_seed_stall_rate_bytes: i32,
    pub web_seed_dwell_seconds: i32,
    pub web_seed_stall_limit: i32,
    pub connections_limit: u32,
    pub nat_traversal: NatTraversal,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            download_dir: PathBuf::from("."),
            state_dir: None,
            user_agent: None,
            extra_trackers: Vec::new(),
            listen_port_start: 0,
            listen_port_end: 0,
            enable_dht: true,
            enable_lsd: false,
            upload_rate_limit: 0,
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
            proxy_mode: ProxyMode::Auto,
            proxy_url: None,
            no_proxy: None,
            nat_traversal: NatTraversal::Auto,
            tls_ca_bundle: None,
        }
    }
}

/// A libtorrent session. Shut it down with [`Session::shutdown`] to persist
/// resume data; dropping also shuts down but discards persistence errors.
pub struct Session {
    handle: *mut ffi::NseSession,
    closed: AtomicBool,
}

unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    /// Probes the platform's current network cost. No session is needed;
    /// equivalent to the crate-level [`probe_network_cost`]. See there for
    /// platform behaviour.
    pub fn probe_network_cost() -> Result<NetworkCost> {
        probe_network_cost()
    }

    /// Creates a session. Fails if the linked shim ABI version does not match.
    pub fn new(config: &SessionConfig) -> Result<Session> {
        ensure_abi()?;
        if config.download_dir.as_os_str().is_empty() {
            return Err(EngineError::InvalidArgument(
                "download_dir must not be empty".to_owned(),
            ));
        }
        let download_dir = path_cstring("download_dir", &config.download_dir)?;
        let state_dir = match &config.state_dir {
            Some(path) if !path.as_os_str().is_empty() => Some(path_cstring("state_dir", path)?),
            Some(_) => {
                return Err(EngineError::InvalidArgument(
                    "state_dir must not be empty when set".to_owned(),
                ))
            }
            None => None,
        };
        let user_agent = match &config.user_agent {
            Some(text) => Some(string_cstring("user_agent", text)?),
            None => None,
        };
        let extra_trackers = config
            .extra_trackers
            .iter()
            .map(|tracker| string_cstring("extra_trackers", tracker))
            .collect::<Result<Vec<CString>>>()?;
        let extra_tracker_ptrs = extra_trackers
            .iter()
            .map(|s| s.as_ptr())
            .collect::<Vec<_>>();
        let upload_rate_limit = i64::try_from(config.upload_rate_limit).map_err(|_| {
            EngineError::InvalidArgument("upload_rate_limit is too large".to_owned())
        })?;
        let download_rate_limit = i64::try_from(config.download_rate_limit).map_err(|_| {
            EngineError::InvalidArgument("download_rate_limit is too large".to_owned())
        })?;
        if download_rate_limit > i32::MAX as i64 {
            return Err(EngineError::InvalidArgument(
                "download_rate_limit must be within 0..=2147483647".to_owned(),
            ));
        }
        if !(0..=2).contains(&config.source_filter) {
            return Err(EngineError::InvalidArgument(
                "source_filter must be 0, 1, or 2".to_owned(),
            ));
        }
        if config.max_web_seed_connections < 0 {
            return Err(EngineError::InvalidArgument(
                "max_web_seed_connections must not be negative".to_owned(),
            ));
        }
        for (name, value) in [
            (
                "web_seed_stall_timeout_seconds",
                config.web_seed_stall_timeout_seconds,
            ),
            (
                "web_seed_stall_rate_bytes",
                config.web_seed_stall_rate_bytes,
            ),
            ("web_seed_dwell_seconds", config.web_seed_dwell_seconds),
            ("web_seed_stall_limit", config.web_seed_stall_limit),
        ] {
            if value < 0 {
                return Err(EngineError::InvalidArgument(format!(
                    "{name} must not be negative"
                )));
            }
        }
        let proxy_mode = match config.proxy_mode {
            ProxyMode::Auto => ffi::NSE_PROXY_AUTO,
            ProxyMode::Disabled => ffi::NSE_PROXY_DISABLED,
            ProxyMode::Explicit => ffi::NSE_PROXY_EXPLICIT,
        };
        let (proxy_url, no_proxy) = if config.proxy_mode == ProxyMode::Explicit {
            let url = match &config.proxy_url {
                Some(url) if !url.is_empty() => string_cstring("proxy_url", url)?,
                Some(_) => {
                    return Err(EngineError::InvalidArgument(
                        "proxy_url must not be empty when set".to_owned(),
                    ))
                }
                None => {
                    return Err(EngineError::InvalidArgument(
                        "proxy_url is required in explicit proxy mode".to_owned(),
                    ))
                }
            };
            let no_proxy = config
                .no_proxy
                .as_deref()
                .map(|text| string_cstring("no_proxy", text))
                .transpose()?;
            (Some(url), no_proxy)
        } else {
            if config.proxy_url.is_some() {
                return Err(EngineError::InvalidArgument(
                    "proxy_url is only valid in explicit proxy mode".to_owned(),
                ));
            }
            if config.no_proxy.is_some() {
                return Err(EngineError::InvalidArgument(
                    "no_proxy is only valid in explicit proxy mode".to_owned(),
                ));
            }
            (None, None)
        };

        let tls_ca_bundle = config
            .tls_ca_bundle
            .as_deref()
            .map(|path| {
                let text = path.to_str().ok_or_else(|| {
                    EngineError::InvalidArgument("tls_ca_bundle path is not valid UTF-8".to_owned())
                })?;
                string_cstring("tls_ca_bundle", text)
            })
            .transpose()?;

        let raw = NseSessionConfig {
            download_dir: download_dir.as_ptr(),
            state_dir: state_dir.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            user_agent: user_agent.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            extra_trackers: if extra_tracker_ptrs.is_empty() {
                ptr::null()
            } else {
                extra_tracker_ptrs.as_ptr()
            },
            extra_tracker_count: i32::try_from(extra_tracker_ptrs.len())
                .map_err(|_| EngineError::InvalidArgument("too many extra trackers".to_owned()))?,
            listen_port_start: i32::from(config.listen_port_start),
            listen_port_end: i32::from(config.listen_port_end),
            enable_dht: i32::from(config.enable_dht),
            enable_lsd: i32::from(config.enable_lsd),
            upload_rate_limit,
            source_filter: config.source_filter,
            max_web_seed_connections: config.max_web_seed_connections,
            web_seed_stall_timeout_seconds: config.web_seed_stall_timeout_seconds,
            web_seed_stall_rate_bytes: config.web_seed_stall_rate_bytes,
            web_seed_dwell_seconds: config.web_seed_dwell_seconds,
            web_seed_stall_limit: config.web_seed_stall_limit,
            proxy_mode,
            proxy_url: proxy_url.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            no_proxy: no_proxy.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            nat_traversal: config.nat_traversal.as_ffi(),
            download_rate_limit,
            enable_peers: i32::from(config.enable_peers),
            enable_web_seeds: i32::from(config.enable_web_seeds),
            enable_trackers: i32::from(config.enable_trackers),
            block_upload: i32::from(config.upload_blocked),
            tls_ca_bundle: tls_ca_bundle.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        };

        let mut handle: *mut ffi::NseSession = ptr::null_mut();
        let code = unsafe { ffi::nse_session_create(&raw, &mut handle) };
        check(code)?;
        if handle.is_null() {
            return Err(EngineError::Internal(
                "nse_session_create returned success without a session".to_owned(),
            ));
        }
        Ok(Session {
            handle,
            closed: AtomicBool::new(false),
        })
    }

    /// Stops all torrents, saves resume data and the session state, and stops
    /// libtorrent. Idempotent. A failure is reported once; calling again
    /// returns `Ok(())`.
    pub fn shutdown(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        check(unsafe { ffi::nse_session_shutdown(self.handle) })
    }

    /// The port the session is actually listening on.
    pub fn listen_port(&self) -> Result<u16> {
        let value = unsafe { ffi::nse_session_listen_port(self.handle) };
        if value < 0 {
            return Err(error_from_code(value));
        }
        u16::try_from(value)
            .map_err(|_| EngineError::Internal(format!("invalid listen port {value}")))
    }

    /// Snapshot of the router port-mapping state. Drains queued libtorrent
    /// alerts to refresh the snapshot.
    pub fn port_mapping(&self) -> Result<PortMappingState> {
        let mut raw = ffi::NsePortMappingState::default();
        check(unsafe { ffi::nse_session_port_mapping_state(self.handle, &mut raw) })?;
        let nat_traversal = match raw.nat_traversal {
            ffi::NSE_NAT_OFF => NatTraversal::Off,
            ffi::NSE_NAT_AUTO => NatTraversal::Auto,
            ffi::NSE_NAT_UPNP => NatTraversal::Upnp,
            ffi::NSE_NAT_NATPMP => NatTraversal::Natpmp,
            _ => NatTraversal::Off,
        };
        let transport = match raw.transport {
            1 => "natpmp".to_owned(),
            2 => "upnp".to_owned(),
            _ => "none".to_owned(),
        };
        Ok(PortMappingState {
            nat_traversal,
            mapped: raw.mapped != 0,
            transport,
            external_port: u16::try_from(raw.external_port.max(0)).unwrap_or(0),
            last_error: c_char_array_to_string(&raw.last_error),
            external_address: c_char_array_to_string(&raw.external_address),
        })
    }

    /// Changes the upload rate limit (0 = unlimited) on the running session.
    pub fn set_upload_rate_limit(&self, bytes_per_second: u64) -> Result<()> {
        let value = i64::try_from(bytes_per_second).map_err(|_| {
            EngineError::InvalidArgument("upload_rate_limit is too large".to_owned())
        })?;
        check(unsafe { ffi::nse_session_set_upload_rate_limit(self.handle, value) })
    }

    /// Applies the upload rate limit and the hard upload block together.
    pub fn set_upload_state(&self, bytes_per_second: u64, blocked: bool) -> Result<()> {
        let value = i64::try_from(bytes_per_second).map_err(|_| {
            EngineError::InvalidArgument("upload_rate_limit is too large".to_owned())
        })?;
        check(unsafe { ffi::nse_session_set_upload_state(self.handle, value, i32::from(blocked)) })
    }

    /// Aggregate snapshot over every torrent in the session.
    pub fn session_totals(&self) -> Result<SessionTotals> {
        let mut raw = NseSessionTotals::default();
        check(unsafe { ffi::nse_session_totals(self.handle, &mut raw) })?;
        Ok(SessionTotals {
            torrent_count: raw.torrent_count.max(0) as u32,
            num_peers: raw.num_peers.max(0) as u32,
            num_seeds: raw.num_seeds.max(0) as u32,
            total_upload: raw.total_upload.max(0) as u64,
            total_download: raw.total_download.max(0) as u64,
            upload_rate: raw.upload_rate.max(0) as u64,
            download_rate: raw.download_rate.max(0) as u64,
        })
    }

    /// Live diagnostics JSON: per-torrent libtorrent status, peer entries,
    /// web-seed state and NS scheduler state.
    ///
    /// Use this only when a diagnostics sink is active. The call synchronously
    /// serializes the current session state and is not meant for hot paths.
    pub fn diagnostics_json(&self) -> Result<String> {
        let required =
            unsafe { ffi::nse_session_diagnostics_json(self.handle, ptr::null_mut(), 0) };
        if required < 0 {
            return Err(error_from_code(required as i32));
        }
        if required == 0 {
            return Ok(String::new());
        }
        let mut buffer = vec![0u8; required as usize];
        let written = unsafe {
            ffi::nse_session_diagnostics_json(
                self.handle,
                buffer.as_mut_ptr() as *mut c_char,
                required,
            )
        };
        if written < 0 {
            return Err(error_from_code(written as i32));
        }
        let length = (written as usize).min(buffer.len()).saturating_sub(1);
        Ok(String::from_utf8_lossy(&buffer[..length]).into_owned())
    }

    /// Enable or disable engine diagnostic event capture. When enabled,
    /// libtorrent alerts are retained for [`Self::diagnostics_events_json`].
    pub fn set_diagnostics_enabled(&self, enabled: bool) -> Result<()> {
        check(unsafe { ffi::nse_session_set_diagnostics_enabled(self.handle, i32::from(enabled)) })
    }

    /// Drain queued libtorrent alerts as a JSON array of event objects.
    /// The returned string is `[]` when diagnostics are disabled or no alerts
    /// are pending.
    pub fn diagnostics_events_json(&self) -> Result<String> {
        loop {
            let required = unsafe {
                ffi::nse_session_diagnostics_events_json(self.handle, ptr::null_mut(), 0)
            };
            if required < 0 {
                return Err(error_from_code(required as i32));
            }
            if required == 0 {
                return Ok("[]".to_owned());
            }
            let mut buffer = vec![0u8; required as usize];
            let written = unsafe {
                ffi::nse_session_diagnostics_events_json(
                    self.handle,
                    buffer.as_mut_ptr() as *mut c_char,
                    required,
                )
            };
            if written < 0 {
                if written == i64::from(ffi::NSE_ERR_BUFFER_TOO_SMALL) {
                    continue;
                }
                return Err(error_from_code(written as i32));
            }
            let length = (written as usize).min(buffer.len()).saturating_sub(1);
            return Ok(String::from_utf8_lossy(&buffer[..length]).into_owned());
        }
    }

    /// Cumulative upload bytes for every torrent currently in the session.
    ///
    /// A torrent that is removed is absent from later snapshots; callers
    /// should retain their own per-torrent watermarks while it is active.
    pub fn torrent_uploads(&self) -> Result<Vec<(TorrentId, u64)>> {
        loop {
            let mut count = 0_i32;
            let code = unsafe {
                ffi::nse_session_upload_snapshot(self.handle, ptr::null_mut(), 0, &mut count)
            };
            if code != ffi::NSE_ERR_BUFFER_TOO_SMALL {
                check(code)?;
                return Ok(Vec::new());
            }
            if count <= 0 {
                return Ok(Vec::new());
            }
            let capacity = count as usize;
            let mut raw = vec![NseTorrentUpload::default(); capacity];
            let mut filled = 0_i32;
            let code = unsafe {
                ffi::nse_session_upload_snapshot(self.handle, raw.as_mut_ptr(), count, &mut filled)
            };
            if code == ffi::NSE_ERR_BUFFER_TOO_SMALL {
                if filled <= count {
                    return Err(EngineError::Internal(
                        "upload snapshot grew without reporting a new count".to_owned(),
                    ));
                }
                continue;
            }
            check(code)?;
            let filled = filled.max(0) as usize;
            let mut uploads = Vec::with_capacity(filled.min(raw.len()));
            for entry in raw.iter().take(filled) {
                let text = unsafe { CStr::from_ptr(entry.id.as_ptr()) }
                    .to_str()
                    .map_err(|_| {
                        EngineError::Internal("upload snapshot id is not valid UTF-8".to_owned())
                    })?;
                uploads.push((text.parse::<TorrentId>()?, entry.total_upload.max(0) as u64));
            }
            return Ok(uploads);
        }
    }

    /// Adds a torrent from `.torrent` bytes.
    pub fn add_torrent(&self, bytes: &[u8], options: &AddTorrentOptions) -> Result<TorrentId> {
        if bytes.is_empty() {
            return Err(EngineError::InvalidArgument(
                "torrent bytes must not be empty".to_owned(),
            ));
        }
        let length = i64::try_from(bytes.len())
            .map_err(|_| EngineError::InvalidArgument("torrent is too large".to_owned()))?;
        let save_path = path_cstring("save_path", &options.save_path)?;
        let selected = options
            .selected_files
            .as_ref()
            .map(|files| {
                files
                    .iter()
                    .map(|&index| u32_to_i32("selected_files", index))
                    .collect::<Result<Vec<i32>>>()
            })
            .transpose()?;
        let rename_targets = options
            .renames
            .iter()
            .map(|(_, target)| path_cstring("renames", target))
            .collect::<Result<Vec<CString>>>()?;
        let renames = options
            .renames
            .iter()
            .zip(rename_targets.iter())
            .map(|((index, _), target)| {
                Ok(NseFileRename {
                    file_index: u32_to_i32("renames", *index)?,
                    target_path: target.as_ptr(),
                })
            })
            .collect::<Result<Vec<NseFileRename>>>()?;
        let peers = options
            .initial_peers
            .iter()
            .map(|peer| string_cstring("initial_peers", peer))
            .collect::<Result<Vec<CString>>>()?;
        let peer_ptrs = peers.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
        let mirrors = mirror_hosts_ffi(&options.web_seed_mirrors)?;
        let mut flags = 0;
        if options.paused {
            flags |= ffi::NSE_ADD_PAUSED;
        }
        if options.seed_mode {
            flags |= ffi::NSE_ADD_SEED_MODE;
        }
        if options.force_recheck {
            flags |= ffi::NSE_ADD_FORCE_RECHECK;
        }

        let raw = NseAddTorrentParams {
            torrent_bytes: bytes.as_ptr(),
            torrent_bytes_len: length,
            magnet_uri: ptr::null(),
            save_path: save_path.as_ptr(),
            flags,
            selected_files: selected.as_ref().map_or(ptr::null(), |f| f.as_ptr()),
            selected_file_count: selected.as_ref().map_or(0, |f| f.len() as i32),
            renames: renames.as_ptr(),
            rename_count: renames.len() as i32,
            resume_data: options
                .resume_data
                .as_ref()
                .map_or(ptr::null(), |d| d.as_ptr()),
            resume_data_len: options.resume_data.as_ref().map_or(0, |d| d.len() as i64),
            initial_peers: if peer_ptrs.is_empty() {
                ptr::null()
            } else {
                peer_ptrs.as_ptr()
            },
            initial_peer_count: i32::try_from(peer_ptrs.len())
                .map_err(|_| EngineError::InvalidArgument("too many initial peers".to_owned()))?,
            web_seed_mirror_hosts: if mirrors.hosts.is_empty() {
                ptr::null()
            } else {
                mirrors.hosts.as_ptr()
            },
            web_seed_mirror_host_count: mirrors.hosts.len() as i32,
            max_connections: options.max_connections.unwrap_or(-1),
        };
        let result = self.add_raw(&raw);
        // keep the mirror buffers (pointed to by raw) alive across the call.
        drop(mirrors);
        result
    }

    /// Adds a torrent from a magnet URI (metadata is fetched asynchronously
    /// from peers).
    pub fn add_magnet(&self, magnet_uri: &str, options: &MagnetOptions) -> Result<TorrentId> {
        let magnet = string_cstring("magnet_uri", magnet_uri)?;
        let save_path = path_cstring("save_path", &options.save_path)?;
        let peers = options
            .initial_peers
            .iter()
            .map(|peer| string_cstring("initial_peers", peer))
            .collect::<Result<Vec<CString>>>()?;
        let peer_ptrs = peers.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
        let raw = NseAddTorrentParams {
            torrent_bytes: ptr::null(),
            torrent_bytes_len: 0,
            magnet_uri: magnet.as_ptr(),
            save_path: save_path.as_ptr(),
            flags: if options.paused {
                ffi::NSE_ADD_PAUSED
            } else {
                0
            },
            selected_files: ptr::null(),
            selected_file_count: 0,
            renames: ptr::null(),
            rename_count: 0,
            resume_data: ptr::null(),
            resume_data_len: 0,
            initial_peers: if peer_ptrs.is_empty() {
                ptr::null()
            } else {
                peer_ptrs.as_ptr()
            },
            initial_peer_count: i32::try_from(peer_ptrs.len())
                .map_err(|_| EngineError::InvalidArgument("too many initial peers".to_owned()))?,
            web_seed_mirror_hosts: ptr::null(),
            web_seed_mirror_host_count: 0,
            max_connections: -1,
        };
        self.add_raw(&raw)
    }

    fn add_raw(&self, raw: &NseAddTorrentParams) -> Result<TorrentId> {
        let mut buffer = [0 as c_char; ffi::NSE_MAX_ID_LEN];
        let code = unsafe {
            ffi::nse_session_add_torrent(self.handle, raw, buffer.as_mut_ptr(), buffer.len() as i32)
        };
        check(code)?;
        let id = unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_str()
            .map_err(|_| {
                EngineError::Internal("engine returned a non-UTF-8 torrent id".to_owned())
            })?;
        Ok(TorrentId(id.to_owned()))
    }

    /// Returns the torrent's metadata (as a `.torrent` file) for a torrent
    /// that already has metadata.
    pub fn torrent_info(&self, id: &TorrentId) -> Result<TorrentInfo> {
        let id = id_cstring(id)?;
        let mut raw: *mut ffi::NseTorrentInfo = ptr::null_mut();
        let code = unsafe { ffi::nse_session_torrent_info(self.handle, id.as_ptr(), &mut raw) };
        check(code)?;
        if raw.is_null() {
            return Err(EngineError::Internal(
                "nse_session_torrent_info returned success without metadata".to_owned(),
            ));
        }
        Ok(TorrentInfo { raw })
    }

    /// Current status of a torrent. Honours all libtorrent status fields
    /// needed for accurate progress (including partial blocks in totals).
    pub fn torrent_status(&self, id: &TorrentId) -> Result<TorrentStatus> {
        let id = id_cstring(id)?;
        let mut out = NseTorrentStatus::default();
        let mut error_buffer = [0 as c_char; 1024];
        let code = unsafe {
            ffi::nse_session_torrent_status(
                self.handle,
                id.as_ptr(),
                &mut out,
                error_buffer.as_mut_ptr(),
                error_buffer.len() as i32,
            )
        };
        if code != ffi::NSE_OK {
            let detail = unsafe { CStr::from_ptr(error_buffer.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            if detail.is_empty() {
                return Err(error_from_code(code));
            }
            return Err(EngineError::Libtorrent(detail));
        }
        Ok(TorrentStatus {
            state: TorrentState::from_code(out.state),
            has_metadata: out.has_metadata != 0,
            is_seeding: out.is_seeding != 0,
            is_finished: out.is_finished != 0,
            is_paused: out.is_paused != 0,
            errc: out.errc,
            progress: out.progress,
            num_peers: out.num_peers.max(0) as u32,
            num_seeds: out.num_seeds.max(0) as u32,
            num_complete: out.num_complete,
            num_incomplete: out.num_incomplete,
            total: out.total.max(0) as u64,
            total_done: out.total_done.max(0) as u64,
            total_wanted: out.total_wanted.max(0) as u64,
            total_wanted_done: out.total_wanted_done.max(0) as u64,
            total_upload: out.total_upload.max(0) as u64,
            total_download: out.total_download.max(0) as u64,
            upload_payload_rate: out.upload_payload_rate.max(0) as u64,
            download_payload_rate: out.download_payload_rate.max(0) as u64,
        })
    }

    /// Exports the torrent's metainfo (`.torrent` file) from the session.
    pub fn torrent_metadata(&self, id: &TorrentId) -> Result<Vec<u8>> {
        let id = id_cstring(id)?;
        let needed = check_i64(unsafe {
            ffi::nse_session_torrent_export(self.handle, id.as_ptr(), ptr::null_mut(), 0)
        })?;
        let mut capacity = needed;
        loop {
            let mut buffer = vec![0u8; capacity as usize];
            let written = unsafe {
                ffi::nse_session_torrent_export(
                    self.handle,
                    id.as_ptr(),
                    buffer.as_mut_ptr(),
                    capacity,
                )
            };
            if written < 0 {
                return Err(error_from_code(written as i32));
            }
            if written <= capacity {
                buffer.truncate(written as usize);
                return Ok(buffer);
            }
            capacity = written;
        }
    }

    /// Pauses the torrent (stops all peer and web activity).
    pub fn pause_torrent(&self, id: &TorrentId) -> Result<()> {
        let id = id_cstring(id)?;
        check(unsafe { ffi::nse_session_torrent_pause(self.handle, id.as_ptr()) })
    }

    /// Resumes a paused torrent. The torrent is unmanaged afterwards (Rust
    /// drives pause/resume), so libtorrent's queue will not pause it again.
    pub fn resume_torrent(&self, id: &TorrentId) -> Result<()> {
        let id = id_cstring(id)?;
        check(unsafe { ffi::nse_session_torrent_resume(self.handle, id.as_ptr()) })
    }

    /// Schedules a full re-check of the on-disk data.
    pub fn force_recheck(&self, id: &TorrentId) -> Result<()> {
        let id = id_cstring(id)?;
        check(unsafe { ffi::nse_session_torrent_force_recheck(self.handle, id.as_ptr()) })
    }

    /// Flushes the torrent's disk cache and waits for libtorrent's
    /// `cache_flushed_alert`. The wait is bounded by `timeout`; a timeout is
    /// reported as success because the flush is best-effort.
    pub fn flush_torrent(&self, id: &TorrentId, timeout: std::time::Duration) -> Result<()> {
        let id = id_cstring(id)?;
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        check(unsafe { ffi::nse_session_torrent_flush(self.handle, id.as_ptr(), timeout_ms) })
    }

    /// Requests a tracker reannounce for the torrent.
    pub fn force_reannounce(&self, id: &TorrentId) -> Result<()> {
        let id = id_cstring(id)?;
        check(unsafe { ffi::nse_session_torrent_force_reannounce(self.handle, id.as_ptr()) })
    }

    /// Applies a new session-wide connection limit. 0 restores libtorrent's default.
    pub fn set_connections_limit(&self, limit: u32) -> Result<()> {
        let limit = u32_to_i32("connections_limit", limit)?;
        check(unsafe { ffi::nse_session_set_connections_limit(self.handle, limit) })
    }

    /// Applies new proxy settings to the live session.
    ///
    /// Explicit mode requires `proxy_url` and rejects the other modes when
    /// either field is supplied. Auto mode re-reads the environment and the
    /// platform proxy configuration.
    pub fn set_proxy(
        &self,
        mode: ProxyMode,
        proxy_url: Option<&str>,
        no_proxy: Option<&str>,
    ) -> Result<()> {
        let mode = match mode {
            ProxyMode::Auto => ffi::NSE_PROXY_AUTO,
            ProxyMode::Disabled => ffi::NSE_PROXY_DISABLED,
            ProxyMode::Explicit => ffi::NSE_PROXY_EXPLICIT,
        };
        let (proxy_url, no_proxy) = if mode == ffi::NSE_PROXY_EXPLICIT {
            let url = match proxy_url {
                Some(url) if !url.is_empty() => string_cstring("proxy_url", url)?,
                _ => {
                    return Err(EngineError::InvalidArgument(
                        "proxy_url must not be empty in explicit proxy mode".to_owned(),
                    ))
                }
            };
            let no_proxy = no_proxy
                .map(|text| string_cstring("no_proxy", text))
                .transpose()?;
            (Some(url), no_proxy)
        } else {
            if proxy_url.is_some() || no_proxy.is_some() {
                return Err(EngineError::InvalidArgument(
                    "proxy_url and no_proxy require explicit proxy mode".to_owned(),
                ));
            }
            (None, None)
        };
        check(unsafe {
            ffi::nse_session_set_proxy(
                self.handle,
                mode,
                proxy_url.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                no_proxy.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            )
        })
    }

    /// Applies the mutable session settings to the live session.
    pub fn apply_settings(&self, settings: &RuntimeSettings) -> Result<()> {
        if !(0..=2).contains(&settings.source_filter) {
            return Err(EngineError::InvalidArgument(
                "source_filter must be 0, 1, or 2".to_owned(),
            ));
        }
        if settings.max_web_seed_connections < 0 {
            return Err(EngineError::InvalidArgument(
                "max_web_seed_connections must not be negative".to_owned(),
            ));
        }
        if settings.download_rate_limit > i32::MAX as u64 {
            return Err(EngineError::InvalidArgument(
                "download_rate_limit must be within 0..=2147483647".to_owned(),
            ));
        }
        for (name, value) in [
            (
                "web_seed_stall_timeout_seconds",
                settings.web_seed_stall_timeout_seconds,
            ),
            (
                "web_seed_stall_rate_bytes",
                settings.web_seed_stall_rate_bytes,
            ),
            ("web_seed_dwell_seconds", settings.web_seed_dwell_seconds),
            ("web_seed_stall_limit", settings.web_seed_stall_limit),
        ] {
            if value < 0 {
                return Err(EngineError::InvalidArgument(format!(
                    "{name} must not be negative"
                )));
            }
        }
        if settings.connections_limit > i32::MAX as u32 {
            return Err(EngineError::InvalidArgument(
                "connections_limit is too large".to_owned(),
            ));
        }
        let user_agent = match settings.user_agent.as_deref() {
            Some(text) if !text.is_empty() => Some(string_cstring("user_agent", text)?),
            _ => None,
        };
        let raw = NseRuntimeSettings {
            user_agent: user_agent.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            enable_dht: i32::from(settings.enable_dht),
            enable_lsd: i32::from(settings.enable_lsd),
            source_filter: settings.source_filter,
            max_web_seed_connections: settings.max_web_seed_connections,
            web_seed_stall_timeout_seconds: settings.web_seed_stall_timeout_seconds,
            web_seed_stall_rate_bytes: settings.web_seed_stall_rate_bytes,
            web_seed_dwell_seconds: settings.web_seed_dwell_seconds,
            web_seed_stall_limit: settings.web_seed_stall_limit,
            connections_limit: settings.connections_limit as i32,
            nat_traversal: settings.nat_traversal.as_ffi(),
            download_rate_limit: settings.download_rate_limit as i64,
            enable_peers: i32::from(settings.enable_peers),
            enable_web_seeds: i32::from(settings.enable_web_seeds),
            enable_trackers: i32::from(settings.enable_trackers),
            block_upload: i32::from(settings.upload_blocked),
        };
        check(unsafe { ffi::nse_session_apply_settings(self.handle, &raw) })
    }

    /// Sets the wanted files. `None` wants every file; `Some(&[])` wants no
    /// file; `Some(files)` wants exactly the listed indices. Indices outside
    /// the torrent's file list are rejected. libtorrent tracks selection per
    /// piece: wanting any part of a file pulls in every piece it overlaps.
    pub fn set_file_priorities(
        &self,
        id: &TorrentId,
        selected_files: Option<&[u32]>,
    ) -> Result<()> {
        let id = id_cstring(id)?;
        let selected = selected_files
            .map(|files| {
                files
                    .iter()
                    .map(|&index| u32_to_i32("selected_files", index))
                    .collect::<Result<Vec<i32>>>()
            })
            .transpose()?;
        let (pointer, len) = match &selected {
            Some(files) => (files.as_ptr(), files.len() as i32),
            None => (ptr::null(), 0),
        };
        check(unsafe {
            ffi::nse_session_torrent_set_file_priorities(self.handle, id.as_ptr(), pointer, len)
        })
    }

    /// Renames a file inside the torrent (asynchronously executed by
    /// libtorrent; missing parent directories are created).
    pub fn rename_file(&self, id: &TorrentId, file_index: u32, target_path: &Path) -> Result<()> {
        let id = id_cstring(id)?;
        let index = u32_to_i32("file_index", file_index)?;
        let target = path_cstring("target_path", target_path)?;
        check(unsafe {
            ffi::nse_session_torrent_rename_file(self.handle, id.as_ptr(), index, target.as_ptr())
        })
    }

    /// Removes the torrent from the session. When `delete_files` is true the
    /// torrent's files are deleted through libtorrent's remove flags.
    pub fn remove_torrent(&self, id: &TorrentId, delete_files: bool) -> Result<()> {
        let id = id_cstring(id)?;
        check(unsafe {
            ffi::nse_session_torrent_remove(self.handle, id.as_ptr(), i32::from(delete_files))
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe { ffi::nse_session_destroy(self.handle) };
    }
}

/// One mount entry of a prepared Nodestone (NCP) `web_seed_mirrors` host.
///
/// `from` is the literal prefix matched against a file's NCP-URL-encoded
/// subpath below the host directory; an empty prefix matches every subpath.
/// `to` contains already expanded and validated absolute `http(s)` mirror
/// base URLs without a trailing `/`, userinfo, query or fragment. The SDK
/// core performs `${VAR}` expansion and validation before calling the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSeedMirrorMount {
    pub from: String,
    pub to: Vec<String>,
}

/// One host entry of a prepared Nodestone (NCP) `web_seed_mirrors` table.
///
/// The host is the normalized origin host (`host` or `host:port`) as it
/// appears in the file tree's first level. A host present in
/// [`AddTorrentOptions::web_seed_mirrors`] is authoritative for that host:
/// an empty `mounts` list (or an invalid list such as duplicate `from`
/// values) yields no mirror URLs and suppresses the legacy
/// `info["ns-mirrors"]` fallback for that host. A host absent from the table
/// falls back to legacy mirrors when the torrent carries them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSeedMirrorHost {
    pub host: String,
    pub mounts: Vec<WebSeedMirrorMount>,
}

struct MirrorHostsFfi {
    hosts: Vec<NseWebSeedMirrorHost>,
    _host_strings: Vec<CString>,
    _from_strings: Vec<Vec<CString>>,
    _to_strings: Vec<Vec<Vec<CString>>>,
    _to_ptrs: Vec<Vec<Vec<*const c_char>>>,
    _mounts: Vec<Vec<NseWebSeedMirrorMount>>,
}

fn mirror_hosts_ffi(table: &[WebSeedMirrorHost]) -> Result<MirrorHostsFfi> {
    i32::try_from(table.len())
        .map_err(|_| EngineError::InvalidArgument("too many web_seed_mirrors hosts".to_owned()))?;

    let mut host_strings = Vec::with_capacity(table.len());
    let mut from_strings: Vec<Vec<CString>> = Vec::with_capacity(table.len());
    let mut to_strings: Vec<Vec<Vec<CString>>> = Vec::with_capacity(table.len());
    let mut to_ptrs: Vec<Vec<Vec<*const c_char>>> = Vec::with_capacity(table.len());
    let mut mounts: Vec<Vec<NseWebSeedMirrorMount>> = Vec::with_capacity(table.len());

    for host in table {
        if host.host.is_empty() {
            return Err(EngineError::InvalidArgument(
                "web_seed_mirrors host must not be empty".to_owned(),
            ));
        }
        i32::try_from(host.mounts.len()).map_err(|_| {
            EngineError::InvalidArgument("too many web_seed_mirrors mounts".to_owned())
        })?;
        host_strings.push(string_cstring("web_seed_mirrors host", &host.host)?);

        let mut host_froms = Vec::with_capacity(host.mounts.len());
        let mut host_tos = Vec::with_capacity(host.mounts.len());
        let mut host_to_ptrs = Vec::with_capacity(host.mounts.len());
        let mut host_mounts = Vec::with_capacity(host.mounts.len());
        for mount in &host.mounts {
            let from = string_cstring("web_seed_mirrors from", &mount.from)?;
            let to = mount
                .to
                .iter()
                .map(|base| string_cstring("web_seed_mirrors to", base))
                .collect::<Result<Vec<CString>>>()?;
            let to_count = i32::try_from(to.len()).map_err(|_| {
                EngineError::InvalidArgument("too many web_seed_mirrors to entries".to_owned())
            })?;
            let ptrs = to.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
            host_mounts.push(NseWebSeedMirrorMount {
                from: from.as_ptr(),
                to: if ptrs.is_empty() {
                    ptr::null()
                } else {
                    ptrs.as_ptr()
                },
                to_count,
            });
            host_froms.push(from);
            host_tos.push(to);
            host_to_ptrs.push(ptrs);
        }
        from_strings.push(host_froms);
        to_strings.push(host_tos);
        to_ptrs.push(host_to_ptrs);
        mounts.push(host_mounts);
    }

    let mut hosts = Vec::with_capacity(table.len());
    for (index, host) in table.iter().enumerate() {
        let host_mounts = &mounts[index];
        hosts.push(NseWebSeedMirrorHost {
            host: host_strings[index].as_ptr(),
            mounts: if host_mounts.is_empty() {
                ptr::null()
            } else {
                host_mounts.as_ptr()
            },
            mount_count: i32::try_from(host.mounts.len()).map_err(|_| {
                EngineError::InvalidArgument("too many web_seed_mirrors mounts".to_owned())
            })?,
        });
    }

    Ok(MirrorHostsFfi {
        hosts,
        _host_strings: host_strings,
        _from_strings: from_strings,
        _to_strings: to_strings,
        _to_ptrs: to_ptrs,
        _mounts: mounts,
    })
}

/// Options for [`Session::add_torrent`].
#[derive(Debug, Clone)]
pub struct AddTorrentOptions {
    pub save_path: PathBuf,
    pub paused: bool,
    /// Assume all files are present; libtorrent checks them before seeding.
    pub seed_mode: bool,
    /// Verify existing files against the piece hashes.
    pub force_recheck: bool,
    /// `None` = all files; `Some(files)` = only these indices (an empty list
    /// selects no file). Selection is piece-granular: wanting any part of a
    /// file pulls in every piece it overlaps.
    pub selected_files: Option<Vec<u32>>,
    /// Optional renames: `(file index, new path)`.
    pub renames: Vec<(u32, PathBuf)>,
    /// Additional peers to seed the peer list with (`ip:port`, numeric IPv4
    /// or IPv6 address).
    pub initial_peers: Vec<String>,
    /// Previously saved resume data (opaque bytes). Invalid data is rejected
    /// with [`EngineError::ResumeInvalid`].
    pub resume_data: Option<Vec<u8>>,
    /// Prepared Nodestone (NCP) `web_seed_mirrors` table from the signed
    /// manifest. Empty means the table was absent and legacy
    /// `info["ns-mirrors"]` fallback applies normally. Ignored for magnet
    /// additions (which reject a non-empty table).
    pub web_seed_mirrors: Vec<WebSeedMirrorHost>,
    /// Per-torrent connection limit written to libtorrent's
    /// `add_torrent_params::max_connections`. `None` (or a non-positive
    /// value) leaves the libtorrent default so session-wide limits apply.
    /// This is libtorrent's total torrent connection cap, so it applies to
    /// HTTP web seeds, ordinary peers and seeding connections alike.
    pub max_connections: Option<i32>,
}

impl AddTorrentOptions {
    pub fn new(save_path: impl Into<PathBuf>) -> Self {
        Self {
            save_path: save_path.into(),
            paused: false,
            seed_mode: false,
            force_recheck: false,
            selected_files: None,
            renames: Vec::new(),
            initial_peers: Vec::new(),
            resume_data: None,
            web_seed_mirrors: Vec::new(),
            max_connections: None,
        }
    }
}

/// Options for [`Session::add_magnet`].
#[derive(Debug, Clone)]
pub struct MagnetOptions {
    pub save_path: PathBuf,
    pub paused: bool,
    pub initial_peers: Vec<String>,
}

impl MagnetOptions {
    pub fn new(save_path: impl Into<PathBuf>) -> Self {
        Self {
            save_path: save_path.into(),
            paused: false,
            initial_peers: Vec::new(),
        }
    }
}

/// Parsed torrent metadata.
pub struct TorrentInfo {
    raw: *mut ffi::NseTorrentInfo,
}

unsafe impl Send for TorrentInfo {}
unsafe impl Sync for TorrentInfo {}

impl Drop for TorrentInfo {
    fn drop(&mut self) {
        unsafe { ffi::nse_torrent_info_free(self.raw) };
    }
}

impl TorrentInfo {
    /// Parses a `.torrent` file.
    pub fn parse(bytes: &[u8]) -> Result<TorrentInfo> {
        ensure_abi()?;
        if bytes.is_empty() {
            return Err(EngineError::InvalidArgument(
                "torrent bytes must not be empty".to_owned(),
            ));
        }
        let length = i64::try_from(bytes.len())
            .map_err(|_| EngineError::InvalidArgument("torrent is too large".to_owned()))?;
        let mut raw: *mut ffi::NseTorrentInfo = ptr::null_mut();
        let code = unsafe { ffi::nse_torrent_parse(bytes.as_ptr(), length, &mut raw) };
        check(code)?;
        if raw.is_null() {
            return Err(EngineError::Internal(
                "nse_torrent_parse returned success without metadata".to_owned(),
            ));
        }
        Ok(TorrentInfo { raw })
    }

    /// The torrent name (last path component for multi-file torrents).
    pub fn name(&self) -> &str {
        unsafe { CStr::from_ptr(ffi::nse_torrent_info_name(self.raw)) }
            .to_str()
            .unwrap_or("")
    }

    /// The v1 (SHA-1) info hash as hex, when the torrent has one.
    pub fn hash_v1(&self) -> Option<&str> {
        unsafe {
            let pointer = ffi::nse_torrent_info_hash_v1(self.raw);
            if pointer.is_null() {
                return None;
            }
            let bytes = CStr::from_ptr(pointer).to_bytes();
            if bytes.is_empty() {
                None
            } else {
                std::str::from_utf8(bytes).ok()
            }
        }
    }

    /// The v2 (SHA-256) info hash as hex, when the torrent has one.
    pub fn hash_v2(&self) -> Option<&str> {
        unsafe {
            let pointer = ffi::nse_torrent_info_hash_v2(self.raw);
            if pointer.is_null() {
                return None;
            }
            let bytes = CStr::from_ptr(pointer).to_bytes();
            if bytes.is_empty() {
                None
            } else {
                std::str::from_utf8(bytes).ok()
            }
        }
    }

    /// The id used to address this torrent in a session: v2 hash when
    /// present, otherwise v1.
    pub fn id(&self) -> Option<TorrentId> {
        self.hash_v2()
            .or_else(|| self.hash_v1())
            .map(|hash| TorrentId(hash.to_owned()))
    }

    pub fn total_size(&self) -> u64 {
        unsafe { ffi::nse_torrent_info_total_size(self.raw) }.max(0) as u64
    }

    pub fn piece_length(&self) -> u32 {
        unsafe { ffi::nse_torrent_info_piece_length(self.raw) }.max(0) as u32
    }

    pub fn num_files(&self) -> usize {
        unsafe { ffi::nse_torrent_info_num_files(self.raw) }.max(0) as usize
    }

    /// The file list in order. Paths are relative to the torrent's save path
    /// and use `/` separators (for a multi-file torrent they start with the
    /// torrent's root directory name).
    pub fn files(&self) -> Result<Vec<TorrentFile>> {
        let count = self.num_files();
        let mut files = Vec::with_capacity(count);
        for index in 0..count {
            let mut entry = ffi::NseFileEntry::default();
            let code = unsafe {
                ffi::nse_torrent_info_file(
                    self.raw,
                    u32_to_i32("file index", index as u32)?,
                    &mut entry,
                )
            };
            check(code)?;
            let needed = unsafe {
                ffi::nse_torrent_info_file_path(self.raw, entry.index, ptr::null_mut(), 0)
            };
            if needed < 0 {
                return Err(error_from_code(needed));
            }
            let mut buffer = vec![0u8; needed as usize + 1];
            let written = unsafe {
                ffi::nse_torrent_info_file_path(
                    self.raw,
                    entry.index,
                    buffer.as_mut_ptr() as *mut c_char,
                    buffer.len() as i32,
                )
            };
            if written < 0 {
                return Err(error_from_code(written));
            }
            let length = (written as usize).min(buffer.len().saturating_sub(1));
            let path = String::from_utf8_lossy(&buffer[..length]).into_owned();
            files.push(TorrentFile {
                index: entry.index.max(0) as u32,
                path,
                size: entry.size.max(0) as u64,
                offset: entry.offset.max(0) as u64,
                pad_file: entry.pad_file != 0,
            });
        }
        Ok(files)
    }
}

/// One file in a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFile {
    pub index: u32,
    pub path: String,
    pub size: u64,
    pub offset: u64,
    pub pad_file: bool,
}

/// Coarse libtorrent state. Downloading, seeding and stalled classification
/// are decided by Rust from these fields and progress deltas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TorrentState {
    CheckingFiles,
    CheckingResumeData,
    DownloadingMetadata,
    Downloading,
    Finished,
    Seeding,
    Unknown,
}

impl TorrentState {
    fn from_code(code: i32) -> Self {
        match code {
            ffi::NSE_TORRENT_STATE_CHECKING_FILES => TorrentState::CheckingFiles,
            ffi::NSE_TORRENT_STATE_CHECKING_RESUME_DATA => TorrentState::CheckingResumeData,
            ffi::NSE_TORRENT_STATE_DOWNLOADING_METADATA => TorrentState::DownloadingMetadata,
            ffi::NSE_TORRENT_STATE_DOWNLOADING => TorrentState::Downloading,
            ffi::NSE_TORRENT_STATE_FINISHED => TorrentState::Finished,
            ffi::NSE_TORRENT_STATE_SEEDING => TorrentState::Seeding,
            _ => TorrentState::Unknown,
        }
    }
}

/// Snapshot of one torrent as reported by libtorrent.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentStatus {
    pub state: TorrentState,
    pub has_metadata: bool,
    pub is_seeding: bool,
    pub is_finished: bool,
    pub is_paused: bool,
    /// libtorrent error code for this torrent (0 = none). A non-zero value is
    /// also reported when the torrent could not be measured.
    pub errc: i32,
    pub progress: f32,
    pub num_peers: u32,
    pub num_seeds: u32,
    pub num_complete: i32,
    pub num_incomplete: i32,
    pub total: u64,
    pub total_done: u64,
    pub total_wanted: u64,
    pub total_wanted_done: u64,
    pub total_upload: u64,
    pub total_download: u64,
    pub upload_payload_rate: u64,
    pub download_payload_rate: u64,
}

/// Aggregate session-wide rates, transfer totals and swarm counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionTotals {
    pub torrent_count: u32,
    pub num_peers: u32,
    pub num_seeds: u32,
    pub total_upload: u64,
    pub total_download: u64,
    pub upload_rate: u64,
    pub download_rate: u64,
}

/// Parses a `.torrent` file without a session.
pub fn parse_torrent(bytes: &[u8]) -> Result<TorrentInfo> {
    TorrentInfo::parse(bytes)
}
