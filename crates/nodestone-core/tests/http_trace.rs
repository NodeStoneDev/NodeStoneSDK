use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use nodestone_core::http::{DownloadSpec, HttpClient};
use nodestone_core::CancelHandle;
use serde_json::Value;

type TraceEvents = Arc<Mutex<Vec<(String, Value)>>>;

fn start_server<F>(handler: F) -> (SocketAddr, Arc<AtomicBool>, thread::JoinHandle<()>)
where
    F: Fn(&str) -> Vec<u8> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !thread_stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => handle(stream, &handler),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (addr, stop, handle)
}

fn handle<F>(mut stream: TcpStream, handler: &F)
where
    F: Fn(&str) -> Vec<u8>,
{
    // Windows accepts sockets with the listener's non-blocking mode; switch
    // back to blocking so a client that has not sent its request yet waits
    // instead of being closed as a transport error.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let path = String::from_utf8_lossy(&request)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string();
    let response = handler(&path);
    let _ = stream.write_all(&response);
    let _ = stream.flush();
}

fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn temp_file(tag: &str) -> PathBuf {
    let root = std::env::var("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = root.join(format!("http_trace-{tag}-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("download.bin")
}

fn remove_dir_all_quiet(path: &std::path::Path) {
    let _ = std::fs::remove_dir_all(path);
}

fn download(client: &HttpClient, url: &str, destination: &std::path::Path) -> (u64, TraceEvents) {
    let events: TraceEvents = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let spec = DownloadSpec {
        max_bytes: None,
        exact_size: Some(5),
        sha256: None,
    };
    let trace = move |name: &str, detail: Value| {
        sink.lock().unwrap().push((name.to_string(), detail));
    };
    let bytes = client
        .download_to_file_traced(
            url,
            destination,
            &spec,
            &CancelHandle::new(),
            |_, _| {},
            Some(&trace),
        )
        .unwrap();
    (bytes, events)
}

#[test]
fn trace_records_each_redirect_hop() {
    let (addr, stop, thread) = start_server(|path| match path {
        "/redirect" => response("302 Found", &[("Location", "/final")], b""),
        "/final" => response("200 OK", &[], b"hello"),
        other => response("404 Not Found", &[], other.as_bytes()),
    });
    let destination = temp_file("redirect");
    let client = HttpClient::new(Some("NodeStoneTest/1.0"), None).unwrap();
    let (bytes, events) = download(&client, &format!("http://{addr}/redirect"), &destination);
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap();

    assert_eq!(bytes, 5);
    assert_eq!(std::fs::read(&destination).unwrap(), b"hello");
    let events = events.lock().unwrap().clone();
    let names = events
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"http_redirect"), "events: {names:?}");
    assert!(names.contains(&"http_hop_start"), "events: {names:?}");
    let redirect = events
        .iter()
        .find(|(name, _)| name == "http_redirect")
        .unwrap();
    assert_eq!(redirect.1["to"], format!("http://{addr}/final"));
    assert_eq!(redirect.1["redirects"], 1);
    let final_response = events
        .iter()
        .find(|(name, detail)| name == "http_response" && detail["status"] == 200)
        .unwrap();
    assert_eq!(final_response.1["url"], format!("http://{addr}/final"));
    remove_dir_all_quiet(destination.parent().unwrap());
}

#[test]
fn trace_records_status_retry_and_final_response() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = Arc::clone(&calls);
    let (addr, stop, thread) = start_server(move |path| match path {
        "/retry" if handler_calls.fetch_add(1, Ordering::SeqCst) == 0 => {
            response("503 Service Unavailable", &[("Retry-After", "0")], b"")
        }
        "/retry" => response("200 OK", &[], b"retry"),
        other => response("404 Not Found", &[], other.as_bytes()),
    });
    let destination = temp_file("retry");
    let client = HttpClient::new(Some("NodeStoneTest/1.0"), None).unwrap();
    let (bytes, events) = download(&client, &format!("http://{addr}/retry"), &destination);
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap();

    assert_eq!(bytes, 5);
    let events = events.lock().unwrap().clone();
    let retry = events
        .iter()
        .find(|(name, _)| name == "http_retry")
        .expect("http_retry event");
    assert_eq!(retry.1["reason"], "status");
    assert_eq!(retry.1["status"], 503);
    assert_eq!(retry.1["next_retry"], 1);
    let statuses = events
        .iter()
        .filter(|(name, _)| name == "http_response")
        .map(|(_, detail)| detail["status"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(statuses, vec![503, 200]);
    remove_dir_all_quiet(destination.parent().unwrap());
}
