//! Opaque C ABI 0 for `nodestone-core`.
//!
//! The ABI exposes only opaque handles, scalar return codes and NUL-terminated
//! UTF-8 JSON strings. Progress callbacks and per-call log callbacks are
//! borrowed for the duration of one call and never retained. A client may
//! additionally install one persistent log callback with
//! [`nodestone_client_set_log_callback`]; it is retained until replaced,
//! cleared or the client is closed.

mod dispatch;
mod wire;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use nodestone_core::{
    CancelHandle, Client, Error, ErrorCode, ErrorPhase, LogEvent, Progress, ProgressScope, Result,
};

/// The ABI version implemented by this crate.
pub const ABI_VERSION: u32 = 0;

/// C callback receiving one JSON event. The string is valid only for the
/// duration of the callback invocation.
pub type ProgressCallback = Option<extern "C" fn(user: *mut c_void, progress_json: *const c_char)>;
/// C callback receiving one JSON log event. The string is valid only for the
/// duration of the callback invocation.
pub type LogCallback = Option<extern "C" fn(user: *mut c_void, log_json: *const c_char)>;

/// Opaque client handle. The C header exposes this only as an incomplete type.
#[allow(non_camel_case_types)]
pub struct nodestone_client {
    // A non-zero-sized token: every live handle must have a distinct address
    // because the registry is keyed by it. A zero-sized box would return the
    // same dangling pointer for every handle.
    _private: u8,
}

/// State shared by the registry and every in-flight call of one handle. A call
/// looks the state up by handle address and never dereferences the handle
/// memory, so closing a handle from another thread can never race with a call
/// reading the handle object.
struct ClientState {
    inner: Arc<Client>,
    logs: Arc<LogDispatcher>,
    closing: AtomicBool,
}

static CLIENT_HANDLES: OnceLock<Mutex<HashMap<usize, Arc<ClientState>>>> = OnceLock::new();

fn client_handles() -> &'static Mutex<HashMap<usize, Arc<ClientState>>> {
    CLIENT_HANDLES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lookup_client(client: *mut nodestone_client) -> Option<Arc<ClientState>> {
    if client.is_null() {
        return None;
    }
    let handles = client_handles()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    handles.get(&(client as usize)).cloned()
}

/// Opaque cancellation handle. Clones share one cancellation flag.
#[allow(non_camel_case_types)]
pub struct nodestone_cancel {
    inner: CancelHandle,
}

static VERSION_C: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
static EMPTY_C: &[u8] = b"\0";
static LIBTORRENT_VERSION_C: OnceLock<Vec<u8>> = OnceLock::new();
static NCP_VERSION_C: OnceLock<Vec<u8>> = OnceLock::new();
static DEFAULT_COMPASS_URL_C: OnceLock<Vec<u8>> = OnceLock::new();
static DEFAULT_METADATA_BASE_URL_C: OnceLock<Vec<u8>> = OnceLock::new();

fn cached_c_string(
    cell: &'static OnceLock<Vec<u8>>,
    value: impl FnOnce() -> String,
) -> *const c_char {
    let mut bytes = value().into_bytes();
    bytes.push(0);
    cell.get_or_init(|| bytes).as_ptr() as *const c_char
}

#[derive(Clone, Copy)]
struct LogTarget {
    callback: extern "C" fn(user: *mut c_void, log_json: *const c_char),
    user: usize,
}

impl LogTarget {
    fn emit(&self, event: LogEvent) {
        let level_name = match event.level {
            0 => "info",
            1 => "warn",
            2 => "error",
            _ => "debug",
        };
        let payload = serde_json::json!({
            "level": event.level,
            "level_name": level_name,
            "message": event.message,
        })
        .to_string();
        if let Ok(text) = CString::new(payload) {
            (self.callback)(self.user as *mut c_void, text.as_ptr());
        }
    }
}

// Thread-local stack of `(dispatcher, generation)` pairs for callbacks that
// are currently executing on this thread. A setter or close called from
// inside a callback excludes these frames from the "in-flight" count it waits
// for, so a callback can replace or clear its own registration without
// deadlocking on itself.
thread_local! {
    static ACTIVE_LOG_CALLBACKS: RefCell<Vec<(usize, u64)>> = const { RefCell::new(Vec::new()) };
}

struct LogState {
    target: Option<LogTarget>,
    generation: u64,
    active: HashMap<u64, usize>,
    closed: bool,
}

/// Persistent log callback registry owned by one `nodestone_client`.
///
/// The user callback is always invoked without holding `state`, so callbacks
/// may register, replace, clear or close the same client (reentrantly) and
/// other threads may do so concurrently. Replacements and closes wait for
/// callbacks of the retired generation that are already in flight on other
/// threads, which gives callers a hard lifetime boundary for `user` and for
/// binding-side objects referenced by the callback. Callback frames already
/// executing on the calling thread are excluded from that wait.
struct LogDispatcher {
    state: Mutex<LogState>,
    cv: Condvar,
}

impl LogDispatcher {
    fn new() -> Self {
        LogDispatcher {
            state: Mutex::new(LogState {
                target: None,
                generation: 0,
                active: HashMap::new(),
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LogState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn self_frames(&self, generation: Option<u64>) -> usize {
        let self_ptr = self as *const LogDispatcher as usize;
        ACTIVE_LOG_CALLBACKS.with(|stack| {
            stack
                .borrow()
                .iter()
                .filter(|(dispatcher, current)| {
                    *dispatcher == self_ptr && generation.map_or(true, |g| *current == g)
                })
                .count()
        })
    }

    /// Delivers one event to the current persistent callback, if any.
    fn emit(&self, event: LogEvent) {
        let (target, generation) = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            let Some(target) = state.target else {
                return;
            };
            let generation = state.generation;
            *state.active.entry(generation).or_insert(0) += 1;
            (target, generation)
        };
        let self_ptr = self as *const LogDispatcher as usize;
        ACTIVE_LOG_CALLBACKS.with(|stack| stack.borrow_mut().push((self_ptr, generation)));
        let _ = catch_unwind(AssertUnwindSafe(|| target.emit(event)));
        ACTIVE_LOG_CALLBACKS.with(|stack| {
            stack.borrow_mut().pop();
        });
        let mut state = self.lock();
        if let Some(count) = state.active.get_mut(&generation) {
            *count -= 1;
            if *count == 0 {
                state.active.remove(&generation);
            }
        }
        // A waiter may target a generation that is not the one that just
        // finished (another generation can still be active), so wake every
        // waiter instead of only on an empty map.
        self.cv.notify_all();
    }

    /// Installs `target` (or clears it) and waits until callbacks of the
    /// previous generation already in flight on other threads have returned.
    /// Frames on the calling thread are allowed to finish after this returns.
    fn set_target(&self, target: Option<LogTarget>) {
        let mut state = self.lock();
        if state.closed {
            return;
        }
        let old_generation = state.generation;
        state.target = target;
        state.generation = old_generation.wrapping_add(1);
        let self_frames = self.self_frames(Some(old_generation));
        while state.active.get(&old_generation).copied().unwrap_or(0) > self_frames {
            state = self
                .cv
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Permanently stops delivery. Waits for in-flight callbacks on other
    /// threads; callback frames on the calling thread (a reentrant close from
    /// inside a callback) finish on their own without any new invocation.
    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.target = None;
        state.generation = state.generation.wrapping_add(1);
        loop {
            let self_frames = self.self_frames(None);
            let total: usize = state.active.values().sum();
            if total <= self_frames {
                return;
            }
            state = self
                .cv
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// Returns the JSON-facing operation schema version.
pub const fn schema_version() -> u32 {
    wire::OP_SCHEMA_VERSION
}

/// Returns the ABI version (0).
#[no_mangle]
pub extern "C" fn nodestone_abi_version() -> u32 {
    catch_unwind(|| ABI_VERSION).unwrap_or(ABI_VERSION)
}

/// Returns the SDK version as a static NUL-terminated string.
#[no_mangle]
pub extern "C" fn nodestone_version() -> *const c_char {
    catch_unwind(|| VERSION_C.as_ptr() as *const c_char)
        .unwrap_or(EMPTY_C.as_ptr() as *const c_char)
}

/// Returns the linked libtorrent version, or `"unknown"` when the engine shim
/// is not linked through the core (the current pre-release state).
#[no_mangle]
pub extern "C" fn nodestone_libtorrent_version() -> *const c_char {
    catch_unwind(|| {
        LIBTORRENT_VERSION_C
            .get_or_init(|| {
                let version = nodestone_core::libtorrent_version();
                let version = if version.is_empty() {
                    "unknown"
                } else {
                    version
                };
                let mut bytes = version.as_bytes().to_vec();
                bytes.push(0);
                bytes
            })
            .as_ptr() as *const c_char
    })
    .unwrap_or(EMPTY_C.as_ptr() as *const c_char)
}

/// Returns the stable symbolic name of a numeric core error code as a static
/// NUL-terminated string. Unknown codes return `"Unknown"`.
#[no_mangle]
pub extern "C" fn nodestone_error_code_name(code: i32) -> *const c_char {
    catch_unwind(|| match ErrorCode::from_i32(code) {
        Some(ErrorCode::Ok) => b"Ok\0".as_ptr() as *const c_char,
        Some(ErrorCode::InvalidArgument) => b"InvalidArgument\0".as_ptr() as *const c_char,
        Some(ErrorCode::NotInitialised) => b"NotInitialised\0".as_ptr() as *const c_char,
        Some(ErrorCode::SourceUnreachable) => b"SourceUnreachable\0".as_ptr() as *const c_char,
        Some(ErrorCode::ManifestRejected) => b"ManifestRejected\0".as_ptr() as *const c_char,
        Some(ErrorCode::NoUsableSource) => b"NoUsableSource\0".as_ptr() as *const c_char,
        Some(ErrorCode::RevisionRollback) => b"RevisionRollback\0".as_ptr() as *const c_char,
        Some(ErrorCode::IntegrityFailure) => b"IntegrityFailure\0".as_ptr() as *const c_char,
        Some(ErrorCode::NotFound) => b"NotFound\0".as_ptr() as *const c_char,
        Some(ErrorCode::TorrentUnavailable) => b"TorrentUnavailable\0".as_ptr() as *const c_char,
        Some(ErrorCode::TorrentInvalid) => b"TorrentInvalid\0".as_ptr() as *const c_char,
        Some(ErrorCode::DownloadFailed) => b"DownloadFailed\0".as_ptr() as *const c_char,
        Some(ErrorCode::Cancelled) => b"Cancelled\0".as_ptr() as *const c_char,
        Some(ErrorCode::StorageFailure) => b"StorageFailure\0".as_ptr() as *const c_char,
        Some(ErrorCode::SignatureFailure) => b"SignatureFailure\0".as_ptr() as *const c_char,
        Some(ErrorCode::CaBundleMissing) => b"CaBundleMissing\0".as_ptr() as *const c_char,
        Some(ErrorCode::UploadDisabled) => b"UploadDisabled\0".as_ptr() as *const c_char,
        Some(ErrorCode::MetadataUnavailable) => b"MetadataUnavailable\0".as_ptr() as *const c_char,
        Some(ErrorCode::DiskFull) => b"DiskFull\0".as_ptr() as *const c_char,
        Some(ErrorCode::InternalError) => b"InternalError\0".as_ptr() as *const c_char,
        None => b"Unknown\0".as_ptr() as *const c_char,
    })
    .unwrap_or(b"Unknown\0".as_ptr() as *const c_char)
}

/// Returns the implemented NCP revision as a static NUL-terminated string.
#[no_mangle]
pub extern "C" fn nodestone_ncp_version() -> *const c_char {
    catch_unwind(|| cached_c_string(&NCP_VERSION_C, || nodestone_core::ncp_version().to_owned()))
        .unwrap_or(EMPTY_C.as_ptr() as *const c_char)
}

/// Returns the built-in Compass source URL as a static NUL-terminated string.
#[no_mangle]
pub extern "C" fn nodestone_default_compass_url() -> *const c_char {
    catch_unwind(|| {
        cached_c_string(&DEFAULT_COMPASS_URL_C, || {
            nodestone_core::Provider::minecraft()
                .urls
                .into_iter()
                .next()
                .unwrap_or_default()
        })
    })
    .unwrap_or(EMPTY_C.as_ptr() as *const c_char)
}

/// Returns the built-in Mojang metadata base URL as a static NUL-terminated
/// string.
#[no_mangle]
pub extern "C" fn nodestone_default_metadata_base_url() -> *const c_char {
    catch_unwind(|| {
        cached_c_string(&DEFAULT_METADATA_BASE_URL_C, || {
            nodestone_core::metadata::MOJANG_METADATA_BASE.to_owned()
        })
    })
    .unwrap_or(EMPTY_C.as_ptr() as *const c_char)
}

/// Computes the NSFID for an HTTP(S) origin URL. On success writes a
/// caller-owned string to `*out_nsfid`, writes NULL to `*error_json` when
/// non-NULL, and returns 0. On failure leaves `*out_nsfid` NULL, writes an
/// error JSON object to `*error_json` when non-NULL, and returns the error
/// code. The caller frees the successful string with `nodestone_string_free`.
///
/// # Safety
///
/// `orig_url` must be NULL or a NUL-terminated string valid for the call.
/// `out_nsfid` must be a valid writable `char *` slot (it may not be NULL).
/// `error_json` must be NULL or a valid writable `char *` slot.
#[no_mangle]
pub unsafe extern "C" fn nodestone_nsfid_for_url(
    orig_url: *const c_char,
    out_nsfid: *mut *mut c_char,
    error_json: *mut *mut c_char,
) -> i32 {
    if !out_nsfid.is_null() {
        unsafe {
            *out_nsfid = ptr::null_mut();
        }
    }
    if !error_json.is_null() {
        unsafe {
            *error_json = ptr::null_mut();
        }
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        if out_nsfid.is_null() {
            return Err(wire::parse_err("out_nsfid is null"));
        }
        let url = read_c_string(orig_url, "orig_url")?;
        let nsfid = nodestone_core::protocol::url::nsfid_from_url(url.trim())?;
        let text =
            CString::new(nsfid).map_err(|_| wire::internal_panic("nodestone_nsfid_for_url"))?;
        unsafe {
            *out_nsfid = text.into_raw();
        }
        Ok(())
    }));
    match result {
        Ok(Ok(())) => ErrorCode::Ok.as_i32(),
        Ok(Err(error)) => {
            unsafe {
                write_error_output(error_json, &error);
            }
            error.code.as_i32()
        }
        Err(_) => {
            let error = wire::internal_panic("nodestone_nsfid_for_url");
            unsafe {
                write_error_output(error_json, &error);
            }
            error.code.as_i32()
        }
    }
}

/// Frees a string returned through an output pointer by this library.
/// Passing NULL is a no-op. The pointer must not be freed twice.
///
/// # Safety
///
/// `string` must be NULL or a pointer returned by `nodestone_client_open`'s
/// `error_json`, by `nodestone_client_call`'s `out_json`, by `nodestone_nsfid_for_url`'s
/// `out_nsfid` or `error_json`, or by this library's allocation routines, and
/// must not have been freed previously. Static strings returned by
/// `nodestone_version` / `nodestone_ncp_version` / `nodestone_libtorrent_version` /
/// `nodestone_default_compass_url` / `nodestone_default_metadata_base_url` must not be
/// passed here.
#[no_mangle]
pub unsafe extern "C" fn nodestone_string_free(string: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if string.is_null() {
            return;
        }
        unsafe {
            drop(CString::from_raw(string));
        }
    }));
}

fn read_c_string(ptr: *const c_char, name: &str) -> Result<String> {
    if ptr.is_null() {
        return Err(wire::parse_err(format!("{name} is null")));
    }
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    if bytes.is_empty() {
        return Err(wire::parse_err(format!("{name} is empty")));
    }
    if bytes.len() > wire::MAX_JSON_BYTES {
        return Err(wire::parse_err(format!(
            "{name} exceeds the {}-byte maximum",
            wire::MAX_JSON_BYTES
        )));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| wire::parse_err(format!("{name} is not valid UTF-8")))?;
    Ok(text.to_owned())
}

unsafe fn write_output(out_json: *mut *mut c_char, json: &str) {
    if out_json.is_null() {
        return;
    }
    let cstring = CString::new(json).unwrap_or_else(|_| {
        CString::new(wire::INTERNAL_ERROR_JSON)
            .unwrap_or_else(|_| unsafe { CString::from_vec_unchecked(b"{}".to_vec()) })
    });
    unsafe {
        *out_json = cstring.into_raw();
    }
}

unsafe fn write_error_output(out_json: *mut *mut c_char, error: &Error) {
    unsafe {
        write_error_output_with_revision(out_json, error, -1);
    }
}

unsafe fn write_error_output_with_revision(
    out_json: *mut *mut c_char,
    error: &Error,
    local_revision: i64,
) {
    let json = wire::error_to_json(error, local_revision);
    unsafe {
        write_output(out_json, &json);
    }
}

/// Opens a client from a JSON configuration object. On success returns an
/// opaque handle and sets `*error_json` to NULL. On failure returns NULL and,
/// when `error_json` is non-NULL, stores a caller-owned error JSON string.
///
/// # Safety
///
/// `config_json` must be NULL or a valid pointer to a NUL-terminated string
/// that stays readable for the call. `error_json` must be NULL or a valid,
/// aligned, writable `char *` slot.
#[no_mangle]
pub unsafe extern "C" fn nodestone_client_open(
    config_json: *const c_char,
    error_json: *mut *mut c_char,
) -> *mut nodestone_client {
    if !error_json.is_null() {
        unsafe {
            *error_json = ptr::null_mut();
        }
    }
    let result = catch_unwind(AssertUnwindSafe(
        || -> Result<(*mut nodestone_client, Arc<ClientState>)> {
            let text = read_c_string(config_json, "config_json")?;
            let config = wire::parse_config(&text)?;
            let client = Client::open(config)?;
            let logs = Arc::new(LogDispatcher::new());
            let sink_logs = Arc::clone(&logs);
            client.set_log_sink(Some(Arc::new(move |event: LogEvent| {
                sink_logs.emit(event);
            })));
            let state = Arc::new(ClientState {
                inner: Arc::new(client),
                logs,
                closing: AtomicBool::new(false),
            });
            let handle = Box::into_raw(Box::new(nodestone_client { _private: 0 }));
            Ok((handle, state))
        },
    ));
    match result {
        Ok(Ok((handle, state))) => {
            // Register under the address of the token box. The handle memory
            // itself carries no state, so calls never dereference it.
            client_handles()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(handle as usize, state);
            handle
        }
        Ok(Err(error)) => {
            unsafe {
                write_error_output(error_json, &error);
            }
            ptr::null_mut()
        }
        Err(_) => {
            let error = wire::internal_panic("nodestone_client_open");
            unsafe {
                write_error_output(error_json, &error);
            }
            ptr::null_mut()
        }
    }
}

/// Closes and frees a client handle. Passing NULL is a no-op. Calls already in
/// flight keep their own internal reference and finish safely. A persistent
/// log callback is cleared; callbacks already running on other threads are
/// awaited before this returns, and no callback is invoked after it returns.
/// A close issued from inside a persistent callback is allowed: it marks the
/// handle as closing first, and the final "client shut down" log emitted by
/// the outer close may re-enter that callback; a nested close of the same
/// handle issued from the callback returns without freeing it a second time.
/// The pointer must not be used again after the outer close returns, and
/// callers must serialize close from multiple threads (only a reentrant close
/// from the callback thread is supported).
///
/// # Safety
///
/// `client` must be NULL or a live handle returned by `nodestone_client_open`
/// that has not already been closed. A reentrant close from the callback
/// thread is a no-op while the outer close is in progress, but the pointer
/// must not be used after the outer close returns. Do not call close
/// concurrently from multiple threads on the same handle.
#[no_mangle]
pub unsafe extern "C" fn nodestone_client_close(client: *mut nodestone_client) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if client.is_null() {
            return;
        }
        // Remove the state first. A reentrant close from a persistent
        // callback (including one emitted by `shutdown`) finds no entry and
        // returns without touching the token box a second time; concurrent
        // closes likewise become a no-op. Calls already in flight hold their
        // own Arc<ClientState> and finish safely.
        let state = {
            let mut handles = client_handles()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            handles.remove(&(client as usize))
        };
        let Some(state) = state else {
            return;
        };
        // The token box is never dereferenced after open; free it now.
        unsafe {
            drop(Box::from_raw(client));
        }
        if state.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        // `shutdown` may emit a final "client shut down" log event; keep the
        // persistent callback registered until it completes, then close the
        // dispatcher and wait for in-flight callbacks.
        state.inner.shutdown();
        state.logs.close();
    }));
}

/// Installs, replaces or clears the persistent log callback of a client.
///
/// `callback` is retained together with `user` until this function is called
/// again with a different callback, with a NULL callback (which clears the
/// registration), or until `nodestone_client_close` completes. Every core log
/// event emitted by the client — including events emitted outside any
/// `nodestone_client_call`, for example from an engine or background thread —
/// is delivered as one JSON object with the same shape as the per-call
/// `log_cb` event. The callback may run on any thread that emits a log event;
/// it is not necessarily the thread that registered it or the thread that
/// called an operation. The JSON string is valid only for the duration of the
/// callback invocation.
///
/// While a `nodestone_client_call` is running with a non-NULL `log_cb`, each
/// log event is delivered once to that per-call callback and once to the
/// persistent callback (if registered); a NULL `log_cb` still delivers to the
/// persistent callback. Registering, replacing or clearing waits for
/// callbacks of the previous registration that are already in flight on other
/// threads; callbacks running on the calling thread (a reentrant registration
/// from inside a callback) are not waited for, but no new event is delivered
/// to the old callback once this function returns. The callback is invoked
/// without holding internal locks, so it may call this function, request
/// cancellation, or close the same client; blocking inside a callback blocks
/// log delivery on the emitting thread and may block concurrent registration
/// changes.
///
/// Passing a NULL `client` is a no-op.
///
/// # Safety
///
/// `client` must be NULL or a live handle returned by `nodestone_client_open`
/// that has not been closed. `callback` must be NULL or a valid C-ABI
/// function pointer that does not unwind across the boundary. `user` must
/// remain valid for every callback invocation until the registration is
/// replaced, cleared or the client is closed.
#[no_mangle]
pub unsafe extern "C" fn nodestone_client_set_log_callback(
    client: *mut nodestone_client,
    callback: LogCallback,
    user: *mut c_void,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if client.is_null() {
            return;
        }
        let target = callback.map(|callback| LogTarget {
            callback,
            user: user as usize,
        });
        if let Some(state) = lookup_client(client) {
            state.logs.set_target(target);
        }
    }));
}

/// Creates a cancellation handle. Returns NULL only if allocation failed or a
/// panic was caught.
#[no_mangle]
pub extern "C" fn nodestone_cancel_new() -> *mut nodestone_cancel {
    match catch_unwind(|| {
        Box::into_raw(Box::new(nodestone_cancel {
            inner: CancelHandle::new(),
        }))
    }) {
        Ok(handle) => handle,
        Err(_) => ptr::null_mut(),
    }
}

/// Requests cancellation through the handle. Safe to call from any thread or
/// from inside a progress callback. Passing NULL is a no-op.
///
/// # Safety
///
/// `cancel` must be NULL or a live handle returned by `nodestone_cancel_new` that has
/// not been freed.
#[no_mangle]
pub unsafe extern "C" fn nodestone_cancel_cancel(cancel: *mut nodestone_cancel) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if cancel.is_null() {
            return;
        }
        unsafe {
            (*cancel).inner.cancel();
        }
    }));
}

/// Returns 1 when the handle is NULL or cancellation has been requested, 0
/// otherwise.
///
/// # Safety
///
/// `cancel` must be NULL or a live handle returned by `nodestone_cancel_new` that has
/// not been freed.
#[no_mangle]
pub unsafe extern "C" fn nodestone_cancel_is_cancelled(cancel: *mut nodestone_cancel) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if cancel.is_null() {
            return 1;
        }
        if unsafe { (*cancel).inner.is_cancelled() } {
            1
        } else {
            0
        }
    }))
    .unwrap_or(1)
}

/// Frees a cancellation handle. Passing NULL is a no-op. The pointer must not
/// be used again after this function returns.
///
/// # Safety
///
/// `cancel` must be NULL or a live handle returned by `nodestone_cancel_new` that has
/// not already been freed.
#[no_mangle]
pub unsafe extern "C" fn nodestone_cancel_free(cancel: *mut nodestone_cancel) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if cancel.is_null() {
            return;
        }
        unsafe {
            drop(Box::from_raw(cancel));
        }
    }));
}

/// Executes one operation described by a JSON envelope. Returns 0 on success;
/// on failure returns the core error code (nonzero) and writes an error JSON
/// object to `out_json`. `out_json` must be non-NULL and is always populated on
/// return except when it is NULL itself. Progress and log callbacks run
/// synchronously on the calling thread and are never invoked after this
/// function returns.
///
/// # Safety
///
/// `client` must be NULL or a live handle returned by `nodestone_client_open`.
/// `op_json` must be NULL or a valid NUL-terminated string readable for the
/// call. `progress_cb` / `log_cb` must be NULL or valid C-ABI function
/// pointers that do not unwind across the boundary. `user` must be safe to
/// pass to the callbacks during the call. `cancel` must be NULL or a live
/// cancellation handle. `out_json` must be NULL or a valid, aligned, writable
/// `char *` slot. Concurrent calls and closes must synchronize on handle
/// lifetime as described in the C header.
#[no_mangle]
pub unsafe extern "C" fn nodestone_client_call(
    client: *mut nodestone_client,
    op_json: *const c_char,
    progress_cb: ProgressCallback,
    log_cb: LogCallback,
    user: *mut c_void,
    cancel: *mut nodestone_cancel,
    out_json: *mut *mut c_char,
) -> i32 {
    if out_json.is_null() {
        return ErrorCode::InvalidArgument.as_i32();
    }
    unsafe {
        *out_json = ptr::null_mut();
    }

    let mut known_revision = -1i64;
    let mut early_progress_scope: Option<Option<ProgressScope>> = None;
    let result = catch_unwind(AssertUnwindSafe(|| -> i32 {
        let operation = (|| -> Result<serde_json::Value> {
            let envelope_result = read_c_string(op_json, "op_json")
                .and_then(|op_text| wire::parse_op_envelope(&op_text));
            // Look the handle up in the registry instead of dereferencing it:
            // a concurrent close can free the token box at any time.
            let state = lookup_client(client);
            if state.is_none() {
                early_progress_scope = Some(match &envelope_result {
                    Ok(envelope) => dispatch::progress_scope_for_op(&envelope.op),
                    Err(_) => Some(ProgressScope::Batch),
                });
                return Err(
                    Error::new(ErrorCode::NotInitialised, "client handle is null")
                        .with_phase(ErrorPhase::Unknown),
                );
            }
            let envelope = match envelope_result {
                Ok(envelope) => envelope,
                Err(error) => {
                    early_progress_scope = Some(Some(ProgressScope::Batch));
                    return Err(error);
                }
            };
            let state = state.expect("client state was checked above");
            let client_arc = Arc::clone(&state.inner);
            let logs = Arc::clone(&state.logs);
            known_revision = client_arc.local_revision();
            let scope = dispatch::progress_scope_for_op(&envelope.op);
            early_progress_scope = Some(scope);
            let cancel_token = if cancel.is_null() {
                CancelHandle::new()
            } else {
                unsafe { (*cancel).inner.clone() }
            };
            let mut emitter = wire::ProgressEmitter::new(
                if scope.is_some() { progress_cb } else { None },
                user,
                scope.unwrap_or(ProgressScope::Batch),
            );
            // From here on the emitter owns the terminal frame, including the
            // error path below. Clear the fallback so a second terminal frame
            // is never delivered.
            early_progress_scope = None;
            emitter.set_item_nsfids(dispatch::item_nsfids_for_op(&envelope.op, &envelope.args));
            let log_target = log_cb.map(|callback| LogTarget {
                callback,
                user: user as usize,
            });
            let invoke = || {
                dispatch::dispatch(
                    &client_arc,
                    &envelope.op,
                    envelope.args,
                    &mut emitter,
                    &cancel_token,
                )
            };
            let result = match log_target {
                Some(target) => {
                    let sink_logs = Arc::clone(&logs);
                    client_arc.with_log_sink(
                        Arc::new(move |event: LogEvent| {
                            target.emit(event.clone());
                            sink_logs.emit(event);
                        }),
                        invoke,
                    )
                }
                None => invoke(),
            };
            emitter.finish();
            result
        })();

        if operation.is_err() {
            if let Some(Some(scope)) = early_progress_scope {
                if progress_cb.is_some() {
                    let mut emitter = wire::ProgressEmitter::new(progress_cb, user, scope);
                    emitter.finish();
                }
            }
        }

        match operation {
            Ok(value) => match wire::value_to_json(&value) {
                Ok(json) => {
                    unsafe {
                        write_output(out_json, &json);
                    }
                    ErrorCode::Ok.as_i32()
                }
                Err(error) => {
                    unsafe {
                        write_error_output_with_revision(out_json, &error, known_revision);
                    }
                    error.code.as_i32()
                }
            },
            Err(error) => {
                unsafe {
                    write_error_output_with_revision(out_json, &error, known_revision);
                }
                let code = error.code.as_i32();
                if code == 0 {
                    ErrorCode::InternalError.as_i32()
                } else {
                    code
                }
            }
        }
    }));

    match result {
        Ok(code) => code,
        Err(_) => {
            let error = wire::internal_panic("nodestone_client_call");
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                write_error_output_with_revision(out_json, &error, known_revision);
            }));
            error.code.as_i32()
        }
    }
}

/// Convenience function used by Rust callers and tests: reports whether the
/// progress event is a terminal frame for its operation scope.
pub fn is_terminal_progress(progress: &Progress) -> bool {
    progress.terminal
}

#[cfg(test)]
mod tests;
