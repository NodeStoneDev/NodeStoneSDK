//! Offline C ABI conformance, stress and callback-isolation tests.
//!
//! These tests drive the exported C ABI exactly like the Java and .NET
//! bindings do, but with no network access: every provider points at
//! `http://127.0.0.1:1/manifest.json` with one-second timeouts, so any
//! manifest fetch fails deterministically with `SourceUnreachable (10)`.
//!
//! The consistency matrix in this file is mirrored by the Java
//! (`io.nodestone.sdk.OfflineConsistencyTest`) and .NET
//! (`Nodestone.Sdk.OfflineTests`) suites so that the same inputs are checked
//! for the same error codes and names in all three languages.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nodestone::{
    nodestone_abi_version, nodestone_cancel_cancel, nodestone_cancel_free,
    nodestone_cancel_is_cancelled, nodestone_cancel_new, nodestone_client_call,
    nodestone_client_close, nodestone_client_open, nodestone_default_compass_url,
    nodestone_default_metadata_base_url, nodestone_error_code_name, nodestone_libtorrent_version,
    nodestone_ncp_version, nodestone_nsfid_for_url, nodestone_string_free, nodestone_version,
};
use serde_json::{json, Value};

const KEY: &str = "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";
const URL_A: &str = "https://example.invalid/x";
const URL_UNICODE: &str = "https://example.invalid/\u{6587}\u{4ef6}-\u{03b1}\u{03b2}-\u{1f600}.bin";
const ZERO_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct TempDirs {
    root: PathBuf,
}

impl TempDirs {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let unique = format!(
            "nodestone-capi-{}-{}-{}-{}",
            tag,
            std::process::id(),
            n,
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

    fn path(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().replace('\\', "/")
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

#[derive(Clone, Copy)]
struct CancelPtr(*mut nodestone::nodestone_cancel);
unsafe impl Send for CancelPtr {}
unsafe impl Sync for CancelPtr {}

unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr).to_string_lossy().into_owned()
}

/// Reads a library-owned string and frees it with `nodestone_string_free`.
unsafe fn take_string(ptr: *mut c_char) -> String {
    let text = cstr_to_string(ptr);
    nodestone_string_free(ptr);
    text
}

unsafe fn open_client(config: &str) -> ClientPtr {
    let c = CString::new(config).expect("config has no NUL");
    let mut err: *mut c_char = ptr::null_mut();
    let client = nodestone_client_open(c.as_ptr(), &mut err);
    if client.is_null() {
        panic!("open failed: {}", take_string(err));
    }
    assert!(err.is_null(), "open succeeded but still wrote an error");
    ClientPtr(client)
}

unsafe fn close_client(client: ClientPtr) {
    nodestone_client_close(client.0);
}

struct CallResult {
    rc: i32,
    json: String,
}

unsafe fn call(client: ClientPtr, op_json: &str) -> CallResult {
    let c = CString::new(op_json).expect("op json has no NUL");
    let mut out: *mut c_char = ptr::null_mut();
    let rc = nodestone_client_call(
        client.0,
        c.as_ptr(),
        None,
        None,
        ptr::null_mut(),
        ptr::null_mut(),
        &mut out,
    );
    CallResult {
        rc,
        json: take_string(out),
    }
}

unsafe fn call_with_cancel(client: ClientPtr, op_json: &str, cancel: CancelPtr) -> CallResult {
    let c = CString::new(op_json).expect("op json has no NUL");
    let mut out: *mut c_char = ptr::null_mut();
    let rc = nodestone_client_call(
        client.0,
        c.as_ptr(),
        None,
        None,
        ptr::null_mut(),
        cancel.0,
        &mut out,
    );
    CallResult {
        rc,
        json: take_string(out),
    }
}

fn parse(json: &str) -> Value {
    serde_json::from_str(json).unwrap_or_else(|e| panic!("invalid JSON ({e}): {json}"))
}

/// Asserts a failed call reports the expected numeric code and symbolic name,
/// returns the parsed error object.
fn expect_error(res: &CallResult, code: i32, code_name: &str) -> Value {
    assert_eq!(res.rc, code, "rc mismatch; json={}", res.json);
    let v = parse(&res.json);
    assert_eq!(v["code"], code, "error JSON code; json={}", res.json);
    assert_eq!(
        v["code_name"], code_name,
        "error JSON code_name; json={}",
        res.json
    );
    assert!(
        v["message"]
            .as_str()
            .map(|s| !s.is_empty())
            .unwrap_or(false),
        "error JSON message must be non-empty; json={}",
        res.json
    );
    assert!(
        v["phase"].as_str().is_some(),
        "error JSON phase missing; json={}",
        res.json
    );
    assert!(
        v["retryable"].is_boolean(),
        "error JSON retryable missing; json={}",
        res.json
    );
    v
}

fn expect_ok(res: &CallResult) -> Value {
    assert_eq!(
        res.rc, 0,
        "expected success; rc={} json={}",
        res.rc, res.json
    );
    parse(&res.json)
}

fn get_files_op(n: usize, unicode: bool) -> String {
    let mut inputs = Vec::with_capacity(n);
    for i in 0..n {
        if unicode {
            inputs.push(format!(
                "https://example.invalid/\u{6587}\u{4ef6}-\u{03b1}\u{03b2}-\u{1f600}-{i}.bin"
            ));
        } else {
            inputs.push(format!("https://example.invalid/f/{i}.bin"));
        }
    }
    json!({ "op": "get_files", "args": { "inputs": inputs } }).to_string()
}

// ---------------------------------------------------------------------------
// Callback capture state (callbacks run synchronously on the calling thread)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ProgressCapture {
    frames: Vec<String>,
    logs: Vec<String>,
    reentrant_calls: usize,
    reentrant_ok: bool,
    cancel: *mut nodestone::nodestone_cancel,
    cancelled_in_callback: bool,
}

extern "C" fn on_progress(user: *mut c_void, progress_json: *const c_char) {
    if user.is_null() {
        return;
    }
    // SAFETY: `user` always points to the live ProgressCapture of the
    // synchronous `call_with_callbacks` invocation on this thread.
    unsafe {
        let cap = &mut *(user as *mut ProgressCapture);
        cap.frames.push(cstr_to_string(progress_json));

        // Re-entrant calls into the C ABI from inside a callback must be safe.
        let abi = nodestone_abi_version();
        let mapped = cstr_to_string(nodestone_error_code_name(0));
        nodestone_string_free(ptr::null_mut());
        cap.reentrant_calls += 1;
        cap.reentrant_ok = abi == 0 && mapped == "Ok";

        // Cancelling from inside a progress callback is what the Java and
        // .NET bindings do when a listener aborts or throws.
        if !cap.cancel.is_null() && !cap.cancelled_in_callback {
            cap.cancelled_in_callback = true;
            nodestone_cancel_cancel(cap.cancel);
        }
    }
}

extern "C" fn on_log(user: *mut c_void, log_json: *const c_char) {
    if user.is_null() {
        return;
    }
    unsafe {
        let cap = &mut *(user as *mut ProgressCapture);
        cap.logs.push(cstr_to_string(log_json));
    }
}

unsafe fn call_with_callbacks(
    client: ClientPtr,
    op_json: &str,
    cancel: Option<CancelPtr>,
    cap: &mut ProgressCapture,
) -> CallResult {
    let c = CString::new(op_json).expect("op json has no NUL");
    let mut out: *mut c_char = ptr::null_mut();
    let user = (cap as *mut ProgressCapture).cast::<c_void>();
    let rc = nodestone_client_call(
        client.0,
        c.as_ptr(),
        Some(on_progress),
        Some(on_log),
        user,
        cancel.map(|c| c.0).unwrap_or(ptr::null_mut()),
        &mut out,
    );
    CallResult {
        rc,
        json: take_string(out),
    }
}

// ---------------------------------------------------------------------------
// 1. ABI and static helpers
// ---------------------------------------------------------------------------

#[test]
fn abi_and_static_helpers_are_stable() {
    unsafe {
        assert_eq!(nodestone_abi_version(), 0, "ABI version must be 0");

        let version = cstr_to_string(nodestone_version());
        assert_eq!(version, "0.6.0-pre.1");
        assert!(!cstr_to_string(nodestone_libtorrent_version()).is_empty());
        assert!(!cstr_to_string(nodestone_ncp_version()).is_empty());
        assert!(cstr_to_string(nodestone_default_compass_url()).starts_with("http"));
        assert!(cstr_to_string(nodestone_default_metadata_base_url()).starts_with("http"));

        // Every documented error code maps to a stable symbolic name.
        let table: &[(i32, &str)] = &[
            (0, "Ok"),
            (1, "InvalidArgument"),
            (2, "NotInitialised"),
            (10, "SourceUnreachable"),
            (11, "ManifestRejected"),
            (12, "NoUsableSource"),
            (13, "RevisionRollback"),
            (14, "IntegrityFailure"),
            (20, "NotFound"),
            (30, "TorrentUnavailable"),
            (31, "TorrentInvalid"),
            (32, "DownloadFailed"),
            (33, "Cancelled"),
            (40, "StorageFailure"),
            (41, "SignatureFailure"),
            (42, "CaBundleMissing"),
            (43, "UploadDisabled"),
            (44, "MetadataUnavailable"),
            (45, "DiskFull"),
            (99, "InternalError"),
            (-1, "Unknown"),
            (12345, "Unknown"),
        ];
        for (code, name) in table {
            assert_eq!(
                cstr_to_string(nodestone_error_code_name(*code)),
                *name,
                "code {code} name"
            );
        }

        // NSFID helper: valid URL, non-URL, NULL and empty inputs.
        let mut nsfid: *mut c_char = ptr::null_mut();
        let mut err: *mut c_char = ptr::null_mut();
        let url = CString::new(URL_A).unwrap();
        assert_eq!(
            nodestone_nsfid_for_url(url.as_ptr(), &mut nsfid, &mut err),
            0
        );
        assert!(err.is_null(), "success must not write error JSON");
        assert_eq!(
            take_string(nsfid),
            "url:aHR0cHM6Ly9leGFtcGxlLmludmFsaWQveA=="
        );

        let unicode = CString::new(URL_UNICODE).unwrap();
        let mut nsfid = ptr::null_mut();
        let mut err = ptr::null_mut();
        assert_eq!(
            nodestone_nsfid_for_url(unicode.as_ptr(), &mut nsfid, &mut err),
            0
        );
        let unicode_id = take_string(nsfid);
        assert!(unicode_id.starts_with("url:"), "{unicode_id}");
        assert!(
            unicode_id.is_ascii(),
            "identifier must be ASCII: {unicode_id}"
        );

        let bad = CString::new("not-a-url").unwrap();
        let mut nsfid = ptr::null_mut();
        let mut err = ptr::null_mut();
        assert_eq!(
            nodestone_nsfid_for_url(bad.as_ptr(), &mut nsfid, &mut err),
            1
        );
        assert!(nsfid.is_null(), "failed lookup must not return an id");
        let v = parse(&take_string(err));
        assert_eq!(v["code"], 1);
        assert_eq!(v["code_name"], "InvalidArgument");
        assert_eq!(v["phase"], "unknown");
        assert!(v["message"]
            .as_str()
            .unwrap()
            .contains("not an absolute http(s) URL"));

        let mut nsfid = ptr::null_mut();
        let mut err = ptr::null_mut();
        assert_eq!(
            nodestone_nsfid_for_url(ptr::null(), &mut nsfid, &mut err),
            1
        );
        let v = parse(&take_string(err));
        assert_eq!(v["message"], "orig_url is null");
        assert_eq!(v["phase"], "parse");

        let empty = CString::new("").unwrap();
        let mut nsfid = ptr::null_mut();
        let mut err = ptr::null_mut();
        assert_eq!(
            nodestone_nsfid_for_url(empty.as_ptr(), &mut nsfid, &mut err),
            1
        );
        let v = parse(&take_string(err));
        assert_eq!(v["message"], "orig_url is empty");
        assert_eq!(v["phase"], "parse");

        // Freeing NULL is a documented no-op.
        nodestone_string_free(ptr::null_mut());
    }
}

// ---------------------------------------------------------------------------
// 2. Offline consistency matrix (mirrored by Java and .NET)
// ---------------------------------------------------------------------------

#[test]
fn offline_consistency_matrix_matches_bindings() {
    unsafe {
        let dirs = TempDirs::new("matrix");
        let client = open_client(&dirs.config());

        // refresh_manifest tries the loopback provider and fails after the
        // 1-second connect timeout with SourceUnreachable (code 10).
        let started = Instant::now();
        let res = call(client, r#"{"op":"refresh_manifest","args":{}}"#);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "refresh_manifest should fail promptly"
        );
        let v = expect_error(&res, 10, "SourceUnreachable");
        assert_eq!(v["phase"], "http");
        assert!(v["message"].as_str().unwrap().contains("unreachable"));

        // The failed refresh must not break the client.
        expect_ok(&call(client, r#"{"op":"list_torrents","args":{}}"#));
        let v = expect_ok(&call(client, r#"{"op":"local_revision","args":{}}"#));
        assert_eq!(v["revision"], -1);

        let missing_torrent = dirs.path("missing.torrent");
        let cases: Vec<(&str, String, i32, &str, Option<&str>)> = vec![
            (
                "malformed_envelope",
                "{not json".to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "unknown_envelope_field",
                r#"{"op":"list_torrents","args":{},"extra":1}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "unknown_operation",
                r#"{"op":"nonexistent_op"}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "empty_operation_name",
                r#"{"op":""}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "unsupported_schema_version",
                r#"{"op":"list_torrents","args":{},"schema_version":2}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "unknown_args_field",
                r#"{"op":"list_torrents","args":{"bogus":1}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "args_wrong_type",
                r#"{"op":"list_torrents","args":"not-an-object"}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "get_files_wrong_field",
                r#"{"op":"get_files","args":{"urls":["https://example.invalid/x"]}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "get_files_wrong_input_type",
                r#"{"op":"get_files","args":{"inputs":"not-an-array"}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "get_files_non_string_entry",
                r#"{"op":"get_files","args":{"inputs":[123]}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "get_torrent_bad_hash",
                json!({"op":"get_torrent","args":{"torrenthash":"not-a-hash"}}).to_string(),
                1,
                "InvalidArgument",
                Some("unknown"),
            ),
            (
                "get_torrent_unknown_hash",
                json!({"op":"get_torrent","args":{"torrenthash":ZERO_HASH}}).to_string(),
                30,
                "TorrentUnavailable",
                Some("unknown"),
            ),
            (
                "get_torrent_for_url_bad_url",
                json!({"op":"get_torrent_for_url","args":{"orig_url":"not-a-url"}}).to_string(),
                1,
                "InvalidArgument",
                Some("unknown"),
            ),
            (
                "get_torrent_for_url_unknown_url",
                json!({"op":"get_torrent_for_url","args":{"orig_url":URL_A}}).to_string(),
                20,
                "NotFound",
                None,
            ),
            (
                "get_file_bad_url",
                json!({"op":"get_file","args":{"nsfid_or_url":"not-a-url"}}).to_string(),
                1,
                "InvalidArgument",
                Some("unknown"),
            ),
            (
                "get_file_unknown_url",
                json!({"op":"get_file","args":{"nsfid_or_url":URL_A}}).to_string(),
                20,
                "NotFound",
                None,
            ),
            (
                "fetch_files_bad_url",
                json!({"op":"fetch_files","args":{"urls":["not-a-url"]}}).to_string(),
                1,
                "InvalidArgument",
                None,
            ),
            (
                "fetch_files_unknown_url",
                json!({"op":"fetch_files","args":{"urls":[URL_A]}}).to_string(),
                10,
                "SourceUnreachable",
                None,
            ),
            (
                "fetch_files_wrong_field",
                r#"{"op":"fetch_files","args":{"inputs":["https://example.invalid/x"]}}"#
                    .to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "download_files_wrong_field",
                r#"{"op":"download_files","args":{"urls":["https://example.invalid/x"]}}"#
                    .to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "download_files_unknown_request",
                json!({"op":"download_files","args":{"requests":[{"nsfid_or_url":URL_A}]}})
                    .to_string(),
                10,
                "SourceUnreachable",
                None,
            ),
            (
                "plan_seed_unknown_hash",
                json!({"op":"plan_seed","args":{"torrenthash":ZERO_HASH}}).to_string(),
                20,
                "NotFound",
                None,
            ),
            (
                "seed_downloaded_unknown_hash",
                json!({"op":"seed_downloaded","args":{"torrenthash":ZERO_HASH}}).to_string(),
                20,
                "NotFound",
                None,
            ),
            (
                "seed_state_unknown_hash",
                json!({"op":"seed_state","args":{"torrenthash":ZERO_HASH}}).to_string(),
                30,
                "TorrentUnavailable",
                None,
            ),
            (
                "pause_seed_unknown_hash",
                json!({"op":"pause_seed","args":{"torrenthash":ZERO_HASH}}).to_string(),
                30,
                "TorrentUnavailable",
                None,
            ),
            (
                "resume_seed_unknown_hash",
                json!({"op":"resume_seed","args":{"torrenthash":ZERO_HASH}}).to_string(),
                30,
                "TorrentUnavailable",
                None,
            ),
            (
                "stop_seed_unknown_hash",
                json!({"op":"stop_seed","args":{"torrenthash":ZERO_HASH}}).to_string(),
                30,
                "TorrentUnavailable",
                None,
            ),
            (
                "seed_torrent_missing_file",
                json!({"op":"seed_torrent","args":{"path":missing_torrent}}).to_string(),
                30,
                "TorrentUnavailable",
                None,
            ),
            (
                "service_seed_unknown_hash",
                json!({"op":"service_seed","args":{"torrenthash":ZERO_HASH,"run_for_ms":0}})
                    .to_string(),
                30,
                "TorrentUnavailable",
                None,
            ),
            (
                "seed_version_malformed_json",
                json!({"op":"seed_version","args":{"version_json":"{"}}).to_string(),
                1,
                "InvalidArgument",
                Some("io"),
            ),
            (
                "add_provider_duplicate_namespace",
                json!({"op":"add_provider","args":{"namespace":"minecraft","urls":["http://127.0.0.1:1/other.json"],"keys":[KEY]}})
                    .to_string(),
                1,
                "InvalidArgument",
                None,
            ),
            (
                "set_options_negative_connections",
                r#"{"op":"set_options","args":{"max_web_seed_connections":-1}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "set_options_port_order",
                r#"{"op":"set_options","args":{"listen_port_start":7000,"listen_port_end":6000}}"#
                    .to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "set_options_unknown_field",
                r#"{"op":"set_options","args":{"bogus":1}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "set_upload_limits_negative",
                r#"{"op":"set_upload_limits","args":{"rate_limit":-1,"daily_limit":0}}"#
                    .to_string(),
                1,
                "InvalidArgument",
                Some("unknown"),
            ),
            (
                "set_network_cost_invalid",
                r#"{"op":"set_network_cost","args":{"network_cost":"bogus"}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "set_upload_policy_invalid",
                r#"{"op":"set_upload_policy","args":{"bogus":true}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "provider_at_negative",
                r#"{"op":"provider_at","args":{"index":-1}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("parse"),
            ),
            (
                "provider_at_out_of_range",
                r#"{"op":"provider_at","args":{"index":5}}"#.to_string(),
                1,
                "InvalidArgument",
                Some("unknown"),
            ),
        ];

        for (tag, op_json, code, code_name, phase) in &cases {
            let res = call(client, op_json);
            if res.rc != *code || parse(&res.json)["code_name"] != *code_name {
                panic!(
                    "case {tag}: expected {code}/{code_name}, got rc={} json={}",
                    res.rc, res.json
                );
            }
            let v = expect_error(&res, *code, code_name);
            if let Some(expected_phase) = phase {
                assert_eq!(
                    v["phase"], *expected_phase,
                    "case {tag}: phase mismatch; json={}",
                    res.json
                );
            }
        }

        // OK cases shared by the bindings.
        let v = expect_ok(&call(client, r#"{"op":"list_torrents","args":{}}"#));
        assert_eq!(v["torrents"], json!([]));
        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));
        let v = expect_ok(&call(client, r#"{"op":"list_torrents","args":null}"#));
        assert_eq!(v["torrents"], json!([]));
        let v = expect_ok(&call(client, r#"{"op":"provider_count"}"#));
        assert_eq!(v["count"], 1);
        let v = expect_ok(&call(
            client,
            r#"{"op":"provider_revision","args":{"namespace":"does-not-exist"}}"#,
        ));
        assert_eq!(v["revision"], -1);
        let v = expect_ok(&call(client, r#"{"op":"seed_status","args":{}}"#));
        assert_eq!(v["seeds"], json!([]));
        let v = expect_ok(&call(client, r#"{"op":"upload_limits","args":{}}"#));
        assert_eq!(
            v["upload_limits"],
            json!({"rate_limit": 0, "daily_limit": 0})
        );
        let v = expect_ok(&call(client, r#"{"op":"uploaded_today"}"#));
        assert_eq!(v["bytes"], 0);
        let v = expect_ok(&call(client, r#"{"op":"remaining_daily_upload"}"#));
        assert_eq!(v["bytes"], -1);
        let v = expect_ok(&call(client, r#"{"op":"upload_policy"}"#));
        assert_eq!(
            v["upload_policy"],
            json!({
                "detect_network_cost": true,
                "seed_on_metered": false,
                "upload_while_downloading": true
            })
        );
        let v = expect_ok(&call(client, r#"{"op":"network_cost"}"#));
        let default_cost = v["network_cost"].as_str().unwrap_or("");
        assert!(
            matches!(default_cost, "unknown" | "unmetered" | "metered"),
            "unexpected default network_cost: {default_cost:?}"
        );
        let v = expect_ok(&call(client, r#"{"op":"options_json"}"#));
        assert_eq!(v["options"]["enable_trackers"], true);

        // get_files single results: same failure shape the bindings decode.
        let res = call(
            client,
            &json!({"op":"get_files","args":{"inputs":[URL_A]}}).to_string(),
        );
        let v = expect_ok(&res);
        assert_eq!(v["files_verified"], 0);
        assert_eq!(v["files_unverifiable"], 0);
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["ok"], false);
        assert_eq!(results[0]["code"], 20);
        assert_eq!(results[0]["code_name"], "NotFound");
        assert_eq!(results[0]["input"], URL_A);
        assert_eq!(
            results[0]["nsfid_or_url"],
            "url:aHR0cHM6Ly9leGFtcGxlLmludmFsaWQveA=="
        );
        assert!(!results[0]["message"].as_str().unwrap().is_empty());

        // The Unicode input must be echoed byte-for-byte.
        let res = call(
            client,
            &json!({"op":"get_files","args":{"inputs":[URL_UNICODE]}}).to_string(),
        );
        let v = expect_ok(&res);
        assert_eq!(v["results"][0]["input"], URL_UNICODE);
        assert_eq!(v["results"][0]["code"], 20);
        assert_eq!(v["results"][0]["code_name"], "NotFound");

        // Empty batches succeed with an empty result list.
        let v = expect_ok(&call(client, r#"{"op":"get_files","args":{"inputs":[]}}"#));
        assert_eq!(v["results"], json!([]));
        let v = expect_ok(&call(client, r#"{"op":"fetch_files","args":{"urls":[]}}"#));
        assert_eq!(v["results"], json!([]));
        let v = expect_ok(&call(
            client,
            r#"{"op":"download_files","args":{"requests":[]}}"#,
        ));
        assert_eq!(v["results"], json!([]));

        // add_provider / providers / provider_at after the failed duplicate.
        let v = expect_ok(&call(
            client,
            &json!({"op":"add_provider","args":{"namespace":"extra","urls":["http://127.0.0.1:1/x"],"keys":[KEY]}}).to_string(),
        ));
        assert_eq!(v, json!({}));
        let v = expect_ok(&call(client, r#"{"op":"provider_count"}"#));
        assert_eq!(v["count"], 2);
        let v = expect_ok(&call(client, r#"{"op":"provider_at","args":{"index":1}}"#));
        assert_eq!(v["provider"]["namespace"], "extra");
        let v = expect_ok(&call(client, r#"{"op":"provider_at","args":{"index":0}}"#));
        assert_eq!(v["provider"]["namespace"], "minecraft");
        let v = expect_ok(&call(client, r#"{"op":"providers"}"#));
        assert_eq!(v["providers"].as_array().unwrap().len(), 2);
        let res = call(client, r#"{"op":"provider_at","args":{"index":5}}"#);
        let v = expect_error(&res, 1, "InvalidArgument");
        assert!(v["message"].as_str().unwrap().contains("out of range"));

        // set_options / options_json / set_network_cost round-trip.
        let v = expect_ok(&call(
            client,
            r#"{"op":"set_options","args":{"max_web_seed_connections":3}}"#,
        ));
        assert_eq!(v, json!({}));
        let v = expect_ok(&call(client, r#"{"op":"options_json"}"#));
        assert_eq!(v["options"]["max_web_seed_connections"], 3);
        let v = expect_ok(&call(
            client,
            r#"{"op":"set_options","args":{"enable_trackers":false}}"#,
        ));
        assert_eq!(v, json!({}));
        let v = expect_ok(&call(client, r#"{"op":"options_json"}"#));
        assert_eq!(v["options"]["enable_trackers"], false);
        let v = expect_ok(&call(
            client,
            r#"{"op":"set_trackers_enabled","args":{"enabled":true}}"#,
        ));
        assert_eq!(v, json!({}));
        let v = expect_ok(&call(client, r#"{"op":"options_json"}"#));
        assert_eq!(v["options"]["enable_trackers"], true);
        let v = expect_ok(&call(
            client,
            r#"{"op":"set_network_cost","args":{"network_cost":"unmetered"}}"#,
        ));
        assert_eq!(v, json!({}));
        let v = expect_ok(&call(client, r#"{"op":"network_cost"}"#));
        assert_eq!(v["network_cost"], "unmetered");
        let v = expect_ok(&call(
            client,
            r#"{"op":"set_upload_limits","args":{"rate_limit":1024,"daily_limit":4096}}"#,
        ));
        assert_eq!(v, json!({}));
        let v = expect_ok(&call(client, r#"{"op":"upload_limits"}"#));
        assert_eq!(
            v["upload_limits"],
            json!({"rate_limit": 1024, "daily_limit": 4096})
        );
        let v = expect_ok(&call(client, r#"{"op":"uploaded_today"}"#));
        assert_eq!(v["bytes"], 0);
        let v = expect_ok(&call(client, r#"{"op":"remaining_daily_upload"}"#));
        assert_eq!(v["bytes"], 4096);

        // Shutdown is terminal for subsequent calls; second shutdown is a no-op.
        let v = expect_ok(&call(client, r#"{"op":"shutdown","args":{}}"#));
        assert_eq!(v, json!({}));
        let res = call(client, r#"{"op":"list_torrents","args":{}}"#);
        let v = expect_error(&res, 2, "NotInitialised");
        assert!(v["message"].as_str().unwrap().contains("shut down"));
        let v = expect_ok(&call(client, r#"{"op":"local_revision","args":{}}"#));
        assert_eq!(v["revision"], -1);
        // shutdown again after shutdown: whichever rc, it must not crash; the
        // client is already shut down so either success or NotInitialised.
        let res = call(client, r#"{"op":"shutdown","args":{}}"#);
        assert!(
            res.rc == 0 || res.rc == 2,
            "rc={} json={}",
            res.rc,
            res.json
        );

        close_client(client);
    }
}

// ---------------------------------------------------------------------------
// 3. Handle / argument validation
// ---------------------------------------------------------------------------

#[test]
fn null_and_invalid_handles_and_arguments_are_rejected() {
    unsafe {
        // client_open argument validation.
        let mut err: *mut c_char = ptr::null_mut();
        assert!(nodestone_client_open(ptr::null(), &mut err).is_null());
        let v = parse(&take_string(err));
        assert_eq!(v["code"], 1);
        assert_eq!(v["code_name"], "InvalidArgument");
        assert_eq!(v["message"], "config_json is null");
        assert_eq!(v["phase"], "parse");

        let empty = CString::new("").unwrap();
        let mut err = ptr::null_mut();
        assert!(nodestone_client_open(empty.as_ptr(), &mut err).is_null());
        let v = parse(&take_string(err));
        assert_eq!(v["message"], "config_json is empty");
        assert_eq!(v["phase"], "parse");

        let invalid_json = CString::new("{not json").unwrap();
        let mut err = ptr::null_mut();
        assert!(nodestone_client_open(invalid_json.as_ptr(), &mut err).is_null());
        let v = parse(&take_string(err));
        assert_eq!(v["code"], 1);
        assert_eq!(v["code_name"], "InvalidArgument");
        assert_eq!(v["phase"], "parse");

        let empty_config = CString::new("{}").unwrap();
        let mut err = ptr::null_mut();
        assert!(nodestone_client_open(empty_config.as_ptr(), &mut err).is_null());
        let v = parse(&take_string(err));
        assert_eq!(v["code"], 1);
        assert_eq!(v["code_name"], "InvalidArgument");

        let invalid_utf8 =
            CString::from_vec_with_nul(b"{\"op\":\"x\",\"y\":\"\xC3\x28\"}\0".to_vec()).unwrap();
        let mut err = ptr::null_mut();
        assert!(nodestone_client_open(invalid_utf8.as_ptr(), &mut err).is_null());
        let v = parse(&take_string(err));
        assert_eq!(v["code"], 1);
        assert_eq!(v["message"], "config_json is not valid UTF-8");
        assert_eq!(v["phase"], "parse");

        // Closing a NULL client is a documented no-op.
        nodestone_client_close(ptr::null_mut());

        // Null client handle on call: NotInitialised for a valid envelope,
        // InvalidArgument for a malformed envelope.
        let op = CString::new(r#"{"op":"list_torrents","args":{}}"#).unwrap();
        let mut out: *mut c_char = ptr::null_mut();
        let rc = nodestone_client_call(
            ptr::null_mut(),
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
        );
        assert_eq!(rc, 2);
        let v = parse(&take_string(out));
        assert_eq!(v["code_name"], "NotInitialised");
        assert_eq!(v["message"], "client handle is null");
        assert_eq!(v["phase"], "unknown");

        let bad = CString::new("{not json").unwrap();
        let mut out = ptr::null_mut();
        let rc = nodestone_client_call(
            ptr::null_mut(),
            bad.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
        );
        // A NULL client handle is checked before the envelope is parsed, so
        // even a malformed envelope reports NotInitialised.
        assert_eq!(rc, 2);
        let v = parse(&take_string(out));
        assert_eq!(v["code_name"], "NotInitialised");
        assert_eq!(v["message"], "client handle is null");
        assert_eq!(v["phase"], "unknown");

        // Open a real client for call argument checks.
        let dirs = TempDirs::new("args");
        let client = open_client(&dirs.config());

        // out_json == NULL is rejected.
        let op = CString::new(r#"{"op":"local_revision"}"#).unwrap();
        let rc = nodestone_client_call(
            client.0,
            op.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        assert_eq!(rc, 1, "out_json == NULL must be rejected");

        // op_json == NULL / empty.
        let mut out = ptr::null_mut();
        let rc = nodestone_client_call(
            client.0,
            ptr::null(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
        );
        assert_eq!(rc, 1);
        let v = parse(&take_string(out));
        assert_eq!(v["message"], "op_json is null");
        assert_eq!(v["phase"], "parse");

        let empty = CString::new("").unwrap();
        let mut out = ptr::null_mut();
        let rc = nodestone_client_call(
            client.0,
            empty.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
        );
        assert_eq!(rc, 1);
        let v = parse(&take_string(out));
        assert_eq!(v["message"], "op_json is empty");
        assert_eq!(v["phase"], "parse");

        // Cancel handle lifecycle.
        assert_eq!(nodestone_cancel_is_cancelled(ptr::null_mut()), 1);
        let cancel = nodestone_cancel_new();
        assert!(!cancel.is_null());
        assert_eq!(nodestone_cancel_is_cancelled(cancel), 0);
        nodestone_cancel_cancel(cancel);
        assert_eq!(nodestone_cancel_is_cancelled(cancel), 1);
        nodestone_cancel_cancel(cancel); // idempotent
        assert_eq!(nodestone_cancel_is_cancelled(cancel), 1);
        let cancel_ptr = CancelPtr(cancel);

        // The cancel precheck happens before operation validation.
        let res = call_with_cancel(client, r#"{"op":"nonexistent_op"}"#, cancel_ptr);
        let v = expect_error(&res, 33, "Cancelled");
        assert_eq!(v["phase"], "unknown");
        assert_eq!(v["message"], "operation cancelled");

        let res = call_with_cancel(
            client,
            &json!({"op":"fetch_files","args":{"urls":["not-a-url"]}}).to_string(),
            cancel_ptr,
        );
        expect_error(&res, 33, "Cancelled");

        // Cancelled calls leave the client usable.
        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));

        nodestone_cancel_free(cancel);
        nodestone_cancel_free(ptr::null_mut()); // no-op
        close_client(client);
    }
}

// ---------------------------------------------------------------------------
// 4. Large JSON responses, limits and UTF-8 integrity
// ---------------------------------------------------------------------------

#[test]
fn large_json_boundary_and_utf8_roundtrip() {
    unsafe {
        let dirs = TempDirs::new("large");
        let client = open_client(&dirs.config());

        // More than 64 KiB with multi-byte UTF-8 inputs: no truncation, no
        // replacement characters, every URL echoed verbatim.
        let n_unicode = 1200usize;
        let res = call(client, &get_files_op(n_unicode, true));
        let v = expect_ok(&res);
        assert!(
            res.json.len() > 64 * 1024,
            "expected > 64 KiB response, got {} bytes",
            res.json.len()
        );
        assert!(
            !res.json.contains('\u{FFFD}'),
            "response contains U+FFFD replacement characters"
        );
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), n_unicode);
        for idx in [0usize, 1, 599, n_unicode - 1] {
            let expected = format!(
                "https://example.invalid/\u{6587}\u{4ef6}-\u{03b1}\u{03b2}-\u{1f600}-{idx}.bin"
            );
            assert_eq!(results[idx]["input"], expected, "unicode input {idx}");
            assert_eq!(results[idx]["ok"], false);
            assert_eq!(results[idx]["code"], 20);
            assert_eq!(results[idx]["code_name"], "NotFound");
            assert!(results[idx]["nsfid_or_url"]
                .as_str()
                .unwrap()
                .starts_with("url:"));
        }

        // Multi-megabyte response (well above 64 KiB and several MiB).
        let n_ascii = 30000usize;
        let res = call(client, &get_files_op(n_ascii, false));
        let v = expect_ok(&res);
        assert!(
            res.json.len() > 4 * 1024 * 1024,
            "expected multi-MiB response, got {} bytes",
            res.json.len()
        );
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), n_ascii);
        assert_eq!(results[0]["input"], "https://example.invalid/f/0.bin");
        assert_eq!(
            results[n_ascii - 1]["input"],
            format!("https://example.invalid/f/{}.bin", n_ascii - 1)
        );
        assert_eq!(results[n_ascii / 2]["code"], 20);

        // Input JSON above the 16 MiB limit is rejected with InvalidArgument.
        let pad = "A".repeat(16 * 1024 * 1024 + 1);
        let oversized = format!(r#"{{"op":"list_torrents","args":{{}},"pad":"{pad}"}}"#);
        assert!(oversized.len() > 16 * 1024 * 1024);
        let res = call(client, &oversized);
        let v = expect_error(&res, 1, "InvalidArgument");
        assert_eq!(v["phase"], "parse");
        assert!(
            v["message"].as_str().unwrap().contains("maximum"),
            "unexpected message: {}",
            v["message"]
        );
        drop(oversized);
        drop(pad);

        // Client remains healthy after the oversized rejection.
        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));
        close_client(client);
    }
}

// ---------------------------------------------------------------------------
// 5. Many returned strings and free paths
// ---------------------------------------------------------------------------

#[test]
fn many_string_results_free_path() {
    unsafe {
        let dirs = TempDirs::new("free");
        let client = open_client(&dirs.config());

        // 1500 successful NSFID results.
        for _ in 0..1500 {
            let url = CString::new(URL_A).unwrap();
            let mut nsfid: *mut c_char = ptr::null_mut();
            let mut err: *mut c_char = ptr::null_mut();
            let rc = nodestone_nsfid_for_url(url.as_ptr(), &mut nsfid, &mut err);
            assert_eq!(rc, 0);
            let text = take_string(nsfid);
            assert!(text.starts_with("url:"));
            assert!(err.is_null());
        }

        // 500 failed NSFID lookups, each with an error JSON string to free.
        let bad = CString::new("not-a-url").unwrap();
        for _ in 0..500 {
            let mut nsfid: *mut c_char = ptr::null_mut();
            let mut err: *mut c_char = ptr::null_mut();
            let rc = nodestone_nsfid_for_url(bad.as_ptr(), &mut nsfid, &mut err);
            assert_eq!(rc, 1);
            assert!(nsfid.is_null());
            let v = parse(&take_string(err));
            assert_eq!(v["code"], 1);
        }

        // 300 successful operation results.
        for _ in 0..300 {
            let res = call(client, r#"{"op":"options_json"}"#);
            let v = expect_ok(&res);
            assert!(v["options"].is_object());
        }

        // 200 batch results.
        let one = json!({"op":"get_files","args":{"inputs":[URL_A]}}).to_string();
        for _ in 0..200 {
            let res = call(client, &one);
            let v = expect_ok(&res);
            assert_eq!(v["results"].as_array().unwrap().len(), 1);
        }

        // 100 error results from operations.
        for _ in 0..100 {
            let res = call(
                client,
                &json!({"op":"get_file","args":{"nsfid_or_url":"not-a-url"}}).to_string(),
            );
            let v = expect_error(&res, 1, "InvalidArgument");
            assert!(v["message"].as_str().unwrap().contains("URL"));
        }

        // Static helper strings freed repeatedly.
        for _ in 0..500 {
            let version = cstr_to_string(nodestone_version());
            assert_eq!(version, "0.6.0-pre.1");
            let name = cstr_to_string(nodestone_error_code_name(20));
            assert_eq!(name, "NotFound");
        }

        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));
        close_client(client);
    }
}

// ---------------------------------------------------------------------------
// 6. Concurrency: one client, multiple clients
// ---------------------------------------------------------------------------

#[test]
fn concurrent_calls_on_one_client_and_multi_client() {
    unsafe {
        let dirs = TempDirs::new("conc");
        let client = open_client(&dirs.config());

        // 8 threads x 20 iterations against the same client handle.
        let mut handles = Vec::new();
        for thread_idx in 0..8usize {
            let c = client;
            handles.push(thread::spawn(move || -> Vec<String> {
                let mut failures = Vec::new();
                for iter in 0..20usize {
                    let which = (thread_idx + iter) % 8;
                    let res = match which {
                        0 => call(c, r#"{"op":"local_revision"}"#),
                        1 => call(c, r#"{"op":"options_json"}"#),
                        2 => call(c, r#"{"op":"list_torrents"}"#),
                        3 => call(
                            c,
                            r#"{"op":"provider_revision","args":{"namespace":"does-not-exist"}}"#,
                        ),
                        4 => call(
                            c,
                            &json!({"op":"get_files","args":{"inputs":[URL_A,"https://example.invalid/y","https://example.invalid/z"]}}).to_string(),
                        ),
                        5 => call(c, r#"{"op":"upload_limits"}"#),
                        6 => call(c, r#"{"op":"uploaded_today"}"#),
                        _ => call(c, r#"{"op":"remaining_daily_upload"}"#),
                    };
                    if res.rc != 0 {
                        failures.push(format!("thread {thread_idx} iter {iter} which {which}: rc={} json={}", res.rc, res.json));
                        continue;
                    }
                    let v = parse(&res.json);
                    let ok = match which {
                        0 | 3 => v["revision"] == -1,
                        1 => v["options"].is_object(),
                        2 => v["torrents"] == json!([]),
                        4 => v["results"].as_array().map(|a| a.len() == 3).unwrap_or(false),
                        5 => v["upload_limits"].is_object(),
                        6 => v["bytes"] == 0,
                        _ => v["bytes"] == -1,
                    };
                    if !ok {
                        failures.push(format!("thread {thread_idx} iter {iter} which {which}: unexpected {v}"));
                    }
                }
                failures
            }));
        }
        for (idx, handle) in handles.into_iter().enumerate() {
            let failures = handle
                .join()
                .unwrap_or_else(|_| panic!("worker {idx} panicked"));
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }

        // Same client still healthy after concurrent use.
        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));
        close_client(client);

        // Multiple independent clients in parallel, each with its own dirs.
        let dirs2 = TempDirs::new("conc2");
        let dirs3 = TempDirs::new("conc3");
        let client_a = open_client(&dirs.config());
        let client_b = open_client(&dirs2.config());
        let client_c = open_client(&dirs3.config());
        let mut handles = Vec::new();
        for (name, c) in [("a", client_a), ("b", client_b), ("c", client_c)] {
            handles.push(thread::spawn(move || -> Vec<String> {
                let mut failures = Vec::new();
                let op = get_files_op(300, false);
                for iter in 0..10usize {
                    let res = call(c, &op);
                    if res.rc != 0 {
                        failures.push(format!(
                            "client {name} iter {iter}: rc={} json={}",
                            res.rc, res.json
                        ));
                        continue;
                    }
                    let v = parse(&res.json);
                    if v["results"]
                        .as_array()
                        .map(|a| a.len() != 300)
                        .unwrap_or(true)
                    {
                        failures.push(format!(
                            "client {name} iter {iter}: unexpected result count"
                        ));
                    }
                    let res = call(c, r#"{"op":"local_revision"}"#);
                    if res.rc != 0 || parse(&res.json)["revision"] != -1 {
                        failures.push(format!(
                            "client {name} iter {iter}: local_revision rc={} json={}",
                            res.rc, res.json
                        ));
                    }
                }
                failures
            }));
        }
        for handle in handles {
            let failures = handle.join().expect("multi-client worker panicked");
            assert!(failures.is_empty(), "{}", failures.join("\n"));
        }
        close_client(client_a);
        close_client(client_b);
        close_client(client_c);
        let _ = dirs2;
        let _ = dirs3;
    }
}

// ---------------------------------------------------------------------------
// 7. Cross-thread cancellation
// ---------------------------------------------------------------------------

#[test]
fn cross_thread_cancel_stops_in_flight_operations() {
    unsafe {
        let dirs = TempDirs::new("cancel");
        let client = open_client(&dirs.config());

        // Cancel an in-flight refresh_manifest (normally ~1s timeout) from
        // another thread after 100ms.
        let cancel = CancelPtr(nodestone_cancel_new());
        let c = client;
        let worker = thread::spawn(move || {
            call_with_cancel(c, r#"{"op":"refresh_manifest","args":{}}"#, cancel)
        });
        thread::sleep(Duration::from_millis(100));
        nodestone_cancel_cancel(cancel.0);
        let started = Instant::now();
        let res = worker.join().expect("refresh worker panicked");
        let v = expect_error(&res, 33, "Cancelled");
        assert_eq!(v["code_name"], "Cancelled");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "refresh_manifest did not stop promptly"
        );
        nodestone_cancel_free(cancel.0);

        // Client still usable after cancelling.
        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));

        // Cancel an in-flight multi-megabyte get_files batch (normally several
        // seconds) from another thread after 10ms.
        let big_op = get_files_op(30000, false);
        let cancel = CancelPtr(nodestone_cancel_new());
        let c = client;
        let worker = thread::spawn(move || {
            let started = Instant::now();
            let res = call_with_cancel(c, &big_op, cancel);
            (res, started.elapsed())
        });
        thread::sleep(Duration::from_millis(10));
        nodestone_cancel_cancel(cancel.0);
        let (res, elapsed) = worker.join().expect("batch worker panicked");
        let v = expect_error(&res, 33, "Cancelled");
        assert_eq!(v["code_name"], "Cancelled");
        assert!(
            elapsed < Duration::from_secs(10),
            "large batch took too long to cancel: {elapsed:?}"
        );
        nodestone_cancel_free(cancel.0);

        // A cancel handle created and cancelled on another thread works too.
        let cancel = CancelPtr(nodestone_cancel_new());
        let c = client;
        let worker = thread::spawn(move || {
            call_with_cancel(c, r#"{"op":"refresh_manifest","args":{}}"#, cancel)
        });
        let cancel2 = CancelPtr(cancel.0);
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(1));
            cancel_handle(cancel2);
        });
        canceller.join().expect("canceller panicked");
        let res = worker.join().expect("fetch worker panicked");
        // Whether the cancellation lands before or during the in-flight
        // refresh, the call must report Cancelled and never succeed or crash.
        expect_error(&res, 33, "Cancelled");
        nodestone_cancel_free(cancel.0);

        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));
        close_client(client);
    }
}

unsafe fn cancel_handle(cancel: CancelPtr) {
    nodestone_cancel_cancel(cancel.0);
}

// ---------------------------------------------------------------------------
// 8. Shutdown racing with in-flight calls (finite loop)
// ---------------------------------------------------------------------------

#[test]
fn shutdown_race_with_in_flight_calls_is_finite_and_safe() {
    unsafe {
        for round in 0..5 {
            let dirs = TempDirs::new(&format!("shut{round}"));
            let client = open_client(&dirs.config());
            let mut workers = Vec::new();
            for worker_idx in 0..4usize {
                let c = client;
                workers.push(thread::spawn(move || -> Vec<String> {
                    let mut failures = Vec::new();
                    for iter in 0..40usize {
                        let (op, is_revision) = if (worker_idx + iter) % 2 == 0 {
                            (r#"{"op":"local_revision"}"#.to_string(), true)
                        } else {
                            (
                                json!({"op":"get_files","args":{"inputs":[URL_A]}}).to_string(),
                                false,
                            )
                        };
                        let res = call(c, &op);
                        match res.rc {
                            0 => {
                                let v = parse(&res.json);
                                if is_revision && v["revision"] != -1 {
                                    failures.push(format!(
                                        "round {round} worker {worker_idx} iter {iter}: unexpected revision {v}"
                                    ));
                                }
                            }
                            2 => {
                                let v = parse(&res.json);
                                if v["code_name"] != "NotInitialised" {
                                    failures.push(format!(
                                        "round {round} worker {worker_idx} iter {iter}: rc=2 but {v}"
                                    ));
                                }
                            }
                            // shutdown cancels in-flight operations; the core
                            // reports those as Cancelled (33).
                            33 => {
                                let v = parse(&res.json);
                                if v["code_name"] != "Cancelled" {
                                    failures.push(format!(
                                        "round {round} worker {worker_idx} iter {iter}: rc=33 but {v}"
                                    ));
                                }
                            }
                            other => failures.push(format!(
                                "round {round} worker {worker_idx} iter {iter}: unexpected rc={other} json={}",
                                res.json
                            )),
                        }
                    }
                    failures
                }));
            }
            // Let workers get going, then shut the client down mid-flight.
            thread::sleep(Duration::from_millis(2));
            let res = call(client, r#"{"op":"shutdown","args":{}}"#);
            let _ = expect_ok(&res);
            for worker in workers {
                let failures = worker.join().expect("shutdown worker panicked");
                assert!(failures.is_empty(), "{}", failures.join("\n"));
            }
            // After shutdown settles, every call must report NotInitialised (2rc).
            let res = call(client, r#"{"op":"list_torrents"}"#);
            let v = expect_error(&res, 2, "NotInitialised");
            assert!(v["message"].as_str().unwrap().contains("shut down"));
            close_client(client);
        }
    }
}

// ---------------------------------------------------------------------------
// 9. Callback isolation, ordering and re-entrancy
// ---------------------------------------------------------------------------

#[test]
fn callbacks_are_isolated_and_terminal() {
    unsafe {
        let dirs = TempDirs::new("cb");
        let client = open_client(&dirs.config());

        // fetch_files with an empty batch: one terminal progress frame with
        // scope "batch", a deterministic final log line, and no callbacks
        // after the call returns.
        let mut cap = ProgressCapture::default();
        let res = call_with_callbacks(
            client,
            r#"{"op":"fetch_files","args":{"urls":[]}}"#,
            None,
            &mut cap,
        );
        let v = expect_ok(&res);
        assert_eq!(v["results"], json!([]));
        assert_eq!(cap.frames.len(), 1, "frames: {:?}", cap.frames);
        let frame = parse(&cap.frames[0]);
        assert_eq!(frame["scope"], "batch");
        assert_eq!(frame["terminal"], true);
        assert_eq!(frame["files_done"], 0);
        assert_eq!(frame["files_total"], 0);
        assert!(cap.reentrant_calls >= 1);
        assert!(cap.reentrant_ok, "re-entrant static calls failed");

        assert!(!cap.logs.is_empty(), "expected log events");
        let mut log_levels = Vec::new();
        for raw in &cap.logs {
            let event = parse(raw);
            assert!(event["level"].is_number(), "log level missing: {raw}");
            assert!(
                event["level_name"].is_string(),
                "log level_name missing: {raw}"
            );
            assert!(event["message"].is_string(), "log message missing: {raw}");
            log_levels.push(event["level"].as_i64().unwrap());
        }
        let last = parse(cap.logs.last().unwrap());
        assert_eq!(last["level"], 0);
        assert_eq!(last["level_name"], "info");
        assert_eq!(
            last["message"],
            "download batch finished: 0 file(s), 0 failure(s)"
        );
        let frames_after = cap.frames.len();
        let logs_after = cap.logs.len();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(cap.frames.len(), frames_after, "callback after return");
        assert_eq!(cap.logs.len(), logs_after, "callback after return");

        // download_files empty batch behaves the same way.
        let mut cap = ProgressCapture::default();
        let res = call_with_callbacks(
            client,
            r#"{"op":"download_files","args":{"requests":[]}}"#,
            None,
            &mut cap,
        );
        expect_ok(&res);
        assert_eq!(cap.frames.len(), 1);
        let frame = parse(&cap.frames[0]);
        assert_eq!(frame["scope"], "batch");
        assert_eq!(frame["terminal"], true);
        let last = parse(cap.logs.last().unwrap());
        assert_eq!(
            last["message"],
            "download batch finished: 0 file(s), 0 failure(s)"
        );

        // A failing progress-producing op still delivers its callback stream
        // before returning an error, and nothing afterwards.
        let mut cap = ProgressCapture::default();
        let res = call_with_callbacks(
            client,
            r#"{"op":"fetch_files","args":{"urls":["not-a-url"]}}"#,
            None,
            &mut cap,
        );
        expect_error(&res, 1, "InvalidArgument");
        assert!(!cap.frames.is_empty(), "expected a terminal frame");
        let terminal = parse(cap.frames.last().unwrap());
        assert_eq!(terminal["scope"], "batch");
        assert_eq!(terminal["terminal"], true);
        let frames_after = cap.frames.len();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(cap.frames.len(), frames_after, "callback after return");

        // Cancelling from inside a progress callback (what bindings do when a
        // listener aborts or throws) must not crash or corrupt the client.
        let cancel = CancelPtr(nodestone_cancel_new());
        let mut cap = ProgressCapture {
            cancel: cancel.0,
            ..ProgressCapture::default()
        };
        let res = call_with_callbacks(
            client,
            r#"{"op":"fetch_files","args":{"urls":[]}}"#,
            Some(cancel),
            &mut cap,
        );
        assert!(
            res.rc == 0 || res.rc == 33,
            "rc={} json={}",
            res.rc,
            res.json
        );
        assert!(cap.cancelled_in_callback, "callback did not cancel");
        assert_eq!(nodestone_cancel_is_cancelled(cancel.0), 1);
        nodestone_cancel_free(cancel.0);
        // Callback state stays per-call: this capture only saw its own frames.
        assert_eq!(cap.frames.len(), 1);
        assert_eq!(cap.reentrant_calls, 1);

        // set_options emits a log event and no progress frames.
        let mut cap = ProgressCapture::default();
        let res = call_with_callbacks(
            client,
            r#"{"op":"set_options","args":{"max_web_seed_connections":3}}"#,
            None,
            &mut cap,
        );
        expect_ok(&res);
        assert!(
            cap.frames.is_empty(),
            "unexpected progress frames: {:?}",
            cap.frames
        );
        let messages: Vec<String> = cap
            .logs
            .iter()
            .map(|raw| {
                parse(raw)["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert!(
            messages.iter().any(|m| m.contains("options applied")),
            "expected options-applied log, got {messages:?}"
        );

        // Callbacks receive valid JSON even for an operation that produces no
        // progress (log-free op): no stale frames are delivered.
        let mut cap = ProgressCapture::default();
        let res = call_with_callbacks(client, r#"{"op":"local_revision"}"#, None, &mut cap);
        let v = expect_ok(&res);
        assert_eq!(v["revision"], -1);
        assert!(cap.frames.is_empty());
        assert!(cap.logs.is_empty());

        let v = expect_ok(&call(client, r#"{"op":"list_torrents"}"#));
        assert_eq!(v["torrents"], json!([]));
        close_client(client);
    }
}
