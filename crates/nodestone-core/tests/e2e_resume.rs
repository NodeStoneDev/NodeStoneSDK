//! HTTP direct-link resume coverage: stable partial file + sidecar, Range /
//! If-Range across retries and calls, 200/416 fallbacks, and the single
//! integrity retry. Only loopback mock servers are used.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use sha2::{Digest, Sha256};

use nodestone_core::config::{ProxyConfig, ProxyMode, TlsConfig};
use nodestone_core::error::ErrorCode;
use nodestone_core::http::{DownloadSpec, HttpClient, HttpSettings};
use nodestone_core::CancelHandle;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

const BODY: &[u8] = b"0123456789";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

struct Server {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn spawn<F>(max_connections: usize, handler: F) -> Self
    where
        F: Fn(usize, &str, &mut TcpStream) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        thread::spawn(move || {
            for index in 0..max_connections {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let request = read_request(&mut stream);
                seen.lock().unwrap().push(request.clone());
                handler(index, &request, &mut stream);
                let _ = stream.flush();
            }
        });
        Server { port, requests }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/file.bin", self.port)
    }

    fn request(&self, index: usize) -> String {
        self.requests.lock().unwrap()[index].clone()
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn write_response(stream: &mut TcpStream, status: &str, headers: &str, body: &[u8]) {
    let head = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn has_range(request: &str) -> bool {
    request.to_ascii_lowercase().contains("\nrange: bytes=")
}

fn client(resume: bool) -> HttpClient {
    HttpClient::with_settings(HttpSettings {
        proxy: ProxyConfig {
            mode: ProxyMode::Disabled,
            ..ProxyConfig::default()
        },
        tls: TlsConfig::default(),
        resume,
        ..HttpSettings::default()
    })
    .expect("client")
}

fn spec() -> DownloadSpec {
    DownloadSpec {
        max_bytes: None,
        exact_size: Some(BODY.len() as u64),
        sha256: Some(sha256_hex(BODY)),
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nodestone-resume-{name}-{}-{}",
        std::process::id(),
        DIR_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn old_validator_handler() -> impl Fn(usize, &str, &mut TcpStream) + Send + 'static {
    |index, request, stream| {
        if index == 0 {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                &BODY[..5],
            );
        } else if has_range(request) {
            write_response(
                stream,
                "206 Partial Content",
                "Content-Length: 5\r\nContent-Range: bytes 5-9/10\r\nETag: \"v1\"\r\n",
                &BODY[5..],
            );
        } else {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                BODY,
            );
        }
    }
}

#[test]
fn resumes_after_transport_failure_within_one_call() {
    let server = Server::spawn(4, old_validator_handler());
    let dir = temp_dir("within");
    let destination = dir.join("file.bin");
    let written = client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect("download");
    assert_eq!(written, 10);
    assert_eq!(fs::read(&destination).unwrap(), BODY);
    assert!(server.count() >= 2);
    let resumed = server.request(1).to_ascii_lowercase();
    assert!(resumed.contains("range: bytes=5-"), "{resumed}");
    assert!(resumed.contains("if-range: \"v1\""), "{resumed}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn resumes_across_calls_after_retries_are_exhausted() {
    let range_ready = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&range_ready);
    let server = Server::spawn(20, move |_index, request, stream| {
        if flag.load(Ordering::SeqCst) && has_range(request) {
            write_response(
                stream,
                "206 Partial Content",
                "Content-Length: 5\r\nContent-Range: bytes 5-9/10\r\nETag: \"v1\"\r\n",
                &BODY[5..],
            );
        } else {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                &BODY[..5],
            );
        }
    });
    let dir = temp_dir("across");
    let destination = dir.join("file.bin");
    let error = client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect_err("first call must fail");
    assert_eq!(error.code, ErrorCode::SourceUnreachable);
    assert!(dir.join(".file.bin.part").exists());
    assert!(dir.join(".file.bin.part.meta").exists());
    assert!(!destination.exists());
    let calls = server.count();
    assert_eq!(calls, 3, "one initial attempt plus two retries");

    range_ready.store(true, Ordering::SeqCst);
    let written = client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect("second call resumes");
    assert_eq!(written, 10);
    assert_eq!(fs::read(&destination).unwrap(), BODY);
    let resumed = server.request(calls).to_ascii_lowercase();
    assert!(resumed.contains("range: bytes=5-"), "{resumed}");
    assert!(!dir.join(".file.bin.part").exists());
    assert!(!dir.join(".file.bin.part.meta").exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn full_response_to_range_request_truncates_and_replaces() {
    let range_ready = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&range_ready);
    let full = b"abcdefghij";
    let server = Server::spawn(20, move |_index, request, stream| {
        if flag.load(Ordering::SeqCst) && has_range(request) {
            // Server ignores Range and sends the whole new representation.
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v2\"\r\n",
                full,
            );
        } else {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                &full[..5],
            );
        }
    });
    let dir = temp_dir("full-200");
    let destination = dir.join("file.bin");
    let good = DownloadSpec {
        max_bytes: None,
        exact_size: Some(10),
        sha256: Some(sha256_hex(full)),
    };
    client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &good,
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect_err("first call must fail");
    range_ready.store(true, Ordering::SeqCst);
    let written = client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &good,
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect("full response must replace the partial file");
    assert_eq!(written, 10);
    assert_eq!(fs::read(&destination).unwrap(), full);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn range_not_satisfiable_restarts_from_zero() {
    let range_ready = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&range_ready);
    let server = Server::spawn(20, move |_index, request, stream| {
        if flag.load(Ordering::SeqCst) && has_range(request) {
            write_response(
                stream,
                "416 Range Not Satisfiable",
                "Content-Length: 0\r\n",
                b"",
            );
        } else if flag.load(Ordering::SeqCst) {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                BODY,
            );
        } else {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                &BODY[..5],
            );
        }
    });
    let dir = temp_dir("416");
    let destination = dir.join("file.bin");
    client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect_err("first call must fail");
    range_ready.store(true, Ordering::SeqCst);
    let written = client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect("download after 416 must restart from zero");
    assert_eq!(written, 10);
    assert_eq!(fs::read(&destination).unwrap(), BODY);
    assert!(server
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|request| has_range(request)));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn checksum_mismatch_retries_once_from_zero_then_fails() {
    let bad = b"bad";
    let server = Server::spawn(8, move |_index, _request, stream| {
        write_response(
            stream,
            "200 OK",
            "Content-Length: 3\r\nETag: \"v1\"\r\n",
            bad,
        );
    });
    let dir = temp_dir("checksum");
    let destination = dir.join("file.bin");
    let spec = DownloadSpec {
        max_bytes: None,
        exact_size: Some(3),
        sha256: Some(sha256_hex(b"good")),
    };
    let error = client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec,
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect_err("bad checksum must fail");
    assert_eq!(error.code, ErrorCode::IntegrityFailure);
    assert_eq!(server.count(), 2, "initial attempt plus one fresh retry");
    assert!(!destination.exists());
    assert!(!dir.join(".file.bin.part").exists());
    assert!(!dir.join(".file.bin.part.meta").exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn resume_disabled_ignores_an_existing_partial_file() {
    let range_ready = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&range_ready);
    let server = Server::spawn(20, move |_index, request, stream| {
        if flag.load(Ordering::SeqCst) && has_range(request) {
            write_response(
                stream,
                "206 Partial Content",
                "Content-Length: 5\r\nContent-Range: bytes 5-9/10\r\nETag: \"v1\"\r\n",
                &BODY[5..],
            );
        } else if flag.load(Ordering::SeqCst) {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                BODY,
            );
        } else {
            write_response(
                stream,
                "200 OK",
                "Content-Length: 10\r\nETag: \"v1\"\r\n",
                &BODY[..5],
            );
        }
    });
    let dir = temp_dir("disabled");
    let destination = dir.join("file.bin");
    client(true)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect_err("first call must fail");
    range_ready.store(true, Ordering::SeqCst);
    let before = server.count();
    let written = client(false)
        .download_to_file(
            &server.url(),
            &destination,
            &spec(),
            &CancelHandle::new(),
            |_, _| {},
        )
        .expect("download with resume disabled");
    assert_eq!(written, 10);
    assert_eq!(fs::read(&destination).unwrap(), BODY);
    assert!(!has_range(&server.request(before)));
    let _ = fs::remove_dir_all(dir);
}
