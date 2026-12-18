//! Opaque C ABI v5 for `nodestone-core`.
//!
//! The ABI exposes only opaque handles, scalar return codes and NUL-terminated
//! UTF-8 JSON strings. No callback pointer or caller-provided context is
//! retained after a call returns. Progress callbacks run synchronously on the
//! calling thread and receive a terminal progress frame before the call
//! returns.

mod dispatch;
mod wire;

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::{Arc, OnceLock};

use nodestone_core::{
    CancelHandle, Client, Error, ErrorCode, ErrorPhase, LogEvent, Progress, ProgressScope, Result,
};

/// The ABI generation implemented by this crate.
pub const ABI_VERSION: u32 = 5;

/// C callback receiving one JSON event. The string is valid only for the
/// duration of the callback invocation.
pub type ProgressCallback = Option<extern "C" fn(user: *mut c_void, progress_json: *const c_char)>;
/// C callback receiving one JSON log event. The string is valid only for the
/// duration of the callback invocation.
pub type LogCallback = Option<extern "C" fn(user: *mut c_void, log_json: *const c_char)>;

/// Opaque client handle. The C header exposes this only as an incomplete type.
#[allow(non_camel_case_types)]
pub struct ns5_client {
    inner: Arc<Client>,
}

/// Opaque cancellation handle. Clones share one cancellation flag.
#[allow(non_camel_case_types)]
pub struct ns5_cancel {
    inner: CancelHandle,
}

static VERSION_C: &[u8] = concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes();
static EMPTY_C: &[u8] = b"\0";
static LIBTORRENT_VERSION_C: OnceLock<Vec<u8>> = OnceLock::new();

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

/// Returns the JSON-facing operation schema version.
pub const fn schema_version() -> u32 {
    wire::OP_SCHEMA_VERSION
}

/// Returns the ABI generation (5).
#[no_mangle]
pub extern "C" fn ns5_abi_version() -> u32 {
    catch_unwind(|| ABI_VERSION).unwrap_or(ABI_VERSION)
}

/// Returns the SDK version as a static NUL-terminated string.
#[no_mangle]
pub extern "C" fn ns5_version() -> *const c_char {
    catch_unwind(|| VERSION_C.as_ptr() as *const c_char)
        .unwrap_or(EMPTY_C.as_ptr() as *const c_char)
}

/// Returns the linked libtorrent version, or `"unknown"` when the engine shim
/// is not linked through the core (the current pre-release state).
#[no_mangle]
pub extern "C" fn ns5_libtorrent_version() -> *const c_char {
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

/// Frees a string returned through an output pointer by this library.
/// Passing NULL is a no-op. The pointer must not be freed twice.
///
/// # Safety
///
/// `string` must be NULL or a pointer returned by `ns5_client_open`'s
/// `error_json`, by `ns5_client_call`'s `out_json`, or by this library's
/// allocation routines, and must not have been freed previously. Static
/// strings returned by `ns5_version` / `ns5_libtorrent_version` must not be
/// passed here.
#[no_mangle]
pub unsafe extern "C" fn ns5_string_free(string: *mut c_char) {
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
    let json = wire::error_to_json(error);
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
pub unsafe extern "C" fn ns5_client_open(
    config_json: *const c_char,
    error_json: *mut *mut c_char,
) -> *mut ns5_client {
    if !error_json.is_null() {
        unsafe {
            *error_json = ptr::null_mut();
        }
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<*mut ns5_client> {
        let text = read_c_string(config_json, "config_json")?;
        let config = wire::parse_config(&text)?;
        let client = Client::open(config)?;
        Ok(Box::into_raw(Box::new(ns5_client {
            inner: Arc::new(client),
        })))
    }));
    match result {
        Ok(Ok(handle)) => handle,
        Ok(Err(error)) => {
            unsafe {
                write_error_output(error_json, &error);
            }
            ptr::null_mut()
        }
        Err(_) => {
            let error = wire::internal_panic("ns5_client_open");
            unsafe {
                write_error_output(error_json, &error);
            }
            ptr::null_mut()
        }
    }
}

/// Closes and frees a client handle. Passing NULL is a no-op. Calls already in
/// flight keep their own internal reference and finish safely. The pointer must
/// not be used again after this function returns.
///
/// # Safety
///
/// `client` must be NULL or a live handle returned by `ns5_client_open` that
/// has not already been closed, and callers must synchronize concurrent closes.
#[no_mangle]
pub unsafe extern "C" fn ns5_client_close(client: *mut ns5_client) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if client.is_null() {
            return;
        }
        unsafe {
            drop(Box::from_raw(client));
        }
    }));
}

/// Creates a cancellation handle. Returns NULL only if allocation failed or a
/// panic was caught.
#[no_mangle]
pub extern "C" fn ns5_cancel_new() -> *mut ns5_cancel {
    match catch_unwind(|| {
        Box::into_raw(Box::new(ns5_cancel {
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
/// `cancel` must be NULL or a live handle returned by `ns5_cancel_new` that has
/// not been freed.
#[no_mangle]
pub unsafe extern "C" fn ns5_cancel_cancel(cancel: *mut ns5_cancel) {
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
/// `cancel` must be NULL or a live handle returned by `ns5_cancel_new` that has
/// not been freed.
#[no_mangle]
pub unsafe extern "C" fn ns5_cancel_is_cancelled(cancel: *mut ns5_cancel) -> i32 {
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
/// `cancel` must be NULL or a live handle returned by `ns5_cancel_new` that has
/// not already been freed.
#[no_mangle]
pub unsafe extern "C" fn ns5_cancel_free(cancel: *mut ns5_cancel) {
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
/// `client` must be NULL or a live handle returned by `ns5_client_open`.
/// `op_json` must be NULL or a valid NUL-terminated string readable for the
/// call. `progress_cb` / `log_cb` must be NULL or valid C-ABI function
/// pointers that do not unwind across the boundary. `user` must be safe to
/// pass to the callbacks during the call. `cancel` must be NULL or a live
/// cancellation handle. `out_json` must be NULL or a valid, aligned, writable
/// `char *` slot. Concurrent calls and closes must synchronize on handle
/// lifetime as described in the C header.
#[no_mangle]
pub unsafe extern "C" fn ns5_client_call(
    client: *mut ns5_client,
    op_json: *const c_char,
    progress_cb: ProgressCallback,
    log_cb: LogCallback,
    user: *mut c_void,
    cancel: *mut ns5_cancel,
    out_json: *mut *mut c_char,
) -> i32 {
    if out_json.is_null() {
        return ErrorCode::InvalidArgument.as_i32();
    }
    unsafe {
        *out_json = ptr::null_mut();
    }

    let result = catch_unwind(AssertUnwindSafe(|| -> i32 {
        let operation = (|| -> Result<serde_json::Value> {
            if client.is_null() {
                return Err(
                    Error::new(ErrorCode::NotInitialised, "client handle is null")
                        .with_phase(ErrorPhase::Unknown),
                );
            }
            let client_arc = unsafe { (*client).inner.clone() };
            let op_text = read_c_string(op_json, "op_json")?;
            let envelope = wire::parse_op_envelope(&op_text)?;
            let scope = dispatch::progress_scope_for_op(&envelope.op);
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
                    client_arc.with_log_sink(Arc::new(move |event| target.emit(event)), invoke)
                }
                None => invoke(),
            };
            emitter.finish();
            result
        })();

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
                        write_error_output(out_json, &error);
                    }
                    error.code.as_i32()
                }
            },
            Err(error) => {
                unsafe {
                    write_error_output(out_json, &error);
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
            let error = wire::internal_panic("ns5_client_call");
            let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                write_error_output(out_json, &error);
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
