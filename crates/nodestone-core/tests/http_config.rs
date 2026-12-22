//! HTTP proxy/TLS configuration behavior, exercised against local sockets only.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nodestone_core::http::HttpClient;
use nodestone_core::{CancelHandle, ErrorCode, ProxyConfig, ProxyMode, TlsConfig};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "nodestone-http-config-{tag}-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn spawn_server<F>(handler: F) -> (u16, JoinHandle<()>)
where
    F: FnOnce(TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        handler(stream);
    });
    (port, handle)
}

fn read_request(stream: &mut TcpStream) -> String {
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

/// Returns a loopback port with no listener attached.
fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("local addr").port()
}

fn explicit_proxy(url: Option<&str>, no_proxy: Option<&str>) -> ProxyConfig {
    ProxyConfig {
        mode: ProxyMode::Explicit,
        url: url.map(str::to_string),
        no_proxy: no_proxy.map(str::to_string),
    }
}

fn disabled_proxy() -> ProxyConfig {
    ProxyConfig {
        mode: ProxyMode::Disabled,
        ..ProxyConfig::default()
    }
}

fn assert_proxy_invalid(proxy: &ProxyConfig, label: &str) {
    let result = HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        proxy,
        &TlsConfig::default(),
    );
    match result {
        Ok(_) => panic!("{label}: expected invalid proxy configuration to be rejected"),
        Err(error) => assert_eq!(error.code, ErrorCode::InvalidArgument, "{label}"),
    }
}

#[test]
fn explicit_proxy_routes_an_http_request_through_the_proxy() {
    let dead = dead_port();
    let expected_line = format!("GET http://127.0.0.1:{dead}/via-proxy HTTP/1.1");
    let (proxy_port, proxy_thread) = spawn_server(move |mut stream| {
        let request = read_request(&mut stream);
        let first_line = request.lines().next().unwrap_or_default().to_string();
        assert_eq!(first_line, expected_line, "proxy received {request:?}");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nproxied")
            .expect("write proxy response");
    });

    let proxy = explicit_proxy(Some(&format!("http://127.0.0.1:{proxy_port}")), None);
    let client = HttpClient::with_config(
        None,
        Some(Duration::from_secs(5)),
        &proxy,
        &TlsConfig::default(),
    )
    .expect("explicit proxy client");
    let body = client
        .get(
            &format!("http://127.0.0.1:{dead}/via-proxy"),
            1024,
            &CancelHandle::new(),
        )
        .expect("request through proxy");
    assert_eq!(body, b"proxied");
    proxy_thread.join().expect("proxy handler");
}

#[test]
fn explicit_proxy_no_proxy_bypasses_the_proxy() {
    let (origin_port, origin_thread) = spawn_server(|mut stream| {
        let _ = read_request(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect")
            .expect("write origin response");
    });
    let failed_proxy = format!("http://127.0.0.1:{}", dead_port());
    let proxy = explicit_proxy(Some(&failed_proxy), Some("127.0.0.1"));
    let client = HttpClient::with_config(
        None,
        Some(Duration::from_secs(5)),
        &proxy,
        &TlsConfig::default(),
    )
    .expect("explicit proxy client");

    let body = client
        .get(
            &format!("http://127.0.0.1:{origin_port}/direct"),
            1024,
            &CancelHandle::new(),
        )
        .expect("direct request bypasses proxy");
    assert_eq!(body, b"direct");
    origin_thread.join().expect("origin handler");
}

#[test]
fn proxy_validation_rejects_invalid_configurations() {
    assert_proxy_invalid(&explicit_proxy(None, None), "explicit without url");
    assert_proxy_invalid(&explicit_proxy(Some(""), None), "explicit with empty url");
    assert_proxy_invalid(
        &explicit_proxy(Some("   "), None),
        "explicit with blank url",
    );
    assert_proxy_invalid(
        &explicit_proxy(Some("not a url"), None),
        "explicit with malformed url",
    );
    assert_proxy_invalid(
        &explicit_proxy(Some("ftp://127.0.0.1:21"), None),
        "explicit with ftp scheme",
    );
    assert_proxy_invalid(
        &explicit_proxy(Some("socks4://127.0.0.1:1080"), None),
        "explicit with socks4 scheme",
    );

    let auto_with_url = ProxyConfig {
        mode: ProxyMode::Auto,
        url: Some("http://127.0.0.1:8080".to_string()),
        no_proxy: None,
    };
    assert_proxy_invalid(&auto_with_url, "auto with url");
    let auto_with_no_proxy = ProxyConfig {
        mode: ProxyMode::Auto,
        url: None,
        no_proxy: Some("localhost".to_string()),
    };
    assert_proxy_invalid(&auto_with_no_proxy, "auto with no_proxy");

    let disabled_with_url = ProxyConfig {
        mode: ProxyMode::Disabled,
        url: Some("http://127.0.0.1:8080".to_string()),
        no_proxy: None,
    };
    assert_proxy_invalid(&disabled_with_url, "disabled with url");
    let disabled_with_no_proxy = ProxyConfig {
        mode: ProxyMode::Disabled,
        url: None,
        no_proxy: Some("localhost".to_string()),
    };
    assert_proxy_invalid(&disabled_with_no_proxy, "disabled with no_proxy");
}

#[test]
fn explicit_proxy_accepts_documented_schemes() {
    for url in [
        "http://127.0.0.1:8080",
        "socks5://127.0.0.1:1080",
        "socks5h://127.0.0.1:1080",
    ] {
        let proxy = explicit_proxy(Some(url), Some("localhost, .example.com"));
        HttpClient::with_config(
            None,
            Some(Duration::from_secs(1)),
            &proxy,
            &TlsConfig::default(),
        )
        .unwrap_or_else(|error| panic!("{url} should be accepted: {error:?}"));
    }

    let error = match HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        &explicit_proxy(Some("https://proxy.example:8443"), None),
        &TlsConfig::default(),
    ) {
        Ok(_) => panic!("https proxies are not supported"),
        Err(error) => error,
    };
    assert!(error
        .message
        .contains("unsupported proxy url scheme 'https'"));
}

#[test]
fn disabled_proxy_and_empty_tls_are_accepted() {
    HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        &disabled_proxy(),
        &TlsConfig::default(),
    )
    .expect("disabled proxy client");
}

#[test]
fn extra_root_certificates_must_exist_and_parse_as_pem() {
    let temp = TempDir::new("certs");
    let missing = temp.path.join("missing.pem");
    let error = HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        &disabled_proxy(),
        &TlsConfig {
            extra_root_certificates: vec![missing],
        },
    )
    .err()
    .expect("missing certificate path must fail");
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    let not_pem = temp.path.join("not-pem.pem");
    fs::write(&not_pem, b"this is not a certificate\n").expect("write not-pem");
    let error = HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        &disabled_proxy(),
        &TlsConfig {
            extra_root_certificates: vec![not_pem],
        },
    )
    .err()
    .expect("non-PEM certificate file must fail");
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    let bad_base64 = temp.path.join("bad-base64.pem");
    fs::write(
        &bad_base64,
        b"-----BEGIN CERTIFICATE-----\n***not-base64***\n-----END CERTIFICATE-----\n",
    )
    .expect("write bad-base64");
    let error = HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        &disabled_proxy(),
        &TlsConfig {
            extra_root_certificates: vec![bad_base64],
        },
    )
    .err()
    .expect("malformed PEM base64 must fail");
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    let invalid_der = temp.path.join("invalid-der.pem");
    fs::write(
        &invalid_der,
        b"-----BEGIN CERTIFICATE-----\naGVsbG8=\n-----END CERTIFICATE-----\n",
    )
    .expect("write invalid-der");
    let error = HttpClient::with_config(
        None,
        Some(Duration::from_secs(1)),
        &disabled_proxy(),
        &TlsConfig {
            extra_root_certificates: vec![invalid_der],
        },
    )
    .err()
    .expect("PEM with invalid certificate payload must fail");
    assert_eq!(error.code, ErrorCode::InvalidArgument);
}
