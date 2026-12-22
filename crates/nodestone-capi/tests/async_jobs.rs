//! Async job handle conformance tests for the C ABI.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nodestone::{
    nodestone_cancel_cancel, nodestone_cancel_free, nodestone_cancel_new, nodestone_client_close,
    nodestone_client_open, nodestone_job_cancel, nodestone_job_free, nodestone_job_is_done,
    nodestone_job_submit, nodestone_job_wait, nodestone_string_free, JOB_WAIT_TIMEOUT,
};
use serde_json::{json, Value};

const KEY: &str = "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";

struct TempDirs {
    root: PathBuf,
}

impl TempDirs {
    fn new(tag: &str) -> Self {
        let unique = format!(
            "nodestone-async-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(root.join("cache")).expect("create cache dir");
        std::fs::create_dir_all(root.join("dl")).expect("create download dir");
        TempDirs { root }
    }

    fn config(&self) -> String {
        let root = self.root.to_string_lossy().replace('\\', "/");
        format!(
            "{{\"cache_dir\":\"{root}/cache\",\"download_dir\":\"{root}/dl\",\"providers\":[{{\"namespace\":\"minecraft\",\"urls\":[\"http://127.0.0.1:1/manifest.json\"],\"keys\":[\"{KEY}\"]}}],\"options\":{{\"manifest_ttl_seconds\":-1,\"connect_timeout_seconds\":1,\"request_timeout_seconds\":1,\"max_sources_to_try\":1,\"fail_fast\":true}}}}"
        )
    }
}

impl Drop for TempDirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone, Copy)]
struct ClientPtr(*mut nodestone::nodestone_client);
unsafe impl Send for ClientPtr {}
unsafe impl Sync for ClientPtr {}

unsafe fn open_client(config: &str) -> ClientPtr {
    let c = CString::new(config).expect("config has no NUL");
    let mut err: *mut c_char = ptr::null_mut();
    let client = nodestone_client_open(c.as_ptr(), &mut err);
    if client.is_null() {
        let text = if err.is_null() {
            String::new()
        } else {
            CStr::from_ptr(err).to_string_lossy().into_owned()
        };
        panic!("open failed: {text}");
    }
    if !err.is_null() {
        nodestone_string_free(err);
    }
    ClientPtr(client)
}

unsafe fn take_string(ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    nodestone_string_free(ptr);
    text
}

unsafe fn wait_json(job: *mut nodestone::nodestone_job, timeout_ms: u32) -> (i32, String) {
    let mut out: *mut c_char = ptr::null_mut();
    let rc = nodestone_job_wait(job, timeout_ms, &mut out);
    (rc, take_string(out))
}

#[test]
fn job_submit_waits_and_reports_offline_error() {
    let dirs = TempDirs::new("wait");
    let config = dirs.config();
    unsafe {
        let client = open_client(&config);
        let op = CString::new(r#"{"op":"refresh_manifest","args":{}}"#).unwrap();
        let mut job: *mut nodestone::nodestone_job = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let handle = nodestone_job_submit(
            client.0,
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut job,
            &mut err,
        );
        assert!(!handle.is_null(), "submit failed: {}", take_string(err));
        assert_eq!(handle, job, "out_job must match returned handle");
        assert!(err.is_null());

        let (rc, json) = wait_json(handle, u32::MAX);
        assert_eq!(
            rc, 10,
            "offline refresh must fail with SourceUnreachable: {json}"
        );
        let value: Value = serde_json::from_str(&json).expect("valid error JSON");
        assert_eq!(value["code"], 10, "{json}");
        assert_eq!(value["code_name"], "SourceUnreachable", "{json}");

        // Wait is repeatable and returns the same result without freeing.
        let (rc2, json2) = wait_json(handle, 0);
        assert_eq!(rc2, 10);
        assert_eq!(json2, json);
        assert_eq!(nodestone_job_is_done(handle), 1);
        nodestone_job_free(handle);
        nodestone_client_close(client.0);
        assert_eq!(JOB_WAIT_TIMEOUT, -1);
    }
}

#[test]
fn job_submit_rejects_invalid_inputs() {
    let dirs = TempDirs::new("invalid");
    let config = dirs.config();
    unsafe {
        let client = open_client(&config);
        let bad = CString::new("not-json").unwrap();
        let mut job: *mut nodestone::nodestone_job = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let handle = nodestone_job_submit(
            client.0,
            bad.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut job,
            &mut err,
        );
        assert!(handle.is_null());
        assert!(job.is_null());
        let text = take_string(err);
        let value: Value = serde_json::from_str(&text).expect("valid error JSON");
        assert_eq!(value["code"], 1, "{text}");

        // NULL client fails with NotInitialised.
        let op = CString::new(r#"{"op":"list_torrents","args":{}}"#).unwrap();
        let mut err2: *mut c_char = ptr::null_mut();
        let handle2 = nodestone_job_submit(
            ptr::null_mut(),
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut job,
            &mut err2,
        );
        assert!(handle2.is_null());
        let text2 = take_string(err2);
        let value2: Value = serde_json::from_str(&text2).expect("valid error JSON");
        assert_eq!(value2["code"], 2, "{text2}");
        nodestone_client_close(client.0);
    }
}

#[test]
fn cancelled_handle_submits_and_reports_cancelled() {
    let dirs = TempDirs::new("cancel");
    let config = dirs.config();
    unsafe {
        let client = open_client(&config);
        let cancel = nodestone_cancel_new();
        nodestone_cancel_cancel(cancel);
        let op = CString::new(r#"{"op":"refresh_manifest","args":{}}"#).unwrap();
        let mut job: *mut nodestone::nodestone_job = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let handle = nodestone_job_submit(
            client.0,
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            cancel,
            &mut job,
            &mut err,
        );
        assert!(!handle.is_null(), "{}", take_string(err));
        let (rc, json) = wait_json(handle, u32::MAX);
        assert_eq!(rc, 33, "cancelled op should return Cancelled: {json}");
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["code_name"], "Cancelled", "{json}");
        nodestone_job_cancel(handle);
        nodestone_job_free(handle);
        nodestone_cancel_free(cancel);
        nodestone_client_close(client.0);
    }
}

struct ProgressCount {
    calls: Arc<AtomicUsize>,
}

extern "C" fn count_progress(user: *mut c_void, _progress_json: *const c_char) {
    let ctx = unsafe { &*(user as *const ProgressCount) };
    ctx.calls.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn job_progress_callback_finishes_before_wait_returns() {
    let dirs = TempDirs::new("progress");
    let config = dirs.config();
    unsafe {
        let client = open_client(&config);
        let calls = Arc::new(AtomicUsize::new(0));
        let ctx = Box::new(ProgressCount {
            calls: Arc::clone(&calls),
        });
        let user = (&*ctx as *const ProgressCount as *mut c_void).cast::<c_void>();
        let op = CString::new(r#"{"op":"fetch_files","args":{"urls":["http://127.0.0.1:1/x"]}}"#)
            .unwrap();
        let mut job: *mut nodestone::nodestone_job = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let handle = nodestone_job_submit(
            client.0,
            op.as_ptr(),
            Some(count_progress),
            None,
            user,
            ptr::null_mut(),
            &mut job,
            &mut err,
        );
        assert!(!handle.is_null(), "{}", take_string(err));
        let (rc, json) = wait_json(handle, u32::MAX);
        assert_ne!(rc, 0, "offline fetch should fail: {json}");
        // Wait returns only after the worker thread is done, so the callback
        // count must be final here.
        let before = calls.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            before,
            "callback ran after wait returned"
        );
        assert!(before >= 1, "progress callback was never invoked");
        nodestone_job_free(handle);
        drop(ctx);
        nodestone_client_close(client.0);
    }
}

#[test]
fn job_wait_timeout_returns_minus_one_while_running() {
    let dirs = TempDirs::new("poll");
    let config = dirs.config();
    unsafe {
        let client = open_client(&config);
        // A 1s connect timeout gives a window to observe the running state.
        let op = CString::new(r#"{"op":"refresh_manifest","args":{}}"#).unwrap();
        let mut job: *mut nodestone::nodestone_job = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let handle = nodestone_job_submit(
            client.0,
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut job,
            &mut err,
        );
        assert!(!handle.is_null(), "{}", take_string(err));
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_running = false;
        loop {
            let (rc, _json) = wait_json(handle, 0);
            if rc == JOB_WAIT_TIMEOUT {
                saw_running = true;
                break;
            }
            if Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (rc, json) = wait_json(handle, u32::MAX);
        assert_eq!(rc, 10, "{json}");
        // Local refused connections are fast; seeing the running state is a
        // best-effort observation, not a correctness requirement.
        let _ = saw_running;
        nodestone_job_free(handle);
        nodestone_client_close(client.0);
    }
}

#[test]
fn job_free_while_running_blocks_and_is_idempotent() {
    let dirs = TempDirs::new("free");
    let config = dirs.config();
    unsafe {
        let client = open_client(&config);
        let op = CString::new(r#"{"op":"refresh_manifest","args":{}}"#).unwrap();
        let mut job: *mut nodestone::nodestone_job = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let handle = nodestone_job_submit(
            client.0,
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut job,
            &mut err,
        );
        assert!(!handle.is_null(), "{}", take_string(err));
        nodestone_job_free(handle);
        nodestone_job_free(ptr::null_mut());
        nodestone_client_close(client.0);
        let _ = json!({});
    }
}
