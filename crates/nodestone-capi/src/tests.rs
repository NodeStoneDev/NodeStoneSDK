use super::*;

use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::Duration;

use serde_json::{json, Value};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let serial = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "nodestone-capi-{}-{}-{}",
            std::process::id(),
            tag,
            serial
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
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

fn config_json(temp: &TempDir, options: Option<Value>) -> String {
    let mut config = json!({
        "cache_dir": temp.path().join("cache").to_string_lossy(),
        "download_dir": temp.path().join("downloads").to_string_lossy(),
        "providers": [{
            "namespace": "fixture",
            "urls": ["http://127.0.0.1:1/manifest.json"],
            "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"],
        }],
    });
    if let Some(options) = options {
        config
            .as_object_mut()
            .expect("config object")
            .insert("options".to_string(), options);
    }
    config.to_string()
}

unsafe fn take_output(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "expected non-NULL output string");
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("output must be UTF-8")
        .to_owned();
    unsafe {
        nodestone_string_free(ptr);
    }
    text
}

unsafe fn open_client(temp: &TempDir) -> *mut nodestone_client {
    unsafe {
        open_client_with(&config_json(
            temp,
            Some(json!({
                "manifest_ttl_seconds": -1,
                "fail_fast": false,
            })),
        ))
    }
}

unsafe fn open_client_with(config: &str) -> *mut nodestone_client {
    let config = CString::new(config).expect("config CString");
    let mut error_json: *mut c_char = 1 as *mut c_char; // sentinel: success must clear it
    let client = unsafe { nodestone_client_open(config.as_ptr(), &mut error_json) };
    if client.is_null() {
        let message = if error_json.is_null() {
            "NULL".to_string()
        } else {
            unsafe { take_output(error_json) }
        };
        panic!("open failed: {message}");
    }
    assert!(
        error_json.is_null(),
        "successful open must set error_json to NULL"
    );
    client
}

unsafe fn call_op(
    client: *mut nodestone_client,
    op_json: &str,
    progress: ProgressCallback,
    user: *mut c_void,
    cancel: *mut nodestone_cancel,
) -> (i32, Value) {
    let op = CString::new(op_json).expect("op CString");
    let mut out: *mut c_char = ptr::null_mut();
    let rc = unsafe {
        nodestone_client_call(client, op.as_ptr(), progress, None, user, cancel, &mut out)
    };
    assert!(!out.is_null(), "out_json must always be populated");
    let text = unsafe { take_output(out) };
    let value: Value = serde_json::from_str(&text).expect("output must be JSON");
    (rc, value)
}

fn assert_error_shape(value: &Value, expected_rc: i32) {
    let object = value.as_object().expect("error must be a JSON object");
    assert_eq!(
        object.get("code").and_then(Value::as_i64),
        Some(expected_rc as i64)
    );
    assert!(object
        .get("code_name")
        .and_then(Value::as_str)
        .is_some_and(|name| !name.is_empty()));
    assert!(object
        .get("message")
        .and_then(Value::as_str)
        .is_some_and(|message| !message.is_empty()));
    assert!(object.get("phase").and_then(Value::as_str).is_some());
    assert!(object.contains_key("orig_url"));
    assert!(object.contains_key("nsfid"));
    assert!(object.get("retryable").and_then(Value::as_bool).is_some());
    assert!(object
        .get("local_revision")
        .and_then(Value::as_i64)
        .is_some());
}

fn progress_keys_present(value: &Value) {
    let object = value.as_object().expect("progress must be an object");
    for key in [
        "files_done",
        "files_total",
        "bytes_done",
        "bytes_total",
        "rate",
        "upload_rate",
        "download_rate",
        "num_peers",
        "num_seeds",
        "torrent_count",
        "total_upload",
        "total_download",
        "scope",
        "item_index",
        "current_nsfid",
        "terminal",
    ] {
        assert!(object.contains_key(key), "progress missing field {key}");
    }
    assert!(object.get("terminal").and_then(Value::as_bool).is_some());
    assert!(object.get("scope").and_then(Value::as_str).is_some());
    assert!(
        object.get("current_nsfid").is_some_and(Value::is_null)
            || object["current_nsfid"].is_string()
    );
}

#[derive(Debug)]
struct Collector {
    events: Vec<Value>,
    threads: Vec<ThreadId>,
    cancel: *mut nodestone_cancel,
    cancel_on_first: bool,
}

impl Collector {
    fn new(cancel: *mut nodestone_cancel, cancel_on_first: bool) -> Self {
        Collector {
            events: Vec::new(),
            threads: Vec::new(),
            cancel,
            cancel_on_first,
        }
    }
}

extern "C" fn collect_progress(user: *mut c_void, progress_json: *const c_char) {
    if user.is_null() || progress_json.is_null() {
        return;
    }
    let collector = unsafe { &mut *(user as *mut Collector) };
    let parsed = unsafe { CStr::from_ptr(progress_json) }
        .to_str()
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or(Value::Null);
    collector.events.push(parsed);
    collector.threads.push(std::thread::current().id());
    if collector.cancel_on_first && collector.events.len() == 1 && !collector.cancel.is_null() {
        unsafe {
            nodestone_cancel_cancel(collector.cancel);
        }
    }
}

#[derive(Debug, Default)]
struct LogCollector {
    events: Vec<Value>,
    threads: Vec<ThreadId>,
}

extern "C" fn collect_log(user: *mut c_void, log_json: *const c_char) {
    if user.is_null() || log_json.is_null() {
        return;
    }
    let collector = unsafe { &mut *(user as *mut LogCollector) };
    let parsed = unsafe { CStr::from_ptr(log_json) }
        .to_str()
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or(Value::Null);
    collector.events.push(parsed);
    collector.threads.push(std::thread::current().id());
}

#[test]
fn abi_and_version_strings() {
    assert_eq!(nodestone_abi_version(), 0);
    let version = unsafe { CStr::from_ptr(nodestone_version()) }
        .to_str()
        .expect("SDK version is UTF-8");
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let libtorrent = unsafe { CStr::from_ptr(nodestone_libtorrent_version()) }
        .to_str()
        .expect("libtorrent version is UTF-8");
    assert_eq!(libtorrent, nodestone_core::libtorrent_version());
    assert!(!libtorrent.is_empty());
    assert_ne!(libtorrent, "unknown");
    assert_eq!(
        unsafe { CStr::from_ptr(nodestone_error_code_name(33)) }
            .to_str()
            .unwrap(),
        "Cancelled"
    );
    assert_eq!(
        unsafe { CStr::from_ptr(nodestone_error_code_name(45)) }
            .to_str()
            .unwrap(),
        "DiskFull"
    );
    assert_eq!(
        unsafe { CStr::from_ptr(nodestone_error_code_name(123456)) }
            .to_str()
            .unwrap(),
        "Unknown"
    );
}

#[test]
fn diagnostics_reports_options_providers_and_manifest_fields() {
    let temp = TempDir::new("diagnostics");
    let client = unsafe { open_client(&temp) };
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"diagnostics","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    let diagnostics = &value["diagnostics"];
    assert!(diagnostics["sdk_version"].is_string());
    assert!(diagnostics["libtorrent_version"].is_string());
    assert_eq!(diagnostics["proxy_mode"], "auto");
    assert_eq!(diagnostics["source_filter"], "both");
    assert_eq!(diagnostics["max_web_seed_connections"], 32);
    assert_eq!(diagnostics["stall_timeout_seconds"], 30);
    assert_eq!(diagnostics["max_parallel_torrents"], 8);
    assert!(diagnostics["seed_on_metered"].is_boolean());
    assert!(diagnostics["upload_while_downloading"].is_boolean());
    assert!(diagnostics["detect_network_cost"].is_boolean());
    assert!(diagnostics["manifest_generated_by"].is_string());
    assert!(diagnostics["manifest_generate_date"].is_string());
    assert!(diagnostics["manifest_nsci"].is_string());
    assert!(diagnostics["providers"].is_array());
    assert_eq!(diagnostics["providers"].as_array().unwrap().len(), 1);
    assert!(diagnostics["torrents"].is_array());
    assert!(diagnostics["direct_files"].is_array());
    assert!(diagnostics["entries"].is_i64());
    assert!(diagnostics["uploaded_today"].is_i64());
    assert!(diagnostics["rate_limit"].is_i64());
    assert!(diagnostics["daily_limit"].is_i64());
    assert!(diagnostics["shut_down"].is_boolean());
    unsafe { nodestone_client_close(client) };

    let identified = TempDir::new("diagnostics-client-id");
    let client = unsafe {
        open_client_with(&config_json(
            &identified,
            Some(json!({"client_id": "custom-client/1.2"})),
        ))
    };
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"diagnostics","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value["diagnostics"]["sdk_version"], "custom-client/1.2");
    unsafe { nodestone_client_close(client) };
}

#[test]
fn open_basic_operations_and_structured_errors() {
    let temp = TempDir::new("basic");
    let client = unsafe { open_client(&temp) };
    assert!(!client.is_null());

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"list_torrents","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({"torrents": []}));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"local_revision","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({"revision": -1}));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"provider_count","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({"count": 1}));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"uploaded_today","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({"bytes": 0}));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"cache_size","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert!(value.get("bytes").and_then(Value::as_u64).is_some());

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"seed_status","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({"seeds": []}));

    // Manifest refresh against the unreachable fixture provider is a
    // structured error.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"refresh_manifest","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    assert_eq!(value["code_name"], json!("SourceUnreachable"));

    // Options round-trip through JSON and patches only touch named fields.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"options_json","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "options_json failed: {value}");
    assert_eq!(value["options"]["manifest_ttl_seconds"], json!(-1));
    assert_eq!(value["options"]["enable_dht"], json!(true));
    assert_eq!(value["options"]["source_filter"], json!(1));
    assert_eq!(value["options"]["metadata_verification"], json!(4));
    assert_eq!(value["options"]["max_web_seed_connections"], json!(32));
    assert!(value["options"]["user_agent"]
        .as_str()
        .is_some_and(|agent| agent.starts_with("NodestoneSDK/")));
    assert_eq!(value["options"]["proxy"]["mode"], json!("auto"));
    assert_eq!(
        value["options"]["tls"]["extra_root_certificates"],
        json!([])
    );

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_options","args":{"enable_dht":false,"source_filter":2,"metadata_verification":2,"max_parallel_torrents":4,"stall_timeout_seconds":-1}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "set_options failed: {value}");
    assert_eq!(value, json!({}));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"options_json","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "options_json failed: {value}");
    assert_eq!(value["options"]["enable_dht"], json!(false));
    assert_eq!(value["options"]["source_filter"], json!(2));
    assert_eq!(value["options"]["metadata_verification"], json!(2));
    assert_eq!(value["options"]["max_parallel_torrents"], json!(4));
    assert_eq!(value["options"]["stall_timeout_seconds"], json!(-1));
    assert_eq!(value["options"]["manifest_ttl_seconds"], json!(-1));

    // C ABI zero means core default for the three numeric tuning knobs, while
    // negative stall/parallel retain their disable/unlimited meaning.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_options","args":{"max_web_seed_connections":0,"stall_timeout_seconds":0,"max_parallel_torrents":0}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "zero-default set_options failed: {value}");
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"options_json","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "options_json failed: {value}");
    assert_eq!(value["options"]["max_web_seed_connections"], json!(32));
    assert_eq!(value["options"]["stall_timeout_seconds"], json!(30));
    assert_eq!(value["options"]["max_parallel_torrents"], json!(8));
    assert_eq!(value["options"]["enable_dht"], json!(false));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_options","args":{"stall_timeout_seconds":-2,"max_parallel_torrents":-3}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "negative tuning set_options failed: {value}");
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"options_json","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "options_json failed: {value}");
    assert_eq!(value["options"]["stall_timeout_seconds"], json!(-2));
    assert_eq!(value["options"]["max_parallel_torrents"], json!(-1));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_options","args":{"max_web_seed_connections":-1}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(1));
    assert_eq!(value["phase"], json!("parse"));

    // Unknown fields fail.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_options","args":{"bogus_option":1}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(1));

    // Unknown operations are structured errors too.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"definitely_not_an_operation","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(1));

    // Upload limits validate and succeed.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_upload_limits","args":{"rate_limit":-1,"daily_limit":0}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(1));
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_upload_limits","args":{"rate_limit":100,"daily_limit":200}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({}));

    // Provider registry operations do not touch the network when only a
    // provider declaration with no cached manifest is added.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"add_provider","args":{"namespace":"test","urls":["https://example.invalid/manifest.json"],"keys":["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({}));
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"provider_count","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({"count": 2}));
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"provider_at","args":{"index":1}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value["provider"]["namespace"], json!("test"));
    assert_eq!(
        value["provider"]["urls"],
        json!(["https://example.invalid/manifest.json"])
    );
    assert_eq!(
        value["provider"]["keys"],
        json!(["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"])
    );
    assert_eq!(value["provider"]["allow_legacy_signatures"], json!(false));
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"provider_revision","args":{"namespace":"test"}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert!(value.get("revision").and_then(Value::as_i64).is_some());
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"provider_at","args":{"index":99}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"add_provider","args":{"namespace":"test","urls":["https://example.invalid/2"],"keys":["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);

    // Empty batch requests succeed with an empty ordered results list.
    for op in [
        r#"{"op":"download_files","args":{"requests":[]}}"#,
        r#"{"op":"download_files","args":{"requests":[],"version_metadata_ids":["1.21.4"]}}"#,
        r#"{"op":"fetch_files","args":{"urls":[]}}"#,
        r#"{"op":"fetch_files","args":{"urls":[],"version_metadata_ids":["1.21.4"]}}"#,
        r#"{"op":"get_files","args":{"inputs":[]}}"#,
    ] {
        let (rc, value) = unsafe { call_op(client, op, None, ptr::null_mut(), ptr::null_mut()) };
        assert_eq!(rc, 0, "op {op}: {value}");
        assert_eq!(
            value,
            json!({
                "results": [],
                "files_verified": 0,
                "files_unverifiable": 0,
            })
        );
    }

    // Invalid requests become structured single-file errors where the core
    // returns a failure item instead of a top-level error.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"get_file","args":{"nsfid_or_url":""}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(1));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"fetch_files","args":{"urls":[""]}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value["results"][0]["ok"], json!(false));
    assert_eq!(value["results"][0]["code"], json!(1));

    // Pre-release core operations return explicit structured errors.
    for (op, expected_code) in [
        (r#"{"op":"get_torrent","args":{"torrenthash":"abc"}}"#, 1),
        (r#"{"op":"get_torrent_for_url","args":{"orig_url":""}}"#, 1),
        (r#"{"op":"seed_torrent","args":{"path":"C:/missing"}}"#, 30),
        (r#"{"op":"service_seed","args":{"torrenthash":"abc"}}"#, 30),
        (r#"{"op":"seed_state","args":{"torrenthash":"abc"}}"#, 30),
        (r#"{"op":"pause_seed","args":{"torrenthash":"abc"}}"#, 30),
        (r#"{"op":"resume_seed","args":{"torrenthash":"abc"}}"#, 30),
        (r#"{"op":"stop_seed","args":{"torrenthash":"abc"}}"#, 30),
    ] {
        let (rc, value) = unsafe { call_op(client, op, None, ptr::null_mut(), ptr::null_mut()) };
        assert_ne!(rc, 0, "op {op}");
        assert_error_shape(&value, rc);
        assert_eq!(value["code"], json!(expected_code), "op {op}");
    }

    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn download_files_reports_ordered_results_and_terminal_progress() {
    let temp = TempDir::new("batch");
    let client = unsafe { open_client(&temp) };
    let calling_thread = std::thread::current().id();
    let mut collector = Collector::new(ptr::null_mut(), false);

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"download_files","args":{"requests":[{"nsfid_or_url":""},{"nsfid_or_url":"ftp://example.com/a"}]}}"#,
            Some(collect_progress),
            (&mut collector as *mut Collector).cast(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    let results = value["results"].as_array().expect("results array");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["ok"], json!(false));
    assert_eq!(results[0]["input"], json!(""));
    assert_eq!(results[0]["code"], json!(1));
    assert_eq!(results[0]["code_name"], json!("InvalidArgument"));
    assert_eq!(results[1]["ok"], json!(false));
    assert_eq!(results[1]["input"], json!("ftp://example.com/a"));
    assert_eq!(results[1]["code"], json!(1));
    assert_eq!(results[1]["code_name"], json!("InvalidArgument"));
    assert_ne!(results[0]["message"], results[1]["message"]);

    assert_eq!(collector.events.len(), 3);
    for event in &collector.events {
        progress_keys_present(event);
    }
    assert_eq!(collector.events[0]["scope"], json!("file"));
    assert_eq!(collector.events[0]["item_index"], json!(0));
    assert_eq!(collector.events[0]["terminal"], json!(false));
    assert_eq!(collector.events[1]["scope"], json!("file"));
    assert_eq!(collector.events[1]["item_index"], json!(1));
    assert_eq!(collector.events[1]["terminal"], json!(false));
    assert_eq!(collector.events[2]["scope"], json!("batch"));
    assert_eq!(collector.events[2]["item_index"], Value::Null);
    assert_eq!(collector.events[2]["current_nsfid"], Value::Null);
    assert_eq!(collector.events[2]["terminal"], json!(true));
    assert_eq!(collector.events[2]["files_done"], json!(2));
    assert_eq!(collector.events[2]["files_total"], json!(2));
    let terminals = collector
        .events
        .iter()
        .filter(|event| event["terminal"] == json!(true))
        .count();
    assert_eq!(terminals, 1);
    assert!(collector
        .threads
        .iter()
        .all(|thread| *thread == calling_thread));

    // No callback may run after nodestone_client_call has returned.
    let event_count = collector.events.len();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(collector.events.len(), event_count);

    // fetch_files and get_files preserve the same result shape.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"fetch_files","args":{"urls":["ftp://example.com/a"]}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value["results"][0]["ok"], json!(false));
    assert_eq!(value["results"][0]["input"], json!("ftp://example.com/a"));
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"get_files","args":{"inputs":["ftp://example.com/a"]}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value["results"][0]["ok"], json!(false));
    assert_eq!(value["results"][0]["input"], json!("ftp://example.com/a"));

    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn cancellation_handle_precheck_and_callback_cancellation() {
    let temp = TempDir::new("cancel");
    let client = unsafe { open_client(&temp) };

    let cancel = nodestone_cancel_new();
    assert!(!cancel.is_null());
    assert_eq!(unsafe { nodestone_cancel_is_cancelled(cancel) }, 0);
    unsafe {
        nodestone_cancel_cancel(cancel);
    }
    assert_eq!(unsafe { nodestone_cancel_is_cancelled(cancel) }, 1);

    // A pre-cancelled handle is rejected before any of these operations run.
    for op in [
        r#"{"op":"list_torrents","args":{}}"#,
        r#"{"op":"get_torrent","args":{"torrenthash":"abc"}}"#,
        r#"{"op":"get_torrent","args":{"torrenthash":"abc","target_path":"C:/target"}}"#,
        r#"{"op":"get_torrent_for_url","args":{"orig_url":"https://example.com/a"}}"#,
    ] {
        let (rc, value) = unsafe { call_op(client, op, None, ptr::null_mut(), cancel) };
        assert_eq!(rc, 33, "op {op}");
        assert_error_shape(&value, rc);
        assert_eq!(value["code"], json!(33), "op {op}");
        assert_eq!(value["code_name"], json!("Cancelled"), "op {op}");
    }

    // Cancellation from inside the first progress callback stops the batch;
    // the emitter still supplies exactly one terminal frame.
    let cancel2 = nodestone_cancel_new();
    let mut collector = Collector::new(cancel2, true);
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"download_files","args":{"requests":[{"nsfid_or_url":""},{"nsfid_or_url":""}]}}"#,
            Some(collect_progress),
            (&mut collector as *mut Collector).cast(),
            cancel2,
        )
    };
    assert_eq!(rc, 33);
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(33));
    assert_eq!(collector.events.len(), 2);
    progress_keys_present(&collector.events[0]);
    progress_keys_present(&collector.events[1]);
    assert_eq!(collector.events[0]["terminal"], json!(false));
    assert_eq!(collector.events[1]["terminal"], json!(true));
    assert_eq!(collector.events[1]["scope"], json!("batch"));
    assert_eq!(
        collector
            .events
            .iter()
            .filter(|event| event["terminal"] == json!(true))
            .count(),
        1
    );

    // NULL handles are treated as unusable/absent without crashing.
    unsafe {
        nodestone_cancel_cancel(ptr::null_mut());
        nodestone_cancel_free(ptr::null_mut());
        nodestone_cancel_free(cancel);
        nodestone_cancel_free(cancel2);
    }
    assert_eq!(unsafe { nodestone_cancel_is_cancelled(ptr::null_mut()) }, 1);

    unsafe {
        nodestone_client_close(client);
    }
}

#[derive(Debug)]
struct CloseCollector {
    client: *mut nodestone_client,
    events: Vec<Value>,
}

extern "C" fn collect_and_close(user: *mut c_void, progress_json: *const c_char) {
    if user.is_null() || progress_json.is_null() {
        return;
    }
    let collector = unsafe { &mut *(user as *mut CloseCollector) };
    let parsed = unsafe { CStr::from_ptr(progress_json) }
        .to_str()
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .unwrap_or(Value::Null);
    collector.events.push(parsed);
    let client = std::mem::replace(&mut collector.client, ptr::null_mut());
    if !client.is_null() {
        unsafe {
            nodestone_client_close(client);
        }
    }
}

#[test]
fn error_terminal_progress_and_close_inside_callback() {
    let temp = TempDir::new("close-callback");
    let client = unsafe { open_client(&temp) };
    let mut collector = CloseCollector {
        client,
        events: Vec::new(),
    };
    // service_seed fails in this pre-release core, yet the progress emitter
    // still delivers a synthetic terminal Seed frame; the callback closes the
    // C handle while the call is in flight.
    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"service_seed","args":{"torrenthash":"abc"}}"#,
            Some(collect_and_close),
            (&mut collector as *mut CloseCollector).cast(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 30);
    assert_error_shape(&value, rc);
    assert_eq!(value["code_name"], json!("TorrentUnavailable"));
    assert!(collector.client.is_null());
    assert_eq!(collector.events.len(), 1);
    progress_keys_present(&collector.events[0]);
    assert_eq!(collector.events[0]["scope"], json!("seed"));
    assert_eq!(collector.events[0]["terminal"], json!(true));
    // The client was already closed by the callback; closing again would be
    // a double free and is intentionally not done here.
}

#[test]
fn null_invalid_utf8_malformed_json_and_huge_input_are_handled() {
    let temp = TempDir::new("invalid");

    // Invalid open calls return NULL and a caller-owned error JSON string.
    let mut err: *mut c_char = ptr::null_mut();
    assert!(unsafe { nodestone_client_open(ptr::null(), &mut err) }.is_null());
    let text = unsafe { take_output(err) };
    let mut value: Value = serde_json::from_str(&text).expect("open error JSON");
    assert_error_shape(&value, 1);
    assert!(value["message"]
        .as_str()
        .expect("message")
        .contains("config_json"));

    let bad_utf8 = [0xffu8, 0u8];
    let mut err = ptr::null_mut();
    assert!(unsafe { nodestone_client_open(bad_utf8.as_ptr().cast(), &mut err) }.is_null());
    value = serde_json::from_str(&unsafe { take_output(err) }).expect("open error JSON");
    assert_error_shape(&value, 1);
    assert!(value["message"]
        .as_str()
        .expect("message")
        .contains("UTF-8"));

    let empty = CString::new("").expect("empty CString");
    let mut err = ptr::null_mut();
    assert!(unsafe { nodestone_client_open(empty.as_ptr(), &mut err) }.is_null());
    value = serde_json::from_str(&unsafe { take_output(err) }).expect("open error JSON");
    assert_error_shape(&value, 1);

    for bad_config in [
        "{".to_string(),
        "[]".to_string(),
        json!({
            "cache_dir": temp.path().join("c").to_string_lossy(),
            "download_dir": temp.path().join("d").to_string_lossy(),
            "bogus": 1
        })
        .to_string(),
        json!({
            "download_dir": temp.path().join("d").to_string_lossy()
        })
        .to_string(),
        config_json(&temp, Some(json!({"max_web_seed_connections": -1}))),
        config_json(&temp, Some(json!({"upload_limits": {"rate_limit": -1}}))),
        config_json(&temp, Some(json!({"source_filter": "nonsense"}))),
        json!({
            "cache_dir": temp.path().join("c").to_string_lossy(),
            "download_dir": temp.path().join("d").to_string_lossy(),
            "providers": []
        })
        .to_string(),
        json!({
            "cache_dir": temp.path().join("c").to_string_lossy(),
            "download_dir": temp.path().join("d").to_string_lossy(),
            "providers": [
                {"namespace": "dup", "urls": ["https://example.invalid/a"], "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]},
                {"namespace": "dup", "urls": ["https://example.invalid/b"], "keys": ["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"]}
            ]
        })
        .to_string(),
    ] {
        let bad = CString::new(bad_config.clone()).expect("bad config CString");
        let mut err = ptr::null_mut();
        assert!(
            unsafe { nodestone_client_open(bad.as_ptr(), &mut err) }.is_null(),
            "config should be rejected: {bad_config}"
        );
        let text = unsafe { take_output(err) };
        let value: Value = serde_json::from_str(&text).expect("open error JSON");
        assert_error_shape(&value, 1);
    }

    // A valid config without an options object and with explicit options both open.
    let minimal = CString::new(config_json(&temp, None)).expect("minimal config");
    let minimal_client = unsafe { nodestone_client_open(minimal.as_ptr(), ptr::null_mut()) };
    assert!(!minimal_client.is_null());
    unsafe { nodestone_client_close(minimal_client) };
    let explicit = CString::new(config_json(
        &temp,
        Some(json!({
            "enable_dht": false,
            "enable_lsd": false,
            "source_filter": "mirror",
            "max_web_seed_connections": 4,
            "upload_limits": {"rate_limit": 10, "daily_limit": 20}
        })),
    ))
    .expect("explicit config");
    let explicit_client = unsafe { nodestone_client_open(explicit.as_ptr(), ptr::null_mut()) };
    assert!(!explicit_client.is_null());
    unsafe { nodestone_client_close(explicit_client) };

    // NULL error_json is accepted when the caller does not want error details.
    assert!(unsafe { nodestone_client_open(ptr::null(), ptr::null_mut()) }.is_null());
    unsafe { nodestone_client_close(ptr::null_mut()) };
    unsafe { nodestone_string_free(ptr::null_mut()) };

    let client = unsafe { open_client(&temp) };
    let list = CString::new(r#"{"op":"list_torrents"}"#).expect("op");

    // NULL out_json is rejected without dereferencing it.
    let rc = unsafe {
        nodestone_client_call(
            client,
            list.as_ptr(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 1);

    // NULL client yields NotInitialised (2), with structured output.
    let (rc, value) = unsafe {
        call_op(
            ptr::null_mut(),
            r#"{"op":"list_torrents"}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 2);
    assert_error_shape(&value, rc);
    assert_eq!(value["code_name"], json!("NotInitialised"));

    // NULL, empty, invalid UTF-8 and malformed operation strings.
    for bad_op in [
        None,
        Some(CString::new("").expect("empty op")),
        Some(CString::new("[").expect("malformed op")),
        Some(CString::new("[]").expect("array op")),
    ] {
        let mut out: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            nodestone_client_call(
                client,
                bad_op.as_ref().map_or(ptr::null(), |op| op.as_ptr()),
                None,
                None,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut out,
            )
        };
        assert_ne!(rc, 0);
        let text = unsafe { take_output(out) };
        let value: Value = serde_json::from_str(&text).expect("error JSON");
        assert_error_shape(&value, rc);
        assert_eq!(value["code"], json!(1));
    }
    let mut out: *mut c_char = ptr::null_mut();
    let bad_utf8 = [0xffu8, 0u8];
    let rc = unsafe {
        nodestone_client_call(
            client,
            bad_utf8.as_ptr().cast(),
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
        )
    };
    assert_ne!(rc, 0);
    let value: Value = serde_json::from_str(&unsafe { take_output(out) }).expect("error JSON");
    assert_error_shape(&value, rc);
    assert!(value["message"]
        .as_str()
        .expect("message")
        .contains("UTF-8"));

    // Early validation failures still deliver exactly one terminal frame to a
    // caller-supplied progress callback.
    let malformed = CString::new("[").expect("malformed op");
    let mut collector = Collector::new(ptr::null_mut(), false);
    let mut out: *mut c_char = ptr::null_mut();
    let rc = unsafe {
        nodestone_client_call(
            client,
            malformed.as_ptr(),
            Some(collect_progress),
            None,
            (&mut collector as *mut Collector).cast(),
            ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(rc, 1);
    let _ = unsafe { take_output(out) };
    assert_eq!(collector.events.len(), 1);
    assert_eq!(collector.events[0]["terminal"], json!(true));
    assert_eq!(collector.events[0]["scope"], json!("batch"));

    let download_op = CString::new(r#"{"op":"download_files","args":{}}"#).expect("download op");
    let mut collector = Collector::new(ptr::null_mut(), false);
    let mut out: *mut c_char = ptr::null_mut();
    let rc = unsafe {
        nodestone_client_call(
            ptr::null_mut(),
            download_op.as_ptr(),
            Some(collect_progress),
            None,
            (&mut collector as *mut Collector).cast(),
            ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(rc, 2);
    let _ = unsafe { take_output(out) };
    assert_eq!(collector.events.len(), 1);
    assert_eq!(collector.events[0]["terminal"], json!(true));

    // Operation JSON validation covers schema version, unknown fields,
    // argument types, unknown args fields, and oversized operations.
    let too_long_op = format!(r#"{{"op":"{}"}}"#, "x".repeat(129));
    for (bad_call, needle) in [
        (
            r#"{"op":"list_torrents","bogus":1}"#.to_string(),
            "invalid operation JSON",
        ),
        (
            r#"{"op":"list_torrents","schema_version":2}"#.to_string(),
            "schema_version",
        ),
        (
            r#"{"op":"provider_at","args":{"index":"zero"}}"#.to_string(),
            "invalid arguments",
        ),
        (
            r#"{"op":"list_torrents","args":{"bogus":1}}"#.to_string(),
            "invalid arguments",
        ),
        (too_long_op, "exceeds 128 bytes"),
    ] {
        let (rc, value) =
            unsafe { call_op(client, &bad_call, None, ptr::null_mut(), ptr::null_mut()) };
        assert_ne!(rc, 0, "op should be rejected: {bad_call}");
        assert_error_shape(&value, rc);
        assert_eq!(value["code"], json!(1));
        assert!(
            value["message"].as_str().expect("message").contains(needle),
            "message {:?} missing {needle}",
            value["message"]
        );
    }

    // Explicit schema_version 1, omitted args and null args are accepted.
    for accepted in [
        r#"{"op":"list_torrents","schema_version":1}"#,
        r#"{"op":"list_torrents","args":null}"#,
    ] {
        let (rc, value) =
            unsafe { call_op(client, accepted, None, ptr::null_mut(), ptr::null_mut()) };
        assert_eq!(rc, 0, "op should be accepted: {accepted}");
        assert_eq!(value, json!({"torrents": []}));
    }

    // Oversized input is rejected before JSON parsing.
    let mut huge = vec![b'a'; wire::MAX_JSON_BYTES + 1];
    huge.push(0);
    let huge_ptr = huge.as_ptr().cast::<c_char>();
    let mut out: *mut c_char = ptr::null_mut();
    let rc = unsafe {
        nodestone_client_call(
            client,
            huge_ptr,
            None,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
        )
    };
    assert_ne!(rc, 0);
    let value: Value = serde_json::from_str(&unsafe { take_output(out) }).expect("error JSON");
    assert_error_shape(&value, rc);
    assert_eq!(value["code"], json!(1));
    assert!(value["message"]
        .as_str()
        .expect("message")
        .contains("exceeds"));

    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn shared_client_handle_supports_concurrent_calls() {
    let temp = TempDir::new("threads");
    let client = unsafe { open_client(&temp) };
    let address = client as usize;
    let op = Arc::new(CString::new(r#"{"op":"list_torrents","args":{}}"#).expect("op CString"));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let op = Arc::clone(&op);
        handles.push(std::thread::spawn(move || {
            let handle = address as *mut nodestone_client;
            for _ in 0..25 {
                let mut out: *mut c_char = ptr::null_mut();
                let rc = unsafe {
                    nodestone_client_call(
                        handle,
                        op.as_ptr(),
                        None,
                        None,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut out,
                    )
                };
                assert_eq!(rc, 0);
                let text = unsafe { take_output(out) };
                let value: Value = serde_json::from_str(&text).expect("result JSON");
                assert_eq!(value, json!({"torrents": []}));
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread");
    }
    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn seed_version_operation_is_wired_and_validates_its_input() {
    let temp = TempDir::new("seed-version");
    let client = unsafe { open_client(&temp) };

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"seed_version","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_eq!(value["code"], json!(1));
    assert_error_shape(&value, rc);

    let missing = temp.path().join("missing-version.json");
    let op = json!({
        "op": "seed_version",
        "args": {
            "version_json": missing.to_string_lossy(),
            "fetch_missing_metadata": false
        }
    })
    .to_string();
    let (rc, value) = unsafe { call_op(client, &op, None, ptr::null_mut(), ptr::null_mut()) };
    assert_ne!(rc, 0);
    assert_eq!(value["code"], json!(1));
    assert_error_shape(&value, rc);
    assert!(value["message"]
        .as_str()
        .expect("message")
        .contains("version document not found"));

    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn upload_policy_and_network_cost_operations_are_wired() {
    let temp = TempDir::new("policy");
    let client = unsafe { open_client(&temp) };

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"upload_policy","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(
        value["upload_policy"],
        json!({
            "seed_on_metered": false,
            "upload_while_downloading": true,
            "detect_network_cost": true
        })
    );

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_upload_policy","args":{"seed_on_metered":true,"upload_while_downloading":false,"detect_network_cost":false}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value, json!({}));
    let (_, value) = unsafe {
        call_op(
            client,
            r#"{"op":"upload_policy","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(value["upload_policy"]["seed_on_metered"], json!(true));
    assert_eq!(
        value["upload_policy"]["upload_while_downloading"],
        json!(false)
    );
    assert_eq!(value["upload_policy"]["detect_network_cost"], json!(false));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"network_cost","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(value["network_cost"], json!("unknown"));

    let (rc, _) = unsafe {
        call_op(
            client,
            r#"{"op":"set_network_cost","args":{"network_cost":"metered"}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    let (_, value) = unsafe {
        call_op(
            client,
            r#"{"op":"network_cost","args":{}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_eq!(value["network_cost"], json!("metered"));

    let (rc, value) = unsafe {
        call_op(
            client,
            r#"{"op":"set_network_cost","args":{"network_cost":"nonsense"}}"#,
            None,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(rc, 0);
    assert_eq!(value["code"], json!(1));
    assert_error_shape(&value, rc);

    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn log_callback_receives_synchronous_events_and_nothing_after_return() {
    let temp = TempDir::new("logs");
    let client = unsafe { open_client(&temp) };
    let calling_thread = std::thread::current().id();
    let mut logs = LogCollector::default();
    let op = CString::new(r#"{"op":"download_files","args":{"requests":[{"nsfid_or_url":""}]}}"#)
        .expect("op CString");
    let mut out: *mut c_char = ptr::null_mut();

    let rc = unsafe {
        nodestone_client_call(
            client,
            op.as_ptr(),
            None,
            Some(collect_log),
            (&mut logs as *mut LogCollector).cast(),
            ptr::null_mut(),
            &mut out,
        )
    };
    assert_eq!(rc, 0);
    let text = unsafe { take_output(out) };
    let _: Value = serde_json::from_str(&text).expect("result JSON");

    assert!(!logs.events.is_empty());
    let finished = logs
        .events
        .iter()
        .find(|event| {
            event["message"]
                .as_str()
                .is_some_and(|message| message.contains("download batch finished"))
        })
        .expect("download completion log");
    assert_eq!(finished["level"], json!(0));
    assert_eq!(finished["level_name"], json!("info"));
    assert!(!logs.events[0]["message"]
        .as_str()
        .expect("message")
        .is_empty());
    assert!(logs.threads.iter().all(|thread| *thread == calling_thread));

    let count = logs.events.len();
    std::thread::sleep(Duration::from_millis(25));
    assert_eq!(logs.events.len(), count);

    unsafe {
        nodestone_client_close(client);
    }
}

#[test]
fn proxy_and_tls_options_are_parsed_and_validated() {
    let temp = TempDir::new("proxy-tls");

    // Absent tls section keeps defaults; disabled proxy parses.
    let config = config_json(
        &temp,
        Some(json!({
            "proxy": {"mode": "disabled"},
            "tls": {"extra_root_certificates": []}
        })),
    );
    let client = unsafe { open_client_with(&config) };
    unsafe { nodestone_client_close(client) };

    // Explicit proxy with url and no_proxy parses.
    let config = config_json(
        &temp,
        Some(json!({
            "proxy": {
                "mode": "explicit",
                "url": "http://127.0.0.1:9",
                "no_proxy": "localhost"
            }
        })),
    );
    let client = unsafe { open_client_with(&config) };
    unsafe { nodestone_client_close(client) };

    // Both wire parse errors and core open validation errors are InvalidArgument.
    for bad_options in [
        json!({"proxy": {"mode": "auto", "url": "http://127.0.0.1:9"}}),
        json!({"proxy": {"mode": "explicit"}}),
        json!({"proxy": {"mode": "explicit", "url": "ftp://127.0.0.1:21"}}),
        json!({"proxy": {"mode": "disabled", "no_proxy": "localhost"}}),
        json!({"proxy": {"mode": "nonsense"}}),
        json!({"proxy": {"mode": "auto", "bogus": true}}),
        json!({"tls": {"extra_root_certificates": [
            temp.path().join("missing.pem").to_string_lossy()
        ]}}),
        json!({"tls": {"bogus": []}}),
    ] {
        let bad = CString::new(config_json(&temp, Some(bad_options.clone())))
            .expect("bad config CString");
        let mut err = ptr::null_mut();
        assert!(
            unsafe { nodestone_client_open(bad.as_ptr(), &mut err) }.is_null(),
            "options should be rejected: {bad_options}"
        );
        let text = unsafe { take_output(err) };
        let value: Value = serde_json::from_str(&text).expect("open error JSON");
        assert_error_shape(&value, 1);
        assert_eq!(value["code"], json!(1));
    }
}
