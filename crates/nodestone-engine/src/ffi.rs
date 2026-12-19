//! Raw declarations for the private `ns5e` C ABI.
//!
//! Keep this file in lockstep with `native/engine/ns5e.h`. Both sides are
//! compiled from this repository at the same time; `Session::new` refuses to
//! run against a shim whose `NS5E_ABI_VERSION` differs from the constant here.

#![allow(dead_code)]

use std::os::raw::c_char;

/// Must match `NS5E_ABI_VERSION` in `ns5e.h`.
pub const NS5E_ABI_VERSION: u32 = 3;

/// Bytes needed for any torrent id (64 hex chars + NUL).
pub const NS5E_MAX_ID_LEN: usize = 65;

// Error codes (all failures are negative; 0 is success).
pub const NS5E_OK: i32 = 0;
pub const NS5E_ERR_INVALID_ARGUMENT: i32 = -1;
pub const NS5E_ERR_NOT_FOUND: i32 = -2;
pub const NS5E_ERR_DUPLICATE: i32 = -3;
pub const NS5E_ERR_INVALID_TORRENT: i32 = -4;
pub const NS5E_ERR_LIBTORRENT: i32 = -5;
pub const NS5E_ERR_NOT_RUNNING: i32 = -6;
pub const NS5E_ERR_NO_METADATA: i32 = -7;
pub const NS5E_ERR_OUT_OF_RANGE: i32 = -8;
pub const NS5E_ERR_UNSUPPORTED: i32 = -9;
pub const NS5E_ERR_INTERNAL: i32 = -10;
pub const NS5E_ERR_RESUME_INVALID: i32 = -11;
pub const NS5E_ERR_IO: i32 = -12;
pub const NS5E_ERR_BUFFER_TOO_SMALL: i32 = -13;

// Bit flags for `Ns5eAddTorrentParams::flags`.
pub const NS5E_ADD_PAUSED: i32 = 1 << 0;
pub const NS5E_ADD_SEED_MODE: i32 = 1 << 1;
pub const NS5E_ADD_FORCE_RECHECK: i32 = 1 << 2;

// `Ns5eTorrentStatus::state` values.
pub const NS5E_TORRENT_STATE_CHECKING_FILES: i32 = 0;
pub const NS5E_TORRENT_STATE_CHECKING_RESUME_DATA: i32 = 1;
pub const NS5E_TORRENT_STATE_DOWNLOADING_METADATA: i32 = 2;
pub const NS5E_TORRENT_STATE_DOWNLOADING: i32 = 3;
pub const NS5E_TORRENT_STATE_FINISHED: i32 = 4;
pub const NS5E_TORRENT_STATE_SEEDING: i32 = 5;
pub const NS5E_TORRENT_STATE_UNKNOWN: i32 = 6;

// `Ns5eSessionConfig::proxy_mode` values.
pub const NS5E_PROXY_AUTO: i32 = 0;
pub const NS5E_PROXY_DISABLED: i32 = 1;
pub const NS5E_PROXY_EXPLICIT: i32 = 2;

// `ns5e_probe_network_cost` results.
pub const NS5E_NETWORK_COST_UNKNOWN: u32 = 0;
pub const NS5E_NETWORK_COST_UNMETERED: u32 = 1;
pub const NS5E_NETWORK_COST_METERED: u32 = 2;

/// Opaque engine session handle.
#[repr(C)]
pub struct Ns5eSession {
    _private: [u8; 0],
}

/// Opaque torrent-info object owned by the caller.
#[repr(C)]
pub struct Ns5eTorrentInfo {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Ns5eSessionConfig {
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
}

impl Default for Ns5eSessionConfig {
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
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Ns5eFileRename {
    pub file_index: i32,
    pub target_path: *const c_char,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Ns5eAddTorrentParams {
    pub torrent_bytes: *const u8,
    pub torrent_bytes_len: i64,
    pub magnet_uri: *const c_char,
    pub save_path: *const c_char,
    pub flags: i32,
    pub selected_files: *const i32,
    pub selected_file_count: i32,
    pub renames: *const Ns5eFileRename,
    pub rename_count: i32,
    pub resume_data: *const u8,
    pub resume_data_len: i64,
    pub initial_peers: *const *const c_char,
    pub initial_peer_count: i32,
}

impl Default for Ns5eAddTorrentParams {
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
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Ns5eFileEntry {
    pub index: i32,
    pub pad_file: i32,
    pub offset: i64,
    pub size: i64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Ns5eTorrentStatus {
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
pub struct Ns5eSessionTotals {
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
pub struct Ns5eTorrentUpload {
    pub id: [c_char; NS5E_MAX_ID_LEN],
    pub total_upload: i64,
}

impl Default for Ns5eTorrentUpload {
    fn default() -> Self {
        Self {
            id: [0; NS5E_MAX_ID_LEN],
            total_upload: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Ns5eRuntimeSettings {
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
}

impl Default for Ns5eRuntimeSettings {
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
        }
    }
}

extern "C" {
    // Last error (thread-local).
    pub fn ns5e_last_error_code() -> u32;
    pub fn ns5e_last_error_message(buffer: *mut c_char, capacity: i32) -> i32;
    pub fn ns5e_last_error_clear();

    // Engine identity.
    pub fn ns5e_abi_version() -> u32;
    pub fn ns5e_libtorrent_version() -> *const c_char;
    pub fn ns5e_probe_network_cost(out_cost: *mut u32) -> i32;

    // Session.
    pub fn ns5e_session_create(
        config: *const Ns5eSessionConfig,
        out_session: *mut *mut Ns5eSession,
    ) -> i32;
    pub fn ns5e_session_shutdown(session: *mut Ns5eSession) -> i32;
    pub fn ns5e_session_destroy(session: *mut Ns5eSession);
    pub fn ns5e_session_listen_port(session: *mut Ns5eSession) -> i32;
    pub fn ns5e_session_set_upload_rate_limit(
        session: *mut Ns5eSession,
        bytes_per_second: i64,
    ) -> i32;
    pub fn ns5e_session_set_connections_limit(
        session: *mut Ns5eSession,
        connections_limit: i32,
    ) -> i32;
    pub fn ns5e_session_apply_settings(
        session: *mut Ns5eSession,
        settings: *const Ns5eRuntimeSettings,
    ) -> i32;
    pub fn ns5e_session_set_proxy(
        session: *mut Ns5eSession,
        proxy_mode: i32,
        proxy_url: *const c_char,
        no_proxy: *const c_char,
    ) -> i32;
    pub fn ns5e_session_totals(
        session: *mut Ns5eSession,
        out_totals: *mut Ns5eSessionTotals,
    ) -> i32;
    pub fn ns5e_session_upload_snapshot(
        session: *mut Ns5eSession,
        out_entries: *mut Ns5eTorrentUpload,
        capacity: i32,
        out_count: *mut i32,
    ) -> i32;
    pub fn ns5e_session_add_torrent(
        session: *mut Ns5eSession,
        params: *const Ns5eAddTorrentParams,
        id_buffer: *mut c_char,
        id_capacity: i32,
    ) -> i32;
    pub fn ns5e_session_torrent_status(
        session: *mut Ns5eSession,
        id: *const c_char,
        out_status: *mut Ns5eTorrentStatus,
        error_buffer: *mut c_char,
        error_capacity: i32,
    ) -> i32;
    pub fn ns5e_session_torrent_info(
        session: *mut Ns5eSession,
        id: *const c_char,
        out_info: *mut *mut Ns5eTorrentInfo,
    ) -> i32;
    pub fn ns5e_session_torrent_export(
        session: *mut Ns5eSession,
        id: *const c_char,
        buffer: *mut u8,
        capacity: i64,
    ) -> i64;
    pub fn ns5e_session_torrent_pause(session: *mut Ns5eSession, id: *const c_char) -> i32;
    pub fn ns5e_session_torrent_resume(session: *mut Ns5eSession, id: *const c_char) -> i32;
    pub fn ns5e_session_torrent_force_recheck(session: *mut Ns5eSession, id: *const c_char) -> i32;
    pub fn ns5e_session_torrent_force_reannounce(
        session: *mut Ns5eSession,
        id: *const c_char,
    ) -> i32;
    pub fn ns5e_session_torrent_set_file_priorities(
        session: *mut Ns5eSession,
        id: *const c_char,
        selected_files: *const i32,
        selected_count: i32,
    ) -> i32;
    pub fn ns5e_session_torrent_rename_file(
        session: *mut Ns5eSession,
        id: *const c_char,
        file_index: i32,
        target_path: *const c_char,
    ) -> i32;
    pub fn ns5e_session_torrent_remove(
        session: *mut Ns5eSession,
        id: *const c_char,
        delete_files: i32,
    ) -> i32;

    // Torrent info objects.
    pub fn ns5e_torrent_parse(
        bytes: *const u8,
        length: i64,
        out_info: *mut *mut Ns5eTorrentInfo,
    ) -> i32;
    pub fn ns5e_torrent_info_free(info: *mut Ns5eTorrentInfo);
    pub fn ns5e_torrent_info_name(info: *const Ns5eTorrentInfo) -> *const c_char;
    pub fn ns5e_torrent_info_hash_v1(info: *const Ns5eTorrentInfo) -> *const c_char;
    pub fn ns5e_torrent_info_hash_v2(info: *const Ns5eTorrentInfo) -> *const c_char;
    pub fn ns5e_torrent_info_total_size(info: *const Ns5eTorrentInfo) -> i64;
    pub fn ns5e_torrent_info_piece_length(info: *const Ns5eTorrentInfo) -> i32;
    pub fn ns5e_torrent_info_num_files(info: *const Ns5eTorrentInfo) -> i32;
    pub fn ns5e_torrent_info_file(
        info: *const Ns5eTorrentInfo,
        file_index: i32,
        out_entry: *mut Ns5eFileEntry,
    ) -> i32;
    pub fn ns5e_torrent_info_file_path(
        info: *const Ns5eTorrentInfo,
        file_index: i32,
        buffer: *mut c_char,
        capacity: i32,
    ) -> i32;
}
