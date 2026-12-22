//! HTTP retry, timeout, redirect, size-limit and disk-preflight behavior.
//!
//! Every test drives a scripted local TCP listener, so no external network is
//! touched.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use nodestone_core::http::{DownloadSpec, HttpClient, HttpSettings};
use nodestone_core::{CancelHandle, ErrorCode, ProxyConfig, ProxyMode};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "nodestone-http-parity-{tag}-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
}

/// Serves each accepted connection with `handler(stream, connection_index)`.
fn spawn_script<F>(handler: F) -> u16
where
    F: Fn(TcpStream, usize) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            match stream {
                Ok(stream) => handler(stream, index),
                Err(_) => break,
            }
        }
    });
    port
}

fn read_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn write_head(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)]) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn test_client(mut settings: HttpSettings) -> HttpClient {
    settings.proxy = ProxyConfig {
        mode: ProxyMode::Disabled,
        ..ProxyConfig::default()
    };
    HttpClient::with_settings(settings).expect("test HTTP client")
}

fn default_client() -> HttpClient {
    test_client(HttpSettings {
        request_timeout: Some(Duration::from_secs(5)),
        ..HttpSettings::default()
    })
}

fn assert_no_part_files(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(
            !name.to_string_lossy().ends_with(".part"),
            "leftover partial file {name:?}"
        );
    }
}

#[test]
fn default_settings_match_the_documented_values() {
    let settings = HttpSettings::default();
    assert_eq!(settings.user_agent, None);
    assert_eq!(settings.connect_timeout, Duration::from_secs(10));
    assert_eq!(settings.request_timeout, Some(Duration::from_secs(60)));
    assert_eq!(settings.read_timeout, None);
    assert_eq!(settings.max_body_bytes, 32 * 1024 * 1024);
    assert_eq!(settings.max_file_bytes, 64 * 1024 * 1024 * 1024);
    assert_eq!(settings.max_redirects, 8);
    assert!(matches!(settings.proxy.mode, ProxyMode::Auto));
}

#[test]
fn retries_503_then_succeeds() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            respond(
                &mut stream,
                "503 Service Unavailable",
                &[("Retry-After", "0")],
                b"busy",
            );
        } else {
            respond(&mut stream, "200 OK", &[], b"ok");
        }
    });
    let body = default_client()
        .get(&url(port, "/retry"), 1024, &CancelHandle::new())
        .unwrap();
    assert_eq!(body, b"ok");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn retry_after_seconds_is_waited_before_the_next_attempt() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            respond(
                &mut stream,
                "429 Too Many Requests",
                &[("Retry-After", "1")],
                b"",
            );
        } else {
            respond(&mut stream, "200 OK", &[], b"ok");
        }
    });
    let started = Instant::now();
    let body = default_client()
        .get(&url(port, "/wait"), 1024, &CancelHandle::new())
        .unwrap();
    assert_eq!(body, b"ok");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "retry did not wait for Retry-After: {:?}",
        started.elapsed()
    );
}

#[test]
fn retry_after_in_the_past_retries_immediately() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            respond(
                &mut stream,
                "503 Service Unavailable",
                &[("Retry-After", "Sun, 06 Nov 1994 08:49:37 GMT")],
                b"",
            );
        } else {
            respond(&mut stream, "200 OK", &[], b"ok");
        }
    });
    let started = Instant::now();
    let body = default_client()
        .get(&url(port, "/date"), 1024, &CancelHandle::new())
        .unwrap();
    assert_eq!(body, b"ok");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "past Retry-After date delayed the retry: {:?}",
        started.elapsed()
    );
}

#[test]
fn retry_after_beyond_the_total_budget_returns_without_waiting() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        respond(
            &mut stream,
            "429 Too Many Requests",
            &[("Retry-After", "3600")],
            b"",
        );
    });
    let client = test_client(HttpSettings {
        request_timeout: Some(Duration::from_secs(2)),
        ..HttpSettings::default()
    });
    let started = Instant::now();
    let response = client
        .get_response(&url(port, "/budget"), 1024, &CancelHandle::new())
        .unwrap();
    assert_eq!(response.status, 429);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn non_retryable_status_is_not_retried() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        respond(&mut stream, "404 Not Found", &[], b"missing");
    });
    let client = default_client();
    let response = client
        .get_response(&url(port, "/missing"), 1024, &CancelHandle::new())
        .unwrap();
    assert_eq!(response.status, 404);
    assert!(response.body.is_empty());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    let error = client
        .get(&url(port, "/missing"), 1024, &CancelHandle::new())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn transport_failure_is_retried() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            drop(stream);
        } else {
            respond(&mut stream, "200 OK", &[], b"recovered");
        }
    });
    let body = default_client()
        .get(&url(port, "/flaky"), 1024, &CancelHandle::new())
        .unwrap();
    assert_eq!(body, b"recovered");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn slow_trickle_fails_the_low_speed_floor() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        write_head(&mut stream, "200 OK", &[("Content-Length", "6291456")]);
        for _ in 0..20 {
            if stream.write_all(b"x").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let client = test_client(HttpSettings {
        request_timeout: Some(Duration::from_millis(500)),
        ..HttpSettings::default()
    });
    let dir = TempDir::new("low-speed");
    let destination = dir.join("file.bin");
    let started = Instant::now();
    let error = client
        .download_to_file(
            &url(port, "/slow"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert!(
        error.message.contains("below the low-speed floor"),
        "unexpected message: {}",
        error.message
    );
    assert!(!destination.exists());
    assert_no_part_files(&dir.0);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn small_bodies_are_exempt_from_the_low_speed_floor() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        write_head(&mut stream, "200 OK", &[("Content-Length", "48")]);
        for _ in 0..12 {
            if stream.write_all(b"abcd").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });
    let client = test_client(HttpSettings {
        // Chunks arrive well inside the request deadline, but the whole body
        // outlasts it. Only the small-body low-speed exemption can let this
        // download finish; keep enough margin for loaded CI runners.
        request_timeout: Some(Duration::from_secs(1)),
        ..HttpSettings::default()
    });
    let dir = TempDir::new("small-exempt");
    let destination = dir.join("file.bin");
    let written = client
        .download_to_file(
            &url(port, "/small"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, 48);
    assert_eq!(fs::read(&destination).unwrap(), b"abcd".repeat(12));
}

#[test]
fn cancellation_interrupts_retry_backoff() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            respond(
                &mut stream,
                "503 Service Unavailable",
                &[("Retry-After", "30")],
                b"",
            );
        } else {
            respond(&mut stream, "200 OK", &[], b"late");
        }
    });
    let client = test_client(HttpSettings {
        request_timeout: Some(Duration::from_secs(60)),
        ..HttpSettings::default()
    });
    let cancel = CancelHandle::new();
    let trigger = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        trigger.cancel();
    });
    let started = Instant::now();
    let error = client
        .get(&url(port, "/cancel"), 1024, &cancel)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert!(error.message.contains("download cancelled"));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn cancellation_interrupts_a_streaming_memory_body() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        write_head(&mut stream, "200 OK", &[("Content-Length", "100000")]);
        for _ in 0..100 {
            if stream.write_all(&[b'x'; 1024]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(30));
        }
    });
    let client = test_client(HttpSettings {
        request_timeout: Some(Duration::from_secs(30)),
        ..HttpSettings::default()
    });
    let cancel = CancelHandle::new();
    let trigger = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        trigger.cancel();
    });
    let started = Instant::now();
    let error = client
        .get(&url(port, "/stream"), 1_000_000, &cancel)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_retried_download_truncates_the_previous_attempt() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        if index == 0 {
            write_head(&mut stream, "200 OK", &[("Content-Length", "20")]);
            let _ = stream.write_all(b"AAAAAAAAAA");
            // Close early so the body is short and the attempt is retried.
        } else {
            respond(&mut stream, "200 OK", &[], b"SHORT");
        }
    });
    let dir = TempDir::new("truncate-retry");
    let destination = dir.join("file.bin");
    let written = default_client()
        .download_to_file(
            &url(port, "/file"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, 5);
    assert_eq!(fs::read(&destination).unwrap(), b"SHORT");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn redirect_bodies_are_not_written_and_redirects_are_bounded() {
    let target_port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        respond(&mut stream, "200 OK", &[], b"final");
    });
    let redirect_port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        let location = format!("http://127.0.0.1:{target_port}/final");
        respond(
            &mut stream,
            "302 Found",
            &[("Location", &location)],
            b"redirect-body-that-must-never-reach-the-destination",
        );
    });
    let dir = TempDir::new("redirect-body");
    let destination = dir.join("file.bin");
    let written = default_client()
        .download_to_file(
            &url(redirect_port, "/start"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, 5);
    assert_eq!(fs::read(&destination).unwrap(), b"final");

    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let loop_port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        counter.fetch_add(1, Ordering::SeqCst);
        respond(&mut stream, "302 Found", &[("Location", "/loop")], b"");
    });
    let client = test_client(HttpSettings {
        max_redirects: 2,
        ..HttpSettings::default()
    });
    let error = client
        .get(&url(loop_port, "/loop"), 1024, &CancelHandle::new())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert!(
        error.message.contains("maximum (2) redirects followed"),
        "unexpected message: {}",
        error.message
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[test]
fn oversized_memory_bodies_fail_with_integrity_failure() {
    let port = spawn_script(move |mut stream, index| {
        let _ = read_request(&mut stream);
        if index == 0 {
            write_head(&mut stream, "200 OK", &[("Content-Length", "1000")]);
            let _ = stream.write_all(&vec![b'x'; 1000]);
        } else {
            write_head(&mut stream, "200 OK", &[("Transfer-Encoding", "chunked")]);
            let chunk = vec![b'x'; 60];
            for _ in 0..3 {
                let _ = stream.write_all(b"3c\r\n");
                let _ = stream.write_all(&chunk);
                let _ = stream.write_all(b"\r\n");
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        }
    });
    let client = default_client();
    let declared = client
        .get_response(&url(port, "/declared"), 100, &CancelHandle::new())
        .unwrap_err();
    assert_eq!(declared.code, ErrorCode::IntegrityFailure);
    assert!(
        declared
            .message
            .contains("over the configured limit of 100 bytes"),
        "unexpected message: {}",
        declared.message
    );

    let streamed = client
        .get_response(&url(port, "/chunked"), 100, &CancelHandle::new())
        .unwrap_err();
    assert_eq!(streamed.code, ErrorCode::IntegrityFailure);
    assert!(
        streamed
            .message
            .contains("larger than the configured limit of 100 bytes"),
        "unexpected message: {}",
        streamed.message
    );
}

#[test]
fn declared_download_size_over_the_spec_limit_is_rejected_before_writing() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        write_head(&mut stream, "200 OK", &[("Content-Length", "10")]);
        let _ = stream.write_all(b"0123456789");
    });
    let dir = TempDir::new("spec-limit");
    let destination = dir.join("file.bin");
    let error = default_client()
        .download_to_file(
            &url(port, "/file"),
            &destination,
            &DownloadSpec {
                max_bytes: Some(5),
                exact_size: None,
                sha256: None,
            },
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::IntegrityFailure);
    assert!(
        error.message.contains("is 10 bytes, limit is 5"),
        "unexpected message: {}",
        error.message
    );
    assert!(!destination.exists());
    assert_no_part_files(&dir.0);
}

#[test]
fn hard_file_limit_stops_an_unbounded_download() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        respond(&mut stream, "200 OK", &[], b"0123456789");
    });
    let client = test_client(HttpSettings {
        max_file_bytes: 5,
        ..HttpSettings::default()
    });
    let dir = TempDir::new("hard-limit");
    let destination = dir.join("file.bin");
    let error = client
        .download_to_file(
            &url(port, "/file"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert!(
        error.message.contains("stopped at"),
        "unexpected message: {}",
        error.message
    );
    assert!(!destination.exists());
    assert_no_part_files(&dir.0);
}

#[test]
fn download_accepts_any_2xx_status() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        respond(&mut stream, "201 Created", &[], b"created");
    });
    let dir = TempDir::new("status-2xx");
    let destination = dir.join("file.bin");
    let written = default_client()
        .download_to_file(
            &url(port, "/created"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap();
    assert_eq!(written, 7);
    assert_eq!(fs::read(&destination).unwrap(), b"created");
}

#[test]
fn tls_handshake_failure_is_not_retried() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let port = spawn_script(move |mut stream, _| {
        let mut hello = [0u8; 1024];
        let _ = stream.read(&mut hello);
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    });
    let error = default_client()
        .get(
            &format!("https://127.0.0.1:{port}/tls"),
            1024,
            &CancelHandle::new(),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert!(
        error.message.contains("TLS handshake failed"),
        "unexpected message: {}",
        error.message
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[test]
fn impossible_declared_length_fails_the_disk_preflight() {
    let port = spawn_script(move |mut stream, _| {
        let _ = read_request(&mut stream);
        // One petabyte: no test host has that much free space.
        write_head(
            &mut stream,
            "200 OK",
            &[("Content-Length", "1125899906842624")],
        );
        thread::sleep(Duration::from_millis(200));
    });
    let dir = TempDir::new("disk-preflight");
    let destination = dir.join("file.bin");
    let error = default_client()
        .download_to_file(
            &url(port, "/huge"),
            &destination,
            &DownloadSpec::default(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::DiskFull);
    assert!(
        error.message.contains("not enough free disk space"),
        "unexpected message: {}",
        error.message
    );
    assert!(!destination.exists());
    assert_no_part_files(&dir.0);
}
