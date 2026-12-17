//! Raw FFI bindings to the Nodestone Client SDK C ABI.
//!
//! These declarations mirror `include/nodestone/c_api.h` one-to-one: same struct
//! layout, same field order, same integer widths. They are hand-written (no
//! bindgen) so the crate builds without libclang, and are wrapped by the safe
//! API in `nodestone-core`. Nothing here is memory-safe on its own — copy strings
//! out before the owning result is freed.
//!
//! The mirror must be **exactly** the layout `.github/native-tag` ships. The SDK
//! appends knobs to the tail of these structs, and `nodestone_options_init()`
//! memsets `sizeof(*options)` bytes, so a field missing on this side is not a
//! type error -- it is a write past the end of the Rust allocation. 0.4.0 adds
//! size-safe entry points (`nodestone_options_init_ex` and the `*_ex` client
//! constructors) taking the caller's `struct_size`; callers that pass it are
//! protected against a layout mismatch in either direction. The `Layout guards`
//! block below pins the measured sizes at native-v0.4.0, and `tests/layout.rs`
//! pins field offsets against the numbers documented in `docs/c-api.md`; when
//! the pin moves, both fail until the structs are updated.
//!
//! The SDK is a C++ library with a C ABI, linked as `nodestone.dll` on Windows
//! (and `libnodestone.so`/`.dylib` elsewhere). `build.rs` locates it; see the
//! crate README for `NODESTONE_SDK_DIR`.

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_double, c_float, c_int, c_longlong, c_void};

// ---------------------------------------------------------------------------
// Error codes (mirror enum NodestoneErrorCode)
// ---------------------------------------------------------------------------

pub const NS_OK: c_int = 0;
pub const NS_ERROR_INVALID_ARGUMENT: c_int = 1;
pub const NS_ERROR_NOT_INITIALISED: c_int = 2;
pub const NS_ERROR_SOURCE_UNREACHABLE: c_int = 10;
pub const NS_ERROR_MANIFEST_REJECTED: c_int = 11;
pub const NS_ERROR_NO_USABLE_SOURCE: c_int = 12;
pub const NS_ERROR_REVISION_ROLLBACK: c_int = 13;
pub const NS_ERROR_INTEGRITY_FAILURE: c_int = 14;
pub const NS_ERROR_NOT_FOUND: c_int = 20;
pub const NS_ERROR_TORRENT_UNAVAILABLE: c_int = 30;
pub const NS_ERROR_TORRENT_INVALID: c_int = 31;
pub const NS_ERROR_DOWNLOAD_FAILED: c_int = 32;
pub const NS_ERROR_CANCELLED: c_int = 33;
pub const NS_ERROR_STORAGE_FAILURE: c_int = 40;
pub const NS_ERROR_SIGNATURE_FAILURE: c_int = 41;
pub const NS_ERROR_CA_BUNDLE_MISSING: c_int = 42;
pub const NS_ERROR_UPLOAD_DISABLED: c_int = 43;
pub const NS_ERROR_METADATA_UNAVAILABLE: c_int = 44;
pub const NS_ERROR_DISK_FULL: c_int = 45;
pub const NS_ERROR_INTERNAL: c_int = 99;

pub const NS_ERROR_MESSAGE_CAPACITY: usize = 1024;
pub const NS_ERROR_URL_CAPACITY: usize = 1024;
pub const NS_ERROR_NSFID_CAPACITY: usize = 2048;

// ---------------------------------------------------------------------------
// Named option values (mirror the #defines in c_api.h)
// ---------------------------------------------------------------------------

// 0 is "not set": on create it takes the default, on set_options it leaves the
// running value alone. The knobs whose natural "off" would be 0 therefore use
// named values instead of 0/1.

/// `enable_dht`, `enable_lsd`, `fail_fast`: explicitly enabled.
pub const NODESTONE_ON: c_int = 1;
/// `enable_dht`, `enable_lsd`, `fail_fast`: explicitly disabled.
pub const NODESTONE_OFF: c_int = 2;

/// `source_filter`: use the origin and its mirrors (the SDK default).
pub const NODESTONE_SOURCE_ORIGIN_AND_MIRRORS: c_int = 1;
/// `source_filter`: use mirrors only.
pub const NODESTONE_SOURCE_MIRRORS_ONLY: c_int = 2;
/// `source_filter`: use the origin only.
pub const NODESTONE_SOURCE_ORIGIN_ONLY: c_int = 3;

/// `metadata_verification`: off.
pub const NODESTONE_VERIFY_DISABLED: c_int = 1;
/// `metadata_verification`: check against Mojang's metadata.
pub const NODESTONE_VERIFY_MOJANG: c_int = 2;
/// `metadata_verification`: check against BMCLAPI's metadata.
pub const NODESTONE_VERIFY_BMCLAPI: c_int = 3;
/// `metadata_verification`: Mojang first, BMCLAPI when Mojang has no document.
pub const NODESTONE_VERIFY_AUTO: c_int = 4;

// ---------------------------------------------------------------------------
// Error struct
// ---------------------------------------------------------------------------

/// Detail of a failed call. Only meaningful after a non-`NS_OK` return.
#[repr(C)]
pub struct NodestoneError {
    pub code: c_int,
    pub message: [c_char; NS_ERROR_MESSAGE_CAPACITY],
    pub orig_url: [c_char; NS_ERROR_URL_CAPACITY],
    pub nsfid: [c_char; NS_ERROR_NSFID_CAPACITY],
    pub local_revision: c_longlong,
}

impl NodestoneError {
    pub fn code_name(&self) -> &'static str {
        // SAFETY: nodestone_error_code_name takes an int and returns a static C string.
        unsafe { cstr_to_str(nodestone_error_code_name(self.code)).unwrap_or("Unknown") }
    }

    /// The NUL-terminated message as a Rust string (lossy).
    pub fn message_str(&self) -> String {
        unsafe { cstr_to_string(self.message.as_ptr()) }
    }

    pub fn orig_url_str(&self) -> String {
        unsafe { cstr_to_string(self.orig_url.as_ptr()) }
    }

    pub fn nsfid_str(&self) -> String {
        unsafe { cstr_to_string(self.nsfid.as_ptr()) }
    }
}

// ---------------------------------------------------------------------------
// Provider and options
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct NodestoneProvider {
    pub namespace_id: *const c_char,
    pub urls: *const *const c_char,
    pub url_count: usize,
    pub minisign_keys: *const *const c_char,
    pub key_count: usize,
    /// 1 = also accept legacy `Ed` minisign signatures over the raw manifest
    /// bytes; 0 = NCP v0.11 only (prehashed `ED`). 0 is the SDK default.
    pub allow_legacy_signatures: c_int,
}

// ---------------------------------------------------------------------------
// Upload budget
// ---------------------------------------------------------------------------

/// Aggregate upload caps. Both fields are "0 = unlimited"; negatives are
/// rejected by the SDK with `NS_ERROR_INVALID_ARGUMENT`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodestoneUploadLimits {
    /// Payload bytes per second, across every torrent in the session.
    pub rate_limit: c_longlong,
    /// Payload bytes per UTC day, across every torrent in the session.
    pub daily_limit: c_longlong,
}

// ---------------------------------------------------------------------------
// Upload policy and network cost (0.4.0)
// ---------------------------------------------------------------------------

/// Network-cost classification (mirror `enum NodestoneNetworkCost`).
pub type NodestoneNetworkCost = c_int;
pub const NS_NETWORK_COST_UNKNOWN: NodestoneNetworkCost = 0;
pub const NS_NETWORK_COST_UNMETERED: NodestoneNetworkCost = 1;
pub const NS_NETWORK_COST_METERED: NodestoneNetworkCost = 2;

/// Seeding policy and automatic network-cost detection.
///
/// `struct_size` must be `size_of::<NodestoneUploadPolicy>()`; a newer SDK can
/// append fields without breaking older callers, and a smaller value is
/// rejected with `NS_ERROR_INVALID_ARGUMENT`.
#[repr(C)]
pub struct NodestoneUploadPolicy {
    /// `sizeof(NodestoneUploadPolicy)`. Required.
    pub struct_size: usize,
    /// Non-zero allows seeding on a metered link. Default 0.
    pub seed_on_metered: c_int,
    /// Zero clamps the whole session to 1 B/s on a metered link. Default 1.
    pub upload_while_downloading: c_int,
    /// Non-zero lets the platform report the cost (Windows NLM). Default 1.
    pub detect_network_cost: c_int,
}

#[repr(C)]
pub struct NodestoneOptions {
    pub manifest_ttl_seconds: c_int,
    pub connect_timeout_seconds: c_int,
    pub request_timeout_seconds: c_int,
    pub max_manifest_bytes: c_longlong,
    pub max_torrent_bytes: c_longlong,
    pub max_sources_to_try: c_int,
    pub session_state_path: *const c_char,
    pub listen_port_start: c_int,
    pub listen_port_end: c_int,
    pub extra_trackers: *const *const c_char,
    pub extra_tracker_count: usize,
    pub enable_dht: c_int,
    pub enable_lsd: c_int,
    /// Max concurrent HTTP web-seed connections per torrent (0 = SDK default).
    pub max_web_seed_connections: c_int,
    /// `NODESTONE_SOURCE_*`, or 0 to keep the default (origin and mirrors).
    pub source_filter: c_int,
    pub fail_fast: c_int,
    pub user_agent: *const c_char,
    pub client_id: *const c_char,
    // Trailing fields appended by the SDK after the native-v0.2.2 tag. They are
    // kept here so that moving the pin does not overflow: nodestone_options_init
    // memsets the whole C struct, so a field missing on this side is a write
    // past the end of the Rust allocation.
    /// Payload-byte-progress window in seconds. 0 = SDK default (30); a
    /// negative value disables the check.
    pub stall_timeout_seconds: c_int,
    /// Max torrents downloaded at once within one batch. 0 = SDK default (8);
    /// a negative value means no limit.
    pub max_parallel_torrents: c_int,
    /// Deprecated alias for `upload_limits.rate_limit`, kept because the SDK
    /// keeps it: `upload_limits` wins when both are set. Bytes/s, 0 = unlimited.
    pub upload_rate_limit: c_int,
    /// Upload budget applied at construction time. Leave at zero and call
    /// `nodestone_client_set_upload_limits()` once the user's settings are known.
    pub upload_limits: NodestoneUploadLimits,

    // 0.4.0 additions, appended after `upload_limits` in exact C order. The
    // whole struct is 200 bytes on 64-bit targets.
    /// Extra verification against a Minecraft version metadata document:
    /// `NODESTONE_VERIFY_*`, or 0 to keep the default (Auto). The torrent's own
    /// verification always runs.
    pub metadata_verification: c_int,
    /// NULL = default per backend (`metadata_base_url` on the C++ side).
    pub metadata_base_url: *const c_char,
    /// Timeout in seconds for metadata requests. 0 = default (15).
    pub metadata_timeout_seconds: c_int,
    /// Version ids whose metadata documents describe the files being fetched.
    pub version_metadata_ids: *const *const c_char,
    pub version_metadata_id_count: usize,
    /// Web-seed switch cost. A seed that delivers no payload bytes for
    /// `web_seed_stall_timeout_seconds` is dropped and its file is handed to
    /// the next source. 0 = default (15 / 1 / 8 / 24); a negative timeout
    /// disables the switch.
    pub web_seed_stall_timeout_seconds: c_int,
    pub web_seed_stall_rate_bytes: c_int,
    pub web_seed_dwell_seconds: c_int,
    pub web_seed_stall_limit: c_int,
}

// ---------------------------------------------------------------------------
// Result types
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct NodestoneTorrentFile {
    pub file_index: c_int,
    pub size: c_longlong,
    pub pad_file: c_int,
    pub rel_path: *const c_char,
    pub orig_url: *const c_char,
    pub nsfid: *const c_char,
}

#[repr(C)]
pub struct NodestoneTorrentMeta {
    pub torrenthash: *const c_char,
    pub name: *const c_char,
    pub torrent_file: *const c_char,
    pub delivery_kind: *const c_char,
    pub file_count: c_int,
    pub real_file_count: c_int,
    pub total_size: c_longlong,
    pub from_cache: c_int,
    pub files: *mut NodestoneTorrentFile,
    pub file_array_size: usize,
}

#[repr(C)]
pub struct NodestoneDeliveryResult {
    pub kind: c_int,
    pub torrent: NodestoneTorrentMeta,
    pub local_path: *mut c_char,
}

#[repr(C)]
pub struct NodestoneFileRequest {
    pub nsfid_or_url: *const c_char,
    pub target_path: *const c_char,
}

#[repr(C)]
pub struct NodestoneFileResult {
    pub nsfid: *const c_char,
    pub local_path: *const c_char,
    pub orig_url: *const c_char,
    pub torrenthash: *const c_char,
}

#[repr(C)]
pub struct NodestoneBatchResult {
    pub files: *mut NodestoneFileResult,
    pub file_count: usize,
    pub failed_nsfids: *mut *const c_char,
    pub failed_codes: *mut c_int,
    pub failure_count: usize,
    /// Files whose bytes were checked against a version metadata document.
    pub files_verified: c_int,
    /// Files that could not be verified (no metadata for their version).
    pub files_unverifiable: c_int,
}

#[repr(C)]
pub struct NodestoneProgress {
    pub files_done: c_int,
    pub files_total: c_int,
    pub bytes_done: c_longlong,
    pub bytes_total: c_longlong,
    pub current_nsfid: *const c_char,
    pub rate: c_double,
    /// Aggregate swarm state across every torrent in the session.
    pub upload_rate: c_double,
    pub download_rate: c_double,
    pub num_peers: c_int,
    pub num_seeds: c_int,
    pub torrent_count: c_int,
    pub total_upload: c_longlong,
    pub total_download: c_longlong,
}

#[repr(C)]
pub struct NodestoneSeedStatus {
    pub torrenthash: *const c_char,
    pub name: *const c_char,
    pub state: *const c_char,
    pub progress: c_float,
    pub total_size: c_longlong,
    pub total_done: c_longlong,
    pub total_upload: c_longlong,
    pub total_download: c_longlong,
    pub upload_rate: c_double,
    pub download_rate: c_double,
    pub num_peers: c_int,
    pub num_seeds: c_int,
    pub num_complete: c_int,
}

#[repr(C)]
pub struct NodestoneTorrentListing {
    pub torrenthash: *const c_char,
    pub name: *const c_char,
    pub delivery_kind: *const c_char,
    pub torrent_url: *const c_char,
    pub magnet: *const c_char,
    pub total_size: c_longlong,
}

#[repr(C)]
pub struct NodestoneTorrentListingResult {
    pub torrents: *mut NodestoneTorrentListing,
    pub count: usize,
}

// ---------------------------------------------------------------------------
// Seeding helpers (0.4.0)
// ---------------------------------------------------------------------------

/// Result of `nodestone_client_seed_version`. Release with
/// `nodestone_seed_version_result_free()`.
#[repr(C)]
pub struct NodestoneSeedVersionResult {
    pub version_id: *mut c_char,
    pub torrents_added: usize,
    pub files_seeded: usize,
    pub files_missing: usize,
    pub files_unknown: usize,
    pub torrent_hashes: *mut *mut c_char,
    pub torrent_hash_count: usize,
    pub missing: *mut *mut c_char,
    pub missing_count: usize,
    pub unknown: *mut *mut c_char,
    pub unknown_count: usize,
}

/// One file of a `nodestone_client_plan_seed()` plan. The strings are borrowed
/// from the owning [`NodestoneSeedPlan`].
#[repr(C)]
pub struct NodestoneSeedFilePlan {
    pub file_index: c_int,
    pub rel_path: *const c_char,
    pub expected_path: *const c_char,
    pub size: c_longlong,
    pub actual_size: c_longlong,
    pub present: c_int,
}

/// What `nodestone_client_seed_downloaded()` would seed for a torrent. Release
/// with `nodestone_seed_plan_free()`.
#[repr(C)]
pub struct NodestoneSeedPlan {
    pub torrenthash: *const c_char,
    pub name: *const c_char,
    pub content_path: *const c_char,
    pub files: *const NodestoneSeedFilePlan,
    pub file_count: usize,
    pub missing: *const c_int,
    pub missing_count: usize,
    pub size_mismatch: *const c_int,
    pub size_mismatch_count: usize,
}

/// Opaque client handle.
#[repr(C)]
pub struct NodestoneClient {
    _private: [u8; 0],
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

pub type NodestoneProgressCallback =
    extern "C" fn(progress: *const NodestoneProgress, user: *mut c_void) -> c_int;
pub type NodestoneLogCallback =
    extern "C" fn(level: c_int, message: *const c_char, user: *mut c_void);

/// One provider a client serves, as copied out by `nodestone_client_provider_at`.
///
/// Every string and both arrays are owned by the result; release them with
/// `nodestone_provider_info_free()`.
#[repr(C)]
pub struct NodestoneProviderInfo {
    pub namespace_id: *const c_char,
    pub urls: *const *const c_char,
    pub url_count: usize,
    pub minisign_keys: *const *const c_char,
    pub key_count: usize,
    pub allow_legacy_signatures: c_int,
}

// ---------------------------------------------------------------------------
// Layout guards
// ---------------------------------------------------------------------------

// The SDK reads and writes these structs by their C++ definitions, so a field
// this side is missing is not a type error -- it is a read or write past the end
// of the Rust allocation (`nodestone_options_init()` memsets `sizeof(*options)`).
// Comparing against the sizes measured from `include/nodestone/c_api.h` at
// native-v0.4.0 turns that class of drift into a compile error.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::size_of;
    assert!(size_of::<NodestoneUploadLimits>() == 16);
    assert!(size_of::<NodestoneUploadPolicy>() == 24);
    assert!(size_of::<NodestoneProvider>() == 48);
    assert!(size_of::<NodestoneOptions>() == 200);
    assert!(size_of::<NodestoneBatchResult>() == 48);
    assert!(size_of::<NodestoneProgress>() == 88);
    assert!(size_of::<NodestoneProviderInfo>() == 48);
    assert!(size_of::<NodestoneSeedVersionResult>() == 88);
    assert!(size_of::<NodestoneSeedFilePlan>() == 48);
    assert!(size_of::<NodestoneSeedPlan>() == 72);
};

// ---------------------------------------------------------------------------
// Extern functions
// ---------------------------------------------------------------------------

#[link(name = "nodestone")]
extern "C" {
    // diagnostics / version
    pub fn nodestone_error_code_name(code: c_int) -> *const c_char;

    // options
    pub fn nodestone_options_init(options: *mut NodestoneOptions);
    /// `sizeof(NodestoneOptions)` as the SDK was compiled. Use it as the
    /// `struct_size` argument to the `*_ex` entry points instead of hard-coding
    /// a number.
    pub fn nodestone_options_size() -> usize;
    /// Fills the first `struct_size` bytes of `options` with the documented
    /// defaults. Unlike `nodestone_options_init`, this never writes past
    /// `struct_size`, so it is safe when caller and SDK layouts disagree.
    pub fn nodestone_options_init_ex(options: *mut NodestoneOptions, struct_size: usize);

    // lifecycle
    pub fn nodestone_client_create(
        provider: *const NodestoneProvider,
        cache_dir: *const c_char,
        download_dir: *const c_char,
        options: *const NodestoneOptions,
        out_error: *mut NodestoneError,
    ) -> *mut NodestoneClient;
    /// Like `nodestone_client_create`, but takes the size of the caller's
    /// `options` struct so a layout mismatch cannot read or write out of bounds.
    pub fn nodestone_client_create_ex(
        provider: *const NodestoneProvider,
        cache_dir: *const c_char,
        download_dir: *const c_char,
        options: *const NodestoneOptions,
        options_size: usize,
        out_error: *mut NodestoneError,
    ) -> *mut NodestoneClient;
    /// Creates a client serving several providers at once. Providers are
    /// consulted in the order given, and each keeps its own namespace and trust
    /// root, so neither can impersonate the other.
    pub fn nodestone_client_create_multi(
        providers: *const NodestoneProvider,
        provider_count: usize,
        cache_dir: *const c_char,
        download_dir: *const c_char,
        options: *const NodestoneOptions,
        out_error: *mut NodestoneError,
    ) -> *mut NodestoneClient;
    /// Size-safe variant of `nodestone_client_create_multi`.
    pub fn nodestone_client_create_multi_ex(
        providers: *const NodestoneProvider,
        provider_count: usize,
        cache_dir: *const c_char,
        download_dir: *const c_char,
        options: *const NodestoneOptions,
        options_size: usize,
        out_error: *mut NodestoneError,
    ) -> *mut NodestoneClient;
    pub fn nodestone_client_destroy(client: *mut NodestoneClient);

    // runtime options (0.4.0)
    /// Applies `options` to a live client. Unset fields (0 / NULL) leave the
    /// running value alone.
    pub fn nodestone_client_set_options(
        client: *mut NodestoneClient,
        options: *const NodestoneOptions,
        out_error: *mut NodestoneError,
    ) -> c_int;
    /// Size-safe variant of `nodestone_client_set_options`.
    pub fn nodestone_client_set_options_ex(
        client: *mut NodestoneClient,
        options: *const NodestoneOptions,
        options_size: usize,
        out_error: *mut NodestoneError,
    ) -> c_int;
    /// Current effective options as a JSON document. Release the string with
    /// `nodestone_string_free()`.
    pub fn nodestone_client_options_json(
        client: *mut NodestoneClient,
        out_json: *mut *mut c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;

    // providers
    /// Registers one more provider on a live client. Its manifest is not fetched
    /// until the next refresh. Fails when the namespace is already registered.
    pub fn nodestone_client_add_provider(
        client: *mut NodestoneClient,
        provider: *const NodestoneProvider,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_provider_count(client: *mut NodestoneClient) -> usize;
    /// Copies one provider out, in resolution order. Out-of-range index zeroes
    /// `out_info` and fails with `NS_ERROR_INVALID_ARGUMENT`.
    pub fn nodestone_client_provider_at(
        client: *mut NodestoneClient,
        index: usize,
        out_info: *mut NodestoneProviderInfo,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_provider_info_free(info: *mut NodestoneProviderInfo);
    /// The revision cached for one namespace, or -1 when nothing is cached.
    pub fn nodestone_client_provider_revision(
        client: *mut NodestoneClient,
        namespace_id: *const c_char,
    ) -> c_longlong;

    // upload budget
    pub fn nodestone_client_set_upload_limits(
        client: *mut NodestoneClient,
        limits: *const NodestoneUploadLimits,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_upload_limits(
        client: *mut NodestoneClient,
        out_limits: *mut NodestoneUploadLimits,
        out_error: *mut NodestoneError,
    ) -> c_int;
    /// Payload bytes uploaded during the current UTC day, across all torrents.
    pub fn nodestone_client_uploaded_today(client: *mut NodestoneClient) -> c_longlong;
    /// Payload bytes still allowed today, or -1 when no daily limit is set.
    /// Returns 0 once the budget is spent.
    pub fn nodestone_client_remaining_daily_upload(client: *mut NodestoneClient) -> c_longlong;

    // manifest
    pub fn nodestone_client_refresh_manifest(
        client: *mut NodestoneClient,
        out_revision: *mut c_longlong,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_local_revision(client: *mut NodestoneClient) -> c_longlong;

    // resolution
    pub fn nodestone_client_get_torrent_for_url(
        client: *mut NodestoneClient,
        orig_url: *const c_char,
        out_result: *mut NodestoneDeliveryResult,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_get_torrent(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        target_path: *const c_char,
        out_result: *mut NodestoneDeliveryResult,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_get_file(
        client: *mut NodestoneClient,
        orig_url: *const c_char,
        target_path: *const c_char,
        out_local_path: *mut *mut c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_get_files(
        client: *mut NodestoneClient,
        orig_urls: *const *const c_char,
        url_count: usize,
        out_result: *mut NodestoneBatchResult,
        out_error: *mut NodestoneError,
    ) -> c_int;

    // download
    pub fn nodestone_client_download_files(
        client: *mut NodestoneClient,
        requests: *const NodestoneFileRequest,
        request_count: usize,
        on_progress: Option<NodestoneProgressCallback>,
        progress_user: *mut c_void,
        cancel_flag: *const c_int,
        out_result: *mut NodestoneBatchResult,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_fetch_files(
        client: *mut NodestoneClient,
        orig_urls: *const *const c_char,
        url_count: usize,
        on_progress: Option<NodestoneProgressCallback>,
        progress_user: *mut c_void,
        cancel_flag: *const c_int,
        out_result: *mut NodestoneBatchResult,
        out_error: *mut NodestoneError,
    ) -> c_int;

    // seeding
    pub fn nodestone_client_seed_torrent(
        client: *mut NodestoneClient,
        torrent_file: *const c_char,
        save_path: *const c_char,
        content_path: *const c_char,
        out_torrenthash: *mut *mut c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_seed_status(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        out_status: *mut NodestoneSeedStatus,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_pause_seed(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_resume_seed(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_service_seed(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        run_for_ms: c_int,
        out_status: *mut NodestoneSeedStatus,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_stop_seed(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;
    /// Resolves a version metadata document and seeds every file it describes
    /// under `seed_dir`. Release `out_result` with
    /// `nodestone_seed_version_result_free()`.
    pub fn nodestone_client_seed_version(
        client: *mut NodestoneClient,
        version_json: *const c_char,
        seed_dir: *const c_char,
        fetch_missing_metadata: c_int,
        out_result: *mut NodestoneSeedVersionResult,
        out_error: *mut NodestoneError,
    ) -> c_int;
    /// Releases the arrays and strings owned by a `NodestoneSeedVersionResult`.
    pub fn nodestone_seed_version_result_free(result: *mut NodestoneSeedVersionResult);
    /// Plans which files of a downloaded torrent are present and seedable.
    /// Release `out_plan` with `nodestone_seed_plan_free()`.
    pub fn nodestone_client_plan_seed(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        out_plan: *mut NodestoneSeedPlan,
        out_error: *mut NodestoneError,
    ) -> c_int;
    /// Releases the arrays and strings owned by a `NodestoneSeedPlan`.
    pub fn nodestone_seed_plan_free(plan: *mut NodestoneSeedPlan);
    /// Starts seeding the files of an already-downloaded torrent and returns
    /// the torrent hash. Release the string with `nodestone_string_free()`.
    pub fn nodestone_client_seed_downloaded(
        client: *mut NodestoneClient,
        torrenthash: *const c_char,
        out_torrenthash: *mut *mut c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;

    // upload policy and network cost (0.4.0)
    pub fn nodestone_client_set_upload_policy(
        client: *mut NodestoneClient,
        policy: *const NodestoneUploadPolicy,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_upload_policy(
        client: *mut NodestoneClient,
        out_policy: *mut NodestoneUploadPolicy,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_set_network_cost(
        client: *mut NodestoneClient,
        cost: c_int,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_network_cost(
        client: *mut NodestoneClient,
        out_cost: *mut c_int,
        out_error: *mut NodestoneError,
    ) -> c_int;

    // listing
    pub fn nodestone_client_list_torrents(
        client: *mut NodestoneClient,
        out_result: *mut NodestoneTorrentListingResult,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_torrent_listing_free(result: *mut NodestoneTorrentListingResult);

    // housekeeping
    pub fn nodestone_client_prune(
        client: *mut NodestoneClient,
        out_error: *mut NodestoneError,
    ) -> c_int;
    pub fn nodestone_client_cache_size(client: *mut NodestoneClient) -> c_longlong;
    pub fn nodestone_client_shutdown(client: *mut NodestoneClient);
    pub fn nodestone_client_set_log_callback(
        client: *mut NodestoneClient,
        callback: Option<NodestoneLogCallback>,
        user: *mut c_void,
    );
    pub fn nodestone_client_diagnostics(
        client: *mut NodestoneClient,
        out_text: *mut *mut c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;

    // free / ownership
    pub fn nodestone_torrent_meta_free(meta: *mut NodestoneTorrentMeta);
    pub fn nodestone_delivery_result_free(result: *mut NodestoneDeliveryResult);
    pub fn nodestone_batch_result_free(result: *mut NodestoneBatchResult);
    pub fn nodestone_string_free(text: *mut c_char);

    // utilities
    pub fn nodestone_sdk_version() -> *const c_char;
    pub fn nodestone_ncp_version() -> *const c_char;
    pub fn nodestone_libtorrent_version() -> *const c_char;
    /// Built-in Compass URL. Static storage; must not be freed.
    pub fn nodestone_default_compass_url() -> *const c_char;
    /// Default metadata base URL. Static storage; must not be freed.
    pub fn nodestone_default_metadata_base_url() -> *const c_char;
    pub fn nodestone_nsfid_for_url(
        orig_url: *const c_char,
        out_nsfid: *mut *mut c_char,
        out_error: *mut NodestoneError,
    ) -> c_int;
}

// ---------------------------------------------------------------------------
// Small helpers shared with nodestone-core
// ---------------------------------------------------------------------------

/// Borrow a NUL-terminated C string as `&str`, or `None` for NULL / invalid UTF-8.
///
/// # Safety
/// `ptr` must be NULL or point at a valid NUL-terminated string that stays alive
/// for `'a`.
pub unsafe fn cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    std::ffi::CStr::from_ptr(ptr).to_str().ok()
}

/// Copy a NUL-terminated C string into an owned `String` (lossy, "" for NULL).
///
/// # Safety
/// Same contract as [`cstr_to_str`].
pub unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
}
