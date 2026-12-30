//! Raw declarations for the private `nse` C ABI.
//!
//! Keep this file in lockstep with `native/engine/nse.h`. Both sides are
//! compiled from this repository at the same time; `Session::new` refuses to
//! run against a shim whose `NSE_ABI_VERSION` differs from the constant here.

#![allow(dead_code)]

use std::os::raw::c_char;

/// Must match `NSE_ABI_VERSION` in `nse.h`.
pub const NSE_ABI_VERSION: u32 = 3;

/// Bytes needed for any torrent id (64 hex chars + NUL).
pub const NSE_MAX_ID_LEN: usize = 65;

// Error codes (all failures are negative; 0 is success).
pub const NSE_OK: i32 = 0;
pub const NSE_ERR_INVALID_ARGUMENT: i32 = -1;
pub const NSE_ERR_NOT_FOUND: i32 = -2;
pub const NSE_ERR_DUPLICATE: i32 = -3;
pub const NSE_ERR_INVALID_TORRENT: i32 = -4;
pub const NSE_ERR_LIBTORRENT: i32 = -5;
pub const NSE_ERR_NOT_RUNNING: i32 = -6;
pub const NSE_ERR_NO_METADATA: i32 = -7;
pub const NSE_ERR_OUT_OF_RANGE: i32 = -8;
pub const NSE_ERR_UNSUPPORTED: i32 = -9;
pub const NSE_ERR_INTERNAL: i32 = -10;
pub const NSE_ERR_RESUME_INVALID: i32 = -11;
pub const NSE_ERR_IO: i32 = -12;
pub const NSE_ERR_BUFFER_TOO_SMALL: i32 = -13;
pub const NSE_ERR_ABI_MISMATCH: i32 = -14;

// Bit flags for `NseAddTorrentParams::flags`.
pub const NSE_ADD_PAUSED: i32 = 1 << 0;
pub const NSE_ADD_SEED_MODE: i32 = 1 << 1;
pub const NSE_ADD_FORCE_RECHECK: i32 = 1 << 2;

// `NseTorrentStatus::state` values.
pub const NSE_TORRENT_STATE_CHECKING_FILES: i32 = 0;
pub const NSE_TORRENT_STATE_CHECKING_RESUME_DATA: i32 = 1;
pub const NSE_TORRENT_STATE_DOWNLOADING_METADATA: i32 = 2;
pub const NSE_TORRENT_STATE_DOWNLOADING: i32 = 3;
pub const NSE_TORRENT_STATE_FINISHED: i32 = 4;
pub const NSE_TORRENT_STATE_SEEDING: i32 = 5;
pub const NSE_TORRENT_STATE_UNKNOWN: i32 = 6;

// `NseSessionConfig::proxy_mode` values.
pub const NSE_PROXY_AUTO: i32 = 0;
pub const NSE_PROXY_DISABLED: i32 = 1;
pub const NSE_PROXY_EXPLICIT: i32 = 2;

// `NseSessionConfig::nat_traversal` values.
pub const NSE_NAT_OFF: i32 = 0;
pub const NSE_NAT_AUTO: i32 = 1;
pub const NSE_NAT_UPNP: i32 = 2;
pub const NSE_NAT_NATPMP: i32 = 3;

pub const NSE_MAX_PORT_MAPPING_ERROR_LEN: usize = 256;
pub const NSE_MAX_EXTERNAL_ADDRESS_LEN: usize = 64;

// `nse_probe_network_cost` results.
pub const NSE_NETWORK_COST_UNKNOWN: u32 = 0;
pub const NSE_NETWORK_COST_UNMETERED: u32 = 1;
pub const NSE_NETWORK_COST_METERED: u32 = 2;

/// Opaque engine session handle.
#[repr(C)]
pub struct NseSession {
    _private: [u8; 0],
}

/// Opaque torrent-info object owned by the caller.
#[repr(C)]
pub struct NseTorrentInfo {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseSessionConfig {
    pub download_dir: *const c_char,
    pub state_dir: *const c_char,
    pub user_agent: *const c_char,
    pub extra_trackers: *const *const c_char,
    pub extra_tracker_count: i32,
    pub listen_port_start: i32,
    pub listen_port_end: i32,
    pub enable_dht: i32,
    pub enable_lsd: i32,
    pub upload_rate_limit: i64,
    pub source_filter: i32,
    pub max_web_seed_connections: i32,
    pub web_seed_stall_timeout_seconds: i32,
    pub web_seed_stall_rate_bytes: i32,
    pub web_seed_dwell_seconds: i32,
    pub web_seed_stall_limit: i32,
    pub proxy_mode: i32,
    pub proxy_url: *const c_char,
    pub no_proxy: *const c_char,
    pub nat_traversal: i32,
    pub download_rate_limit: i64,
    pub enable_peers: i32,
    pub enable_web_seeds: i32,
    pub enable_trackers: i32,
    pub block_upload: i32,
    pub tls_ca_bundle: *const c_char,
}

impl Default for NseSessionConfig {
    fn default() -> Self {
        Self {
            download_dir: std::ptr::null(),
            state_dir: std::ptr::null(),
            user_agent: std::ptr::null(),
            extra_trackers: std::ptr::null(),
            extra_tracker_count: 0,
            listen_port_start: 0,
            listen_port_end: 0,
            enable_dht: 0,
            enable_lsd: 0,
            upload_rate_limit: 0,
            source_filter: 0,
            max_web_seed_connections: 0,
            web_seed_stall_timeout_seconds: 0,
            web_seed_stall_rate_bytes: 0,
            web_seed_dwell_seconds: 0,
            web_seed_stall_limit: 0,
            proxy_mode: 0,
            proxy_url: std::ptr::null(),
            no_proxy: std::ptr::null(),
            nat_traversal: 0,
            download_rate_limit: 0,
            enable_peers: 1,
            enable_web_seeds: 1,
            enable_trackers: 1,
            block_upload: 0,
            tls_ca_bundle: std::ptr::null(),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseFileRename {
    pub file_index: i32,
    pub target_path: *const c_char,
}

/// One mount entry of a prepared `web_seed_mirrors` host list.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseWebSeedMirrorMount {
    pub from: *const c_char,
    pub to: *const *const c_char,
    pub to_count: i32,
}

/// One host entry of the prepared `web_seed_mirrors` table.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseWebSeedMirrorHost {
    pub host: *const c_char,
    pub mounts: *const NseWebSeedMirrorMount,
    pub mount_count: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseAddTorrentParams {
    pub torrent_bytes: *const u8,
    pub torrent_bytes_len: i64,
    pub magnet_uri: *const c_char,
    pub save_path: *const c_char,
    pub flags: i32,
    pub selected_files: *const i32,
    pub selected_file_count: i32,
    pub renames: *const NseFileRename,
    pub rename_count: i32,
    pub resume_data: *const u8,
    pub resume_data_len: i64,
    pub initial_peers: *const *const c_char,
    pub initial_peer_count: i32,
    pub web_seed_mirror_hosts: *const NseWebSeedMirrorHost,
    pub web_seed_mirror_host_count: i32,
    pub max_connections: i32,
}

impl Default for NseAddTorrentParams {
    fn default() -> Self {
        Self {
            torrent_bytes: std::ptr::null(),
            torrent_bytes_len: 0,
            magnet_uri: std::ptr::null(),
            save_path: std::ptr::null(),
            flags: 0,
            selected_files: std::ptr::null(),
            selected_file_count: 0,
            renames: std::ptr::null(),
            rename_count: 0,
            resume_data: std::ptr::null(),
            resume_data_len: 0,
            initial_peers: std::ptr::null(),
            initial_peer_count: 0,
            web_seed_mirror_hosts: std::ptr::null(),
            web_seed_mirror_host_count: 0,
            max_connections: -1,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NseFileEntry {
    pub index: i32,
    pub pad_file: i32,
    pub offset: i64,
    pub size: i64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NseTorrentStatus {
    pub state: i32,
    pub has_metadata: i32,
    pub is_seeding: i32,
    pub is_finished: i32,
    pub is_paused: i32,
    pub errc: i32,
    pub progress: f32,
    pub num_peers: i32,
    pub num_seeds: i32,
    pub num_complete: i32,
    pub num_incomplete: i32,
    pub total: i64,
    pub total_done: i64,
    pub total_wanted: i64,
    pub total_wanted_done: i64,
    pub total_upload: i64,
    pub total_download: i64,
    pub upload_payload_rate: i64,
    pub download_payload_rate: i64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NseSessionTotals {
    pub torrent_count: i32,
    pub num_peers: i32,
    pub num_seeds: i32,
    pub total_upload: i64,
    pub total_download: i64,
    pub upload_rate: i64,
    pub download_rate: i64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseTorrentUpload {
    pub id: [c_char; NSE_MAX_ID_LEN],
    pub total_upload: i64,
}

impl Default for NseTorrentUpload {
    fn default() -> Self {
        Self {
            id: [0; NSE_MAX_ID_LEN],
            total_upload: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NseRuntimeSettings {
    pub user_agent: *const c_char,
    pub enable_dht: i32,
    pub enable_lsd: i32,
    pub source_filter: i32,
    pub max_web_seed_connections: i32,
    pub web_seed_stall_timeout_seconds: i32,
    pub web_seed_stall_rate_bytes: i32,
    pub web_seed_dwell_seconds: i32,
    pub web_seed_stall_limit: i32,
    pub connections_limit: i32,
    pub nat_traversal: i32,
    pub download_rate_limit: i64,
    pub enable_peers: i32,
    pub enable_web_seeds: i32,
    pub enable_trackers: i32,
    pub block_upload: i32,
}

impl Default for NseRuntimeSettings {
    fn default() -> Self {
        Self {
            user_agent: std::ptr::null(),
            enable_dht: 0,
            enable_lsd: 0,
            source_filter: 0,
            max_web_seed_connections: 0,
            web_seed_stall_timeout_seconds: 0,
            web_seed_stall_rate_bytes: 0,
            web_seed_dwell_seconds: 0,
            web_seed_stall_limit: 0,
            connections_limit: 0,
            nat_traversal: 0,
            download_rate_limit: 0,
            enable_peers: 1,
            enable_web_seeds: 1,
            enable_trackers: 1,
            block_upload: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NsePortMappingState {
    pub nat_traversal: i32,
    pub mapped: i32,
    pub transport: i32,
    pub external_port: i32,
    pub last_error: [c_char; NSE_MAX_PORT_MAPPING_ERROR_LEN],
    pub external_address: [c_char; NSE_MAX_EXTERNAL_ADDRESS_LEN],
}

impl Default for NsePortMappingState {
    fn default() -> Self {
        Self {
            nat_traversal: 0,
            mapped: 0,
            transport: 0,
            external_port: 0,
            last_error: [0; NSE_MAX_PORT_MAPPING_ERROR_LEN],
            external_address: [0; NSE_MAX_EXTERNAL_ADDRESS_LEN],
        }
    }
}

extern "C" {
    // Last error (thread-local).
    pub fn nse_last_error_code() -> u32;
    pub fn nse_last_error_message(buffer: *mut c_char, capacity: i32) -> i32;
    pub fn nse_last_error_clear();

    // Engine identity.
    pub fn nse_abi_version() -> u32;
    pub fn nse_libtorrent_version() -> *const c_char;
    pub fn nse_probe_network_cost(out_cost: *mut u32) -> i32;

    // Session.
    pub fn nse_session_create(
        config: *const NseSessionConfig,
        out_session: *mut *mut NseSession,
    ) -> i32;
    pub fn nse_session_shutdown(session: *mut NseSession) -> i32;
    pub fn nse_session_destroy(session: *mut NseSession);
    pub fn nse_session_listen_port(session: *mut NseSession) -> i32;
    pub fn nse_session_set_upload_rate_limit(
        session: *mut NseSession,
        bytes_per_second: i64,
    ) -> i32;
    pub fn nse_session_set_upload_state(
        session: *mut NseSession,
        bytes_per_second: i64,
        block_upload: i32,
    ) -> i32;
    pub fn nse_session_set_connections_limit(
        session: *mut NseSession,
        connections_limit: i32,
    ) -> i32;
    pub fn nse_session_port_mapping_state(
        session: *mut NseSession,
        out_state: *mut NsePortMappingState,
    ) -> i32;
    pub fn nse_session_apply_settings(
        session: *mut NseSession,
        settings: *const NseRuntimeSettings,
    ) -> i32;
    pub fn nse_session_set_proxy(
        session: *mut NseSession,
        proxy_mode: i32,
        proxy_url: *const c_char,
        no_proxy: *const c_char,
    ) -> i32;
    pub fn nse_session_totals(session: *mut NseSession, out_totals: *mut NseSessionTotals) -> i32;
    pub fn nse_session_diagnostics_json(
        session: *mut NseSession,
        buffer: *mut c_char,
        capacity: i64,
    ) -> i64;
    pub fn nse_session_set_diagnostics_enabled(session: *mut NseSession, enabled: i32) -> i32;
    pub fn nse_session_diagnostics_events_json(
        session: *mut NseSession,
        buffer: *mut c_char,
        capacity: i64,
    ) -> i64;
    pub fn nse_session_upload_snapshot(
        session: *mut NseSession,
        out_entries: *mut NseTorrentUpload,
        capacity: i32,
        out_count: *mut i32,
    ) -> i32;
    pub fn nse_session_add_torrent(
        session: *mut NseSession,
        params: *const NseAddTorrentParams,
        id_buffer: *mut c_char,
        id_capacity: i32,
    ) -> i32;
    pub fn nse_session_torrent_status(
        session: *mut NseSession,
        id: *const c_char,
        out_status: *mut NseTorrentStatus,
        error_buffer: *mut c_char,
        error_capacity: i32,
    ) -> i32;
    pub fn nse_session_torrent_info(
        session: *mut NseSession,
        id: *const c_char,
        out_info: *mut *mut NseTorrentInfo,
    ) -> i32;
    pub fn nse_session_torrent_export(
        session: *mut NseSession,
        id: *const c_char,
        buffer: *mut u8,
        capacity: i64,
    ) -> i64;
    pub fn nse_session_torrent_pause(session: *mut NseSession, id: *const c_char) -> i32;
    pub fn nse_session_torrent_resume(session: *mut NseSession, id: *const c_char) -> i32;
    pub fn nse_session_torrent_force_recheck(session: *mut NseSession, id: *const c_char) -> i32;
    pub fn nse_session_torrent_flush(
        session: *mut NseSession,
        id: *const c_char,
        timeout_ms: i32,
    ) -> i32;
    pub fn nse_session_torrent_force_reannounce(session: *mut NseSession, id: *const c_char)
        -> i32;
    pub fn nse_session_torrent_set_file_priorities(
        session: *mut NseSession,
        id: *const c_char,
        selected_files: *const i32,
        selected_count: i32,
    ) -> i32;
    pub fn nse_session_torrent_rename_file(
        session: *mut NseSession,
        id: *const c_char,
        file_index: i32,
        target_path: *const c_char,
    ) -> i32;
    pub fn nse_session_torrent_remove(
        session: *mut NseSession,
        id: *const c_char,
        delete_files: i32,
    ) -> i32;

    // Torrent info objects.
    pub fn nse_torrent_parse(
        bytes: *const u8,
        length: i64,
        out_info: *mut *mut NseTorrentInfo,
    ) -> i32;
    pub fn nse_torrent_info_free(info: *mut NseTorrentInfo);
    pub fn nse_torrent_info_name(info: *const NseTorrentInfo) -> *const c_char;
    pub fn nse_torrent_info_hash_v1(info: *const NseTorrentInfo) -> *const c_char;
    pub fn nse_torrent_info_hash_v2(info: *const NseTorrentInfo) -> *const c_char;
    pub fn nse_torrent_info_total_size(info: *const NseTorrentInfo) -> i64;
    pub fn nse_torrent_info_piece_length(info: *const NseTorrentInfo) -> i32;
    pub fn nse_torrent_info_num_files(info: *const NseTorrentInfo) -> i32;
    pub fn nse_torrent_info_file(
        info: *const NseTorrentInfo,
        file_index: i32,
        out_entry: *mut NseFileEntry,
    ) -> i32;
    pub fn nse_torrent_info_file_path(
        info: *const NseTorrentInfo,
        file_index: i32,
        buffer: *mut c_char,
        capacity: i32,
    ) -> i32;
}
