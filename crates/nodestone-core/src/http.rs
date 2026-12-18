//! Blocking facade over an async HTTP executor with true cancellation.
//!
//! The async runtime is owned by the client. Public methods block the calling
//! thread on that runtime; progress callbacks are invoked from that thread.
//! Every request polls the cancel handle while connecting and while reading,
//! and `read_timeout` bounds silent sockets.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Client, Response};
use sha2::{Digest, Sha256};
use tokio::runtime::Runtime;

use crate::cancel::CancelHandle;
use crate::config::{ProxyConfig, ProxyMode, TlsConfig};
use crate::error::{Error, ErrorCode, ErrorPhase, Result};

static PART_COUNTER: AtomicU64 = AtomicU64::new(0);
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Response body fetched into memory.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub final_url: String,
}

/// Limits and verification requirements for a streamed file download.
#[derive(Debug, Clone, Default)]
pub struct DownloadSpec {
    /// Reject a body larger than this many bytes.
    pub max_bytes: Option<u64>,
    /// Require exactly this size.
    pub exact_size: Option<u64>,
    /// Require this lowercase hex SHA-256.
    pub sha256: Option<String>,
}

/// Shared HTTP client with its Tokio runtime.
#[derive(Clone)]
pub struct HttpClient {
    client: Client,
    runtime: Arc<Runtime>,
    user_agent: String,
}

impl HttpClient {
    /// Builds a client with rustls + native roots. System proxy variables are
    /// honoured by reqwest by default. `read_timeout` bounds how long a single
    /// HTTP read may stall; `None` disables the read timeout entirely.
    pub fn new(user_agent: Option<&str>, read_timeout: Option<Duration>) -> Result<Self> {
        Self::with_config(
            user_agent,
            read_timeout,
            &ProxyConfig::default(),
            &TlsConfig::default(),
        )
    }

    /// Builds a client with explicit proxy and TLS settings.
    ///
    /// [`ProxyMode::Auto`] keeps reqwest's system proxy discovery (environment
    /// variables and the OS proxy settings, including the Windows registry),
    /// [`ProxyMode::Disabled`] bypasses every proxy, and
    /// [`ProxyMode::Explicit`] uses only the configured proxy URL and optional
    /// `no_proxy` list. Extra root certificates are added on top of the native
    /// root store; invalid proxy or certificate settings fail with
    /// [`ErrorCode::InvalidArgument`].
    pub fn with_config(
        user_agent: Option<&str>,
        read_timeout: Option<Duration>,
        proxy: &ProxyConfig,
        tls: &TlsConfig,
    ) -> Result<Self> {
        let proxy = build_proxy(proxy)?;
        let root_certificates = load_extra_root_certificates(tls)?;
        let user_agent = user_agent
            .filter(|agent| !agent.trim().is_empty())
            .unwrap_or("NodeStoneSDK/0.5")
            .to_string();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nodestone-http")
            .enable_all()
            .build()
            .map_err(|error| http_error(format!("cannot start HTTP runtime: {error}")))?;
        let mut builder = Client::builder()
            .redirect(Policy::limited(10))
            .connect_timeout(Duration::from_secs(20))
            .https_only(false)
            .user_agent(user_agent.clone());
        if let Some(timeout) = read_timeout {
            builder = builder.read_timeout(timeout);
        }
        match proxy {
            ProxyChoice::System => {}
            ProxyChoice::Disabled => builder = builder.no_proxy(),
            ProxyChoice::Explicit(proxy) => builder = builder.proxy(*proxy),
        }
        for certificate in root_certificates {
            builder = builder.add_root_certificate(certificate);
        }
        let client = builder.build().map_err(|error| {
            if tls.extra_root_certificates.is_empty() {
                http_error(format!("cannot initialize HTTP client: {error}"))
            } else {
                Error::new(
                    ErrorCode::InvalidArgument,
                    format!("cannot initialize HTTP client with extra root certificates: {error}"),
                )
            }
        })?;
        Ok(HttpClient {
            client,
            runtime: Arc::new(runtime),
            user_agent,
        })
    }

    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// GETs a bounded body. Non-2xx responses are returned, not turned into
    /// errors, because different protocol layers assign them different codes.
    pub fn get_response(
        &self,
        url: &str,
        max_bytes: u64,
        cancel: &CancelHandle,
    ) -> Result<HttpResponse> {
        self.runtime
            .block_on(self.get_response_async(url, max_bytes, cancel))
    }

    /// GETs a body and requires HTTP 200.
    pub fn get(&self, url: &str, max_bytes: u64, cancel: &CancelHandle) -> Result<Vec<u8>> {
        let response = self.get_response(url, max_bytes, cancel)?;
        if response.status != 200 {
            return Err(http_status_error(url, response.status));
        }
        Ok(response.body)
    }

    /// Downloads one URL to `destination` through a fresh temporary file.
    ///
    /// A stale temporary file from an earlier attempt is truncated rather than
    /// reused, so a shorter response can never inherit an old prefix. The
    /// destination is replaced only after size and SHA-256 verification.
    pub fn download_to_file<F>(
        &self,
        url: &str,
        destination: &Path,
        spec: &DownloadSpec,
        cancel: &CancelHandle,
        mut on_progress: F,
    ) -> Result<u64>
    where
        F: FnMut(u64, Option<u64>),
    {
        self.runtime.block_on(self.download_to_file_async(
            url,
            destination,
            spec,
            cancel,
            &mut on_progress,
        ))
    }

    async fn get_response_async(
        &self,
        url: &str,
        max_bytes: u64,
        cancel: &CancelHandle,
    ) -> Result<HttpResponse> {
        let mut response = self.send_get(url, cancel).await?;
        let status = response.status().as_u16();
        let final_url = response.url().to_string();
        if !(200..300).contains(&status) {
            return Ok(HttpResponse {
                status,
                body: Vec::new(),
                final_url,
            });
        }
        if let Some(length) = response.content_length() {
            if length > max_bytes {
                return Err(Error::new(
                    ErrorCode::IntegrityFailure,
                    format!("response from {url} is {length} bytes, limit is {max_bytes}"),
                )
                .with_phase(ErrorPhase::Http)
                .with_url(url));
            }
        }
        let mut body = Vec::new();
        while let Some(chunk) = next_chunk(&mut response, url, cancel).await? {
            if body.len() as u64 + chunk.len() as u64 > max_bytes {
                return Err(Error::new(
                    ErrorCode::IntegrityFailure,
                    format!("response from {url} exceeded {max_bytes} bytes"),
                )
                .with_phase(ErrorPhase::Http)
                .with_url(url));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            body,
            final_url,
        })
    }

    async fn download_to_file_async<F>(
        &self,
        url: &str,
        destination: &Path,
        spec: &DownloadSpec,
        cancel: &CancelHandle,
        on_progress: &mut F,
    ) -> Result<u64>
    where
        F: FnMut(u64, Option<u64>),
    {
        check_cancelled(cancel)?;
        let part = part_path(destination)?;
        let parent = destination.parent().ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "download destination has no parent: {}",
                    destination.display()
                ),
            )
        })?;
        fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;

        let mut response = self.send_get(url, cancel).await?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(http_status_error(url, status));
        }
        let content_length = response.content_length();
        let total_hint = content_length.or(spec.exact_size);
        if let (Some(limit), Some(length)) = (spec.max_bytes, content_length) {
            if length > limit {
                return Err(Error::new(
                    ErrorCode::IntegrityFailure,
                    format!("response from {url} is {length} bytes, limit is {limit}"),
                )
                .with_phase(ErrorPhase::Http)
                .with_url(url));
            }
        }
        let limit = match (spec.max_bytes, spec.exact_size) {
            (Some(max), Some(exact)) => max.min(exact),
            (Some(max), None) => max,
            (None, Some(exact)) => exact,
            (None, None) => u64::MAX,
        };

        let mut file = File::create(&part).map_err(|error| io_error(&part, error))?;
        let mut hasher = Sha256::new();
        let mut total = 0u64;
        on_progress(0, total_hint);
        loop {
            let chunk = match next_chunk(&mut response, url, cancel).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    drop(file);
                    let _ = fs::remove_file(&part);
                    return Err(error);
                }
            };
            total = total.saturating_add(chunk.len() as u64);
            if total > limit {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(Error::new(
                    ErrorCode::IntegrityFailure,
                    format!("{url} exceeded the allowed size of {limit} bytes"),
                )
                .with_phase(ErrorPhase::Http)
                .with_url(url));
            }
            if let Err(error) = file.write_all(&chunk) {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(io_error(&part, error));
            }
            hasher.update(&chunk);
            on_progress(total, total_hint);
        }

        if let Some(expected) = spec.exact_size {
            if total != expected {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(Error::new(
                    ErrorCode::IntegrityFailure,
                    format!("{url} delivered {total} bytes, expected {expected}"),
                )
                .with_phase(ErrorPhase::Verify)
                .with_url(url));
            }
        }
        if let Some(expected) = &spec.sha256 {
            let actual = crate::util::to_hex(&hasher.finalize());
            if !actual.eq_ignore_ascii_case(expected) {
                drop(file);
                let _ = fs::remove_file(&part);
                return Err(Error::new(
                    ErrorCode::IntegrityFailure,
                    format!("{url} hashed to {actual}, expected SHA-256 {expected}"),
                )
                .with_phase(ErrorPhase::Verify)
                .with_url(url));
            }
        }
        if let Err(error) = file.flush().and_then(|_| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err(io_error(&part, error));
        }
        drop(file);
        if destination.exists() {
            if let Err(error) = fs::remove_file(destination) {
                let _ = fs::remove_file(&part);
                return Err(io_error(destination, error));
            }
        }
        if let Err(error) = fs::rename(&part, destination) {
            let _ = fs::remove_file(&part);
            return Err(io_error(destination, error));
        }
        sync_parent(parent);
        Ok(total)
    }

    async fn send_get(&self, url: &str, cancel: &CancelHandle) -> Result<Response> {
        check_cancelled(cancel)?;
        let request = self
            .client
            .get(url)
            .header(USER_AGENT, &self.user_agent)
            .header(ACCEPT_ENCODING, "identity")
            .send();
        tokio::pin!(request);
        loop {
            tokio::select! {
                biased;
                _ = tokio::time::sleep(CANCEL_POLL) => check_cancelled(cancel)?,
                result = &mut request => {
                    return result.map_err(|error| transport_error(url, error));
                }
            }
        }
    }
}

async fn next_chunk(
    response: &mut Response,
    url: &str,
    cancel: &CancelHandle,
) -> Result<Option<Vec<u8>>> {
    loop {
        check_cancelled(cancel)?;
        tokio::select! {
            biased;
            _ = tokio::time::sleep(CANCEL_POLL) => check_cancelled(cancel)?,
            chunk = response.chunk() => {
                return chunk
                    .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                    .map_err(|error| transport_error(url, error));
            }
        }
    }
}

fn part_path(destination: &Path) -> Result<PathBuf> {
    let name = destination
        .file_name()
        .and_then(|part| part.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidArgument,
                format!(
                    "destination has no valid file name: {}",
                    destination.display()
                ),
            )
        })?;
    let counter = PART_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(destination.with_file_name(format!(".{name}.{}.{}.part", std::process::id(), counter)))
}

fn sync_parent(parent: &Path) {
    #[cfg(unix)]
    {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
    }
}

fn check_cancelled(cancel: &CancelHandle) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::new(ErrorCode::Cancelled, "download cancelled").with_phase(ErrorPhase::Http))
    } else {
        Ok(())
    }
}

fn http_error(message: String) -> Error {
    Error::new(ErrorCode::SourceUnreachable, message).with_phase(ErrorPhase::Http)
}

fn http_status_error(url: &str, status: u16) -> Error {
    Error::new(
        ErrorCode::SourceUnreachable,
        format!("HTTP {status} from {url}"),
    )
    .with_phase(ErrorPhase::Http)
    .with_url(url)
    .with_retryable(status == 408 || status == 429 || status >= 500)
}

fn transport_error(url: &str, error: reqwest::Error) -> Error {
    let timeout = error.is_timeout();
    let code = if timeout {
        ErrorCode::DownloadFailed
    } else {
        ErrorCode::SourceUnreachable
    };
    Error::new(code, format!("{url}: {error}"))
        .with_phase(ErrorPhase::Http)
        .with_url(url)
        .with_retryable(!error.is_builder())
}

fn io_error(path: &Path, error: std::io::Error) -> Error {
    let code = if is_storage_full(&error) {
        ErrorCode::DiskFull
    } else {
        ErrorCode::StorageFailure
    };
    Error::new(code, format!("{}: {error}", path.display())).with_phase(ErrorPhase::Io)
}

// `std::io::ErrorKind::StorageFull` is newer than the crate's MSRV (1.74), so
// detect the underlying OS error directly: ERROR_DISK_FULL on Windows and
// ENOSPC on Unix.
fn is_storage_full(error: &std::io::Error) -> bool {
    let Some(raw) = error.raw_os_error() else {
        return false;
    };
    #[cfg(windows)]
    {
        raw == 112
    }
    #[cfg(not(windows))]
    {
        raw == 28
    }
}

enum ProxyChoice {
    System,
    Disabled,
    Explicit(Box<reqwest::Proxy>),
}

fn invalid_argument(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message)
}

fn build_proxy(config: &ProxyConfig) -> Result<ProxyChoice> {
    match config.mode {
        ProxyMode::Auto => {
            reject_proxy_fields_for_non_explicit(config, "auto")?;
            // Legacy 0.4 escape hatch: an environment switch still forces a
            // direct connection for callers that relied on it.
            if std::env::var("NODESTONE_DISABLE_SYSTEM_PROXY").as_deref() == Ok("1") {
                Ok(ProxyChoice::Disabled)
            } else {
                Ok(ProxyChoice::System)
            }
        }
        ProxyMode::Disabled => {
            reject_proxy_fields_for_non_explicit(config, "disabled")?;
            Ok(ProxyChoice::Disabled)
        }
        ProxyMode::Explicit => {
            let raw = config
                .url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .ok_or_else(|| {
                    invalid_argument("explicit proxy mode requires a non-empty proxy url")
                })?;
            let parsed = reqwest::Url::parse(raw)
                .map_err(|error| invalid_argument(format!("invalid proxy url '{raw}': {error}")))?;
            match parsed.scheme() {
                "http" | "https" | "socks5" | "socks5h" => {}
                scheme => {
                    return Err(invalid_argument(format!(
                        "unsupported proxy url scheme '{scheme}'; expected http, https, socks5 or socks5h"
                    )))
                }
            }
            let mut proxy = reqwest::Proxy::all(raw)
                .map_err(|error| invalid_argument(format!("invalid proxy url '{raw}': {error}")))?;
            if let Some(no_proxy) = config.no_proxy.as_deref() {
                proxy = proxy.no_proxy(reqwest::NoProxy::from_string(no_proxy));
            }
            Ok(ProxyChoice::Explicit(Box::new(proxy)))
        }
    }
}

fn reject_proxy_fields_for_non_explicit(config: &ProxyConfig, mode: &str) -> Result<()> {
    if config.url.is_some() {
        return Err(invalid_argument(format!(
            "proxy url is only allowed when proxy mode is 'explicit', not '{mode}'"
        )));
    }
    if config.no_proxy.is_some() {
        return Err(invalid_argument(format!(
            "proxy no_proxy is only allowed when proxy mode is 'explicit', not '{mode}'"
        )));
    }
    Ok(())
}

fn load_extra_root_certificates(tls: &TlsConfig) -> Result<Vec<reqwest::Certificate>> {
    let mut certificates = Vec::with_capacity(tls.extra_root_certificates.len());
    for path in &tls.extra_root_certificates {
        let bytes = fs::read(path).map_err(|error| {
            invalid_argument(format!(
                "cannot read extra root certificate {}: {error}",
                path.display()
            ))
        })?;
        validate_certificate_pem(&bytes).map_err(|message| {
            invalid_argument(format!(
                "extra root certificate {} is not valid PEM: {message}",
                path.display()
            ))
        })?;
        let certificate = reqwest::Certificate::from_pem(&bytes).map_err(|error| {
            invalid_argument(format!(
                "extra root certificate {} could not be parsed: {error}",
                path.display()
            ))
        })?;
        certificates.push(certificate);
    }
    Ok(certificates)
}

/// Checks that a file contains well-formed PEM certificate blocks. reqwest's
/// rustls backend only parses the blocks when the client is built and would
/// silently accept a file with no certificate blocks, so validate up front.
fn validate_certificate_pem(bytes: &[u8]) -> std::result::Result<(), String> {
    use base64::Engine as _;

    let text = std::str::from_utf8(bytes)
        .map_err(|_| "certificate file is not valid UTF-8 PEM text".to_string())?;
    let mut certificates = 0usize;
    let mut in_block = false;
    let mut body = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if !in_block {
            match line {
                "-----BEGIN CERTIFICATE-----" => {
                    in_block = true;
                    body.clear();
                }
                "-----END CERTIFICATE-----" => return Err("unexpected PEM end marker".to_string()),
                _ => {}
            }
        } else if line == "-----END CERTIFICATE-----" {
            if body.is_empty() {
                return Err("empty PEM certificate block".to_string());
            }
            let der = base64::engine::general_purpose::STANDARD
                .decode(body.as_bytes())
                .map_err(|error| format!("invalid base64 in PEM certificate: {error}"))?;
            if der.is_empty() {
                return Err("empty PEM certificate".to_string());
            }
            certificates += 1;
            in_block = false;
            body.clear();
        } else if line == "-----BEGIN CERTIFICATE-----" {
            return Err("nested PEM certificate block".to_string());
        } else {
            body.push_str(line);
        }
    }
    if in_block {
        return Err("unterminated PEM certificate block".to_string());
    }
    if certificates == 0 {
        return Err("no PEM certificate block found".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Instant;

    fn spawn_server<F>(handler: F) -> u16
    where
        F: FnOnce(TcpStream) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                handler(stream);
            }
        });
        port
    }

    fn read_request(stream: &mut TcpStream) -> String {
        use std::io::Read;
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
            if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nodestone-http-{name}-{}-{}",
            std::process::id(),
            PART_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Test client that never consults the host's proxy environment or system
    /// settings.
    fn test_client(read_timeout: Option<Duration>) -> HttpClient {
        HttpClient::with_config(
            None,
            read_timeout,
            &ProxyConfig {
                mode: ProxyMode::Disabled,
                ..ProxyConfig::default()
            },
            &TlsConfig::default(),
        )
        .expect("test HTTP client")
    }

    #[test]
    fn get_reads_a_bounded_body() {
        let port = spawn_server(|mut stream| {
            let request = read_request(&mut stream);
            assert!(request.starts_with("GET /hello HTTP/1.1"));
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .unwrap();
        });
        let client = test_client(Some(Duration::from_secs(2)));
        let body = client
            .get(
                &format!("http://127.0.0.1:{port}/hello"),
                1024,
                &CancelHandle::new(),
            )
            .unwrap();
        assert_eq!(body, b"hello");
    }

    #[test]
    fn read_timeout_bounds_a_stalled_response_and_none_disables_it() {
        use std::time::Duration;

        let stalled = |delay: Duration| {
            spawn_server(move |mut stream| {
                let _ = read_request(&mut stream);
                thread::sleep(delay);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            })
        };
        let cancel = CancelHandle::new();

        let port = stalled(Duration::from_millis(150));
        let disabled = test_client(None);
        let body = disabled
            .get(&format!("http://127.0.0.1:{port}/slow"), 16, &cancel)
            .unwrap();
        assert_eq!(body, b"ok");

        let port = stalled(Duration::from_millis(300));
        let bounded = test_client(Some(Duration::from_millis(50)));
        let error = bounded
            .get(&format!("http://127.0.0.1:{port}/slow"), 16, &cancel)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::DownloadFailed);
        assert_eq!(error.phase, ErrorPhase::Http);
    }

    #[test]
    fn download_truncates_a_stale_part_and_replaces_destination() {
        let port = spawn_server(|mut stream| {
            let _ = read_request(&mut stream);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nfresh",
                )
                .unwrap();
        });
        let client = test_client(Some(Duration::from_secs(2)));
        let dir = temp_dir("stale");
        let destination = dir.join("file.bin");
        fs::write(&destination, b"an old prefix that is much longer").unwrap();
        let mut updates = Vec::new();
        let written = client
            .download_to_file(
                &format!("http://127.0.0.1:{port}/file.bin"),
                &destination,
                &DownloadSpec {
                    max_bytes: Some(1024),
                    exact_size: Some(5),
                    sha256: Some(crate::util::to_hex(&Sha256::digest(b"fresh"))),
                },
                &CancelHandle::new(),
                |done, total| updates.push((done, total)),
            )
            .unwrap();
        assert_eq!(written, 5);
        assert_eq!(fs::read(&destination).unwrap(), b"fresh");
        assert_eq!(updates.last(), Some(&(5, Some(5))));
        assert!(fs::read_dir(&dir)
            .unwrap()
            .all(|e| { !e.unwrap().file_name().to_string_lossy().ends_with(".part") }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn checksum_mismatch_keeps_destination_and_removes_part() {
        let port = spawn_server(|mut stream| {
            let _ = read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad")
                .unwrap();
        });
        let client = test_client(Some(Duration::from_secs(2)));
        let dir = temp_dir("checksum");
        let destination = dir.join("file.bin");
        fs::write(&destination, b"original").unwrap();
        let error = client
            .download_to_file(
                &format!("http://127.0.0.1:{port}/file.bin"),
                &destination,
                &DownloadSpec {
                    max_bytes: Some(1024),
                    exact_size: Some(3),
                    sha256: Some(crate::util::to_hex(&Sha256::digest(b"good"))),
                },
                &CancelHandle::new(),
                |_, _| {},
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::IntegrityFailure);
        assert_eq!(fs::read(&destination).unwrap(), b"original");
        assert!(fs::read_dir(&dir)
            .unwrap()
            .all(|e| { !e.unwrap().file_name().to_string_lossy().ends_with(".part") }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellation_interrupts_a_streaming_body() {
        let port = spawn_server(|mut stream| {
            let _ = read_request(&mut stream);
            let headers = b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n";
            if stream.write_all(headers).is_err() {
                return;
            }
            for _ in 0..1000 {
                if stream.write_all(&[b'x'; 1024]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        let client = test_client(Some(Duration::from_secs(2)));
        let dir = temp_dir("cancel");
        let destination = dir.join("file.bin");
        let cancel = CancelHandle::new();
        let trigger = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            trigger.cancel();
        });
        let started = Instant::now();
        let error = client
            .download_to_file(
                &format!("http://127.0.0.1:{port}/file.bin"),
                &destination,
                &DownloadSpec {
                    max_bytes: Some(200_000),
                    exact_size: Some(100_000),
                    sha256: None,
                },
                &cancel,
                |_, _| {},
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!destination.exists());
        assert!(fs::read_dir(&dir)
            .unwrap()
            .all(|e| { !e.unwrap().file_name().to_string_lossy().ends_with(".part") }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn follows_redirects() {
        let target_port = spawn_server(|mut stream| {
            let _ = read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone")
                .unwrap();
        });
        let redirect_port = spawn_server(move |mut stream| {
            let _ = read_request(&mut stream);
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/final\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{}\r\n",
                "redirect-body-is-longer-than-the-final-body"
            );
            let _ = stream.write_all(response.as_bytes());
        });
        let client = test_client(Some(Duration::from_secs(2)));
        let dir = temp_dir("redirect");
        let destination = dir.join("file.bin");
        client
            .download_to_file(
                &format!("http://127.0.0.1:{redirect_port}/start"),
                &destination,
                &DownloadSpec {
                    max_bytes: Some(1024),
                    exact_size: Some(4),
                    sha256: None,
                },
                &CancelHandle::new(),
                |_, _| {},
            )
            .unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"done");
        let _ = fs::remove_dir_all(dir);
    }
}
