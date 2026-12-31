//! Blocking facade over an async HTTP executor with true cancellation.
//!
//! The async runtime is owned by the client. Public methods block the calling
//! thread on that runtime; progress callbacks are invoked from that thread.
//! Every request polls the cancel handle while connecting, waiting, and
//! reading, and the total time budget covers the whole call (connect, headers,
//! retries, redirects, and body). File downloads use the budget as an idle
//! limit that is renewed whenever body bytes arrive.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::header::{
    HeaderMap, ACCEPT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, LOCATION, RANGE,
    RETRY_AFTER,
};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::runtime::Runtime;

use crate::cancel::CancelHandle;
use crate::config::{ProxyConfig, ProxyMode, TlsConfig};
use crate::content_encoding::ContentDecoder;
use crate::error::{Error, ErrorCode, ErrorPhase, Result};

#[cfg(test)]
static PART_COUNTER: AtomicU64 = AtomicU64::new(0);
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Callback for hop, redirect, response and retry trace events.
pub type HttpTraceCallback<'a> = &'a (dyn Fn(&str, serde_json::Value) + Send + Sync);

/// Removes credentials, query parameters and fragments for trace events.
fn trace_url(raw: &str) -> String {
    match reqwest::Url::parse(raw) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => raw.split(['?', '#']).next().unwrap_or(raw).to_string(),
    }
}

/// Two retries (three attempts) for transient failures.
const MAX_RETRIES: u32 = 2;
/// Ceiling for a server supplied `Retry-After` value.
const MAX_RETRY_AFTER_SECONDS: u64 = 3600;
/// A server supplied delay is never waited out for longer than this.
const RETRY_AFTER_WAIT_CAP_SECONDS: u64 = 10;
/// Base delay for exponential backoff without a `Retry-After` value.
const RETRY_BACKOFF_BASE_MS: u64 = 500;
const RETRY_BACKOFF_MAX_EXPONENT: u32 = 4;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_MAX_BODY_BYTES: u64 = 32 * 1024 * 1024;
const DEFAULT_MAX_FILE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
const DEFAULT_MAX_REDIRECTS: u32 = 8;

/// Bodies up to this size skip the low-speed floor.
const LOW_SPEED_EXEMPT_BYTES: u64 = 5 * 1024 * 1024;
/// The generic low-speed floor: 16 KiB/s over the window, with a 64 KiB floor.
const LOW_SPEED_MIN_BYTES: u64 = 64 * 1024;
const LOW_SPEED_BYTES_PER_SECOND: u64 = 16 * 1024;

/// Disk-space preflight keeps a reserve for files this API does not account
/// for plus a 10% allowance for overhead and simultaneous small writes.
const DISK_SPACE_RESERVE_BYTES: u64 = 512 * 1024 * 1024;
const DISK_SPACE_HEADROOM_DIVISOR: u64 = 10;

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

/// Report of the root certificates an [`HttpClient`] trusts.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct TlsTrustInfo {
    /// Roots loaded from the operating system trust store (Windows
    /// HKCU/LocalMachine ROOT and CA, macOS Keychain, Linux system store).
    pub native_roots: usize,
    /// Roots loaded from `TlsConfig::extra_root_certificates`.
    pub extra_roots: usize,
    /// Roots loaded from compatibility bundles (`NODESTONE_CA_BUNDLE`, the
    /// Windows module `nodestone-ca.pem`, `SSL_CERT_FILE`).
    pub legacy_roots: usize,
    /// Human-readable source labels.
    pub sources: Vec<String>,
    /// Non-fatal errors while reading the native store or compatibility files.
    pub errors: Vec<String>,
}

/// Full HTTP client configuration: a 10 s connect timeout, a 60 s total
/// request budget, a 32 MiB in-memory body limit, a 64 GiB file limit, and
/// at most 8 redirects.
#[derive(Debug, Clone)]
pub struct HttpSettings {
    /// User-Agent header value. `None` or blank uses `NodeStoneSDK/0.5`.
    pub user_agent: Option<String>,
    /// Connect timeout. Zero falls back to the request timeout (or 10 s).
    pub connect_timeout: Duration,
    /// Total budget for one call, including retries and redirects. `None` or
    /// zero disables the budget. Downloads renew it after headers and after
    /// every body chunk, turning it into an idle limit.
    pub request_timeout: Option<Duration>,
    /// Per-read socket timeout. `None` or zero disables it.
    pub read_timeout: Option<Duration>,
    /// Client-wide in-memory body limit. Zero disables it. `get_response` and
    /// `get` apply the smaller of this and their `max_bytes` argument.
    pub max_body_bytes: u64,
    /// Hard ceiling for a streamed file body. Zero disables it.
    pub max_file_bytes: u64,
    /// Maximum number of redirects followed for one request.
    pub max_redirects: u32,
    pub proxy: ProxyConfig,
    pub tls: TlsConfig,
    /// Resume interrupted file downloads from a stable partial file.
    pub resume: bool,
}

impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            user_agent: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: Some(DEFAULT_REQUEST_TIMEOUT),
            read_timeout: None,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            proxy: ProxyConfig::default(),
            tls: TlsConfig::default(),
            resume: true,
        }
    }
}

/// Shared HTTP client with its Tokio runtime.
#[derive(Clone)]
pub struct HttpClient {
    settings: Arc<CompiledSettings>,
    runtime: Arc<Runtime>,
    clients: Arc<Mutex<HashMap<Option<String>, Client>>>,
}

impl HttpClient {
    /// Builds a client with the platform TLS backend + native roots and default settings.
    pub fn new(user_agent: Option<&str>, read_timeout: Option<Duration>) -> Result<Self> {
        Self::with_config(
            user_agent,
            read_timeout,
            &ProxyConfig::default(),
            &TlsConfig::default(),
        )
    }

    /// Builds a client with explicit proxy and TLS settings and default
    /// timeouts and limits.
    pub fn with_config(
        user_agent: Option<&str>,
        read_timeout: Option<Duration>,
        proxy: &ProxyConfig,
        tls: &TlsConfig,
    ) -> Result<Self> {
        Self::with_settings(HttpSettings {
            user_agent: user_agent.map(str::to_string),
            read_timeout,
            proxy: proxy.clone(),
            tls: tls.clone(),
            ..HttpSettings::default()
        })
    }

    /// Builds a client from a full [`HttpSettings`] value.
    pub fn with_settings(settings: HttpSettings) -> Result<Self> {
        let proxy = compile_proxy(&settings.proxy)?;
        let mut trust = TlsTrustInfo::default();
        let mut root_certificates = load_native_root_certificates(&mut trust);
        trust.native_roots = root_certificates.len();
        let extra = load_extra_root_certificates(&settings.tls)?;
        trust.extra_roots = extra.len();
        if !extra.is_empty() {
            trust.sources.push("extra_root_certificates".to_string());
        }
        root_certificates.extend(extra);
        let (legacy, legacy_sources) = load_legacy_root_certificates();
        trust.legacy_roots = legacy.len();
        trust.sources.extend(legacy_sources);
        root_certificates.extend(legacy);
        let has_extra_roots = !settings.tls.extra_root_certificates.is_empty();
        let user_agent = settings
            .user_agent
            .as_deref()
            .filter(|agent| !agent.trim().is_empty())
            .unwrap_or("NodeStoneSDK/0.5")
            .to_string();
        let request_timeout = settings
            .request_timeout
            .filter(|timeout| !timeout.is_zero());
        let connect_timeout = if settings.connect_timeout.is_zero() {
            request_timeout.unwrap_or(DEFAULT_CONNECT_TIMEOUT)
        } else {
            settings.connect_timeout
        };
        let compiled = Arc::new(CompiledSettings {
            user_agent,
            connect_timeout,
            request_timeout,
            read_timeout: settings.read_timeout.filter(|timeout| !timeout.is_zero()),
            max_body_bytes: settings.max_body_bytes,
            max_file_bytes: settings.max_file_bytes,
            max_redirects: settings.max_redirects,
            proxy,
            root_certificates,
            resume: settings.resume,
            tls_trust: trust,
        });
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nodestone-http")
            .enable_all()
            .build()
            .map_err(|error| http_error(format!("cannot start HTTP runtime: {error}")))?;
        let direct = build_reqwest_client(&compiled, &HopProxy::Direct).map_err(|error| {
            if has_extra_roots {
                Error::new(
                    ErrorCode::InvalidArgument,
                    format!("cannot initialize HTTP client with extra root certificates: {error}"),
                )
            } else {
                http_error(format!("cannot initialize HTTP client: {error}"))
            }
        })?;
        let mut clients = HashMap::new();
        clients.insert(None, direct);
        if let CompiledProxy::Explicit { url, .. } = &compiled.proxy {
            let explicit = build_reqwest_client(&compiled, &HopProxy::Explicit(url.clone()))
                .map_err(|error| {
                    invalid_argument(format!("cannot initialize HTTP client with proxy: {error}"))
                })?;
            clients.insert(Some(url.as_str().to_string()), explicit);
        }
        Ok(HttpClient {
            settings: compiled,
            runtime: Arc::new(runtime),
            clients: Arc::new(Mutex::new(clients)),
        })
    }

    pub fn user_agent(&self) -> &str {
        &self.settings.user_agent
    }

    /// GETs a bounded body. Non-2xx responses are returned (with an empty
    /// body), not turned into errors, because different protocol layers assign
    /// them different codes. Retryable statuses are retried first.
    pub fn get_response(
        &self,
        url: &str,
        max_bytes: u64,
        cancel: &CancelHandle,
    ) -> Result<HttpResponse> {
        self.runtime
            .block_on(self.get_response_async(url, max_bytes, cancel))
    }

    /// Returns the root trust sources that were loaded for this client.
    pub fn tls_trust_info(&self) -> TlsTrustInfo {
        self.settings.tls_trust.clone()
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
    /// The temporary file is truncated on every new attempt (initial,
    /// redirect, retry), so a shorter response can never inherit an old prefix.
    /// The destination is replaced only after size and SHA-256 verification.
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
        self.download_to_file_traced(url, destination, spec, cancel, &mut on_progress, None)
    }

    /// Like [`Self::download_to_file`], but reports hop, redirect, response and
    /// retry events to `trace`. Used by the Client diagnostic sink.
    pub fn download_to_file_traced<F>(
        &self,
        url: &str,
        destination: &Path,
        spec: &DownloadSpec,
        cancel: &CancelHandle,
        mut on_progress: F,
        trace: Option<HttpTraceCallback<'_>>,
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
            trace,
        ))
    }

    fn client_for(&self, proxy: &HopProxy) -> std::result::Result<Client, String> {
        let key = match proxy {
            HopProxy::Direct => None,
            HopProxy::Explicit(url) => Some(url.as_str().to_string()),
        };
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = build_reqwest_client(&self.settings, proxy).map_err(|error| {
            if matches!(self.settings.proxy, CompiledProxy::Explicit { .. }) {
                format!("cannot initialize HTTP client with proxy: {error}")
            } else {
                format!("cannot initialize HTTP client: {error}")
            }
        })?;
        clients.insert(key, client.clone());
        Ok(client)
    }

    async fn get_response_async(
        &self,
        url: &str,
        max_bytes: u64,
        cancel: &CancelHandle,
    ) -> Result<HttpResponse> {
        let settings = Arc::clone(&self.settings);
        let mut current = parse_url(url)?;
        let mut deadlines =
            Deadlines::new(settings.request_timeout, settings.connect_timeout, false);
        let body_limit = effective_body_limit(max_bytes, settings.max_body_bytes);
        let mut retries = 0u32;
        let mut redirects = 0u32;
        let mut body = Vec::new();
        loop {
            body.clear();
            let send = self
                .send_hop(
                    reqwest::Method::GET,
                    &current,
                    &deadlines,
                    &settings,
                    cancel,
                    None,
                )
                .await;
            match send {
                SendHop::Cancelled => return Err(cancelled_error(url)),
                SendHop::Failed(detail) => {
                    if retries < MAX_RETRIES && retryable_transport(&detail) {
                        match wait_before_retry(retry_delay(None, retries), &deadlines, cancel)
                            .await
                        {
                            WaitOutcome::Cancelled => return Err(cancelled_error(url)),
                            WaitOutcome::NoBudget => {}
                            WaitOutcome::Ready => {
                                retries += 1;
                                deadlines.renew_connect(settings.connect_timeout);
                                continue;
                            }
                        }
                    }
                    return Err(transport_failure(url, &detail));
                }
                SendHop::Redirect(location) => {
                    if redirects >= settings.max_redirects {
                        return Err(source_unreachable(
                            format!(
                                "GET {url} failed: maximum ({}) redirects followed",
                                settings.max_redirects
                            ),
                            url,
                        ));
                    }
                    current = resolve_location(&current, &location)
                        .map_err(|detail| transport_failure(url, &detail))?;
                    redirects += 1;
                    continue;
                }
                SendHop::Response(mut response) => {
                    let status = response.status().as_u16();
                    let final_url = response.url().to_string();
                    if !(200..300).contains(&status) {
                        let retry_after = parse_retry_after(response.headers());
                        if retryable_status(status) && retries < MAX_RETRIES {
                            match wait_before_retry(
                                retry_delay(retry_after, retries),
                                &deadlines,
                                cancel,
                            )
                            .await
                            {
                                WaitOutcome::Cancelled => return Err(cancelled_error(url)),
                                WaitOutcome::NoBudget => {
                                    return Ok(HttpResponse {
                                        status,
                                        body: Vec::new(),
                                        final_url,
                                    });
                                }
                                WaitOutcome::Ready => {
                                    retries += 1;
                                    deadlines.renew_connect(settings.connect_timeout);
                                    continue;
                                }
                            }
                        }
                        return Ok(HttpResponse {
                            status,
                            body: Vec::new(),
                            final_url,
                        });
                    }
                    let mut decoder = match ContentDecoder::from_headers(response.headers()) {
                        Ok(decoder) => decoder,
                        Err(detail) => return Err(transport_failure(url, &detail)),
                    };
                    let body_result = read_body_memory(
                        &mut response,
                        &mut deadlines,
                        &mut body,
                        body_limit,
                        &mut decoder,
                        cancel,
                    )
                    .await;
                    match body_result {
                        BodyResult::Complete => {
                            return Ok(HttpResponse {
                                status,
                                body,
                                final_url,
                            });
                        }
                        BodyResult::Cancelled => return Err(cancelled_error(url)),
                        BodyResult::TooLarge(message) => {
                            return Err(Error::new(ErrorCode::IntegrityFailure, message)
                                .with_phase(ErrorPhase::Http)
                                .with_url(url));
                        }
                        BodyResult::Failed(detail) => {
                            if retries < MAX_RETRIES && retryable_transport(&detail) {
                                match wait_before_retry(
                                    retry_delay(None, retries),
                                    &deadlines,
                                    cancel,
                                )
                                .await
                                {
                                    WaitOutcome::Cancelled => return Err(cancelled_error(url)),
                                    WaitOutcome::NoBudget => {}
                                    WaitOutcome::Ready => {
                                        retries += 1;
                                        deadlines.renew_connect(settings.connect_timeout);
                                        continue;
                                    }
                                }
                            }
                            return Err(transport_failure(url, &detail));
                        }
                        BodyResult::SinkStopped => {
                            return Err(transport_failure(url, "receiving the response body"));
                        }
                    }
                }
            }
        }
    }

    async fn download_to_file_async<F>(
        &self,
        url: &str,
        destination: &Path,
        spec: &DownloadSpec,
        cancel: &CancelHandle,
        on_progress: &mut F,
        trace: Option<HttpTraceCallback<'_>>,
    ) -> Result<u64>
    where
        F: FnMut(u64, Option<u64>),
    {
        let settings = Arc::clone(&self.settings);
        let original = parse_url(url)?;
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
        let part = part_path(destination)?;
        let meta_path = part_meta_path(&part);
        let spec_limit = match (spec.max_bytes, spec.exact_size) {
            (Some(max), Some(exact)) => max.min(exact),
            (Some(max), None) => max,
            (None, Some(exact)) => exact,
            (None, None) => 0,
        };
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part)
            .map_err(|error| io_error(&part, error))?;
        let mut state = DownloadState::new(
            file,
            on_progress,
            spec.exact_size,
            spec_limit,
            settings.max_file_bytes,
        );
        let mut etag: Option<String> = None;
        let mut last_modified: Option<String> = None;
        let mut total: Option<u64> = None;
        let mut resumed = false;
        if settings.resume {
            if let Some(meta) = read_resume_meta(&meta_path, spec, &part) {
                if state.resume_at(&part, meta.written, meta.total).is_ok() {
                    etag = meta.etag.clone();
                    last_modified = meta.last_modified.clone();
                    total = meta.total.or(spec.exact_size);
                    resumed = true;
                }
            }
        }
        if !resumed {
            let _ = fs::remove_file(&meta_path);
            state.reset(&part)?;
        }
        let mut current = original.clone();
        let mut deadlines =
            Deadlines::new(settings.request_timeout, settings.connect_timeout, true);
        let mut retries = 0u32;
        let mut integrity_retry_used = false;

        'download: loop {
            'attempts: loop {
                let resume_from = if settings.resume { state.written } else { 0 };
                let validator = etag.clone().or_else(|| last_modified.clone());
                let range = (resume_from > 0 && validator.is_some())
                    .then(|| (resume_from, validator.clone().unwrap_or_default()));
                let mut redirects = 0u32;
                let mut response = loop {
                    if let Some(trace) = trace {
                        trace(
                            "http_hop_start",
                            serde_json::json!({
                                "url": trace_url(current.as_str()),
                                "retries": retries,
                                "redirects": redirects,
                                "resume_offset": range.as_ref().map(|(offset, _)| *offset).unwrap_or(0),
                                "resumable": settings.resume,
                            }),
                        );
                    }
                    match self
                        .send_hop(
                            reqwest::Method::GET,
                            &current,
                            &deadlines,
                            &settings,
                            cancel,
                            range.clone(),
                        )
                        .await
                    {
                        SendHop::Cancelled => {
                            cleanup_download(&mut state, &part);
                            return Err(cancelled_error(url));
                        }
                        SendHop::Failed(detail) => {
                            if retries < MAX_RETRIES && retryable_transport(&detail) {
                                match wait_before_retry(
                                    retry_delay(None, retries),
                                    &deadlines,
                                    cancel,
                                )
                                .await
                                {
                                    WaitOutcome::Cancelled => {
                                        cleanup_download(&mut state, &part);
                                        return Err(cancelled_error(url));
                                    }
                                    WaitOutcome::NoBudget => {}
                                    WaitOutcome::Ready => {
                                        if let Some(trace) = trace {
                                            trace(
                                                "http_retry",
                                                serde_json::json!({
                                                    "reason": "transport",
                                                    "detail": detail,
                                                    "delay_ms": retry_delay(None, retries).as_millis() as u64,
                                                    "next_retry": retries + 1,
                                                    "url": trace_url(current.as_str()),
                                                }),
                                            );
                                        }
                                        retries += 1;
                                        deadlines.renew_connect(settings.connect_timeout);
                                        current = original.clone();
                                        continue 'attempts;
                                    }
                                }
                            }
                            return Err(finish_resumable_failure(
                                &mut state,
                                &part,
                                &meta_path,
                                &original,
                                &etag,
                                &last_modified,
                                total,
                                spec,
                                transport_failure(url, &detail),
                            ));
                        }
                        SendHop::Redirect(location) => {
                            deadlines.refresh_total();
                            if redirects >= settings.max_redirects {
                                cleanup_download(&mut state, &part);
                                return Err(source_unreachable(
                                    format!(
                                        "GET {url} failed: maximum ({}) redirects followed",
                                        settings.max_redirects
                                    ),
                                    url,
                                ));
                            }
                            match resolve_location(&current, &location) {
                                Ok(next) => {
                                    if let Some(trace) = trace {
                                        trace(
                                            "http_redirect",
                                            serde_json::json!({
                                                "from": trace_url(current.as_str()),
                                                "to": trace_url(next.as_str()),
                                                "redirects": redirects + 1,
                                            }),
                                        );
                                    }
                                    current = next;
                                    redirects += 1;
                                    continue;
                                }
                                Err(detail) => {
                                    cleanup_download(&mut state, &part);
                                    return Err(transport_failure(url, &detail));
                                }
                            }
                        }
                        SendHop::Response(response) => {
                            deadlines.refresh_total();
                            let status = response.status().as_u16();
                            if let Some(trace) = trace {
                                trace(
                                    "http_response",
                                    serde_json::json!({
                                        "url": trace_url(current.as_str()),
                                        "status": status,
                                    }),
                                );
                            }
                            if status == 206 && range.is_some() {
                                match parse_content_range_start(response.headers()) {
                                    Some(start) if start == resume_from => {
                                        if let Some(full) =
                                            parse_content_range_total(response.headers())
                                        {
                                            if full > 0 {
                                                total = Some(full);
                                            }
                                        }
                                        break response;
                                    }
                                    _ => {
                                        drop(response);
                                        cleanup_download(&mut state, &part);
                                        state.reset(&part)?;
                                        etag = None;
                                        last_modified = None;
                                        total = spec.exact_size;
                                        continue 'download;
                                    }
                                }
                            }
                            if status == 416 && range.is_some() {
                                drop(response);
                                cleanup_download(&mut state, &part);
                                state.reset(&part)?;
                                etag = None;
                                last_modified = None;
                                total = spec.exact_size;
                                current = original.clone();
                                continue 'download;
                            }
                            if !(200..300).contains(&status) {
                                let retry_after = parse_retry_after(response.headers());
                                if retryable_status(status) && retries < MAX_RETRIES {
                                    drop(response);
                                    match wait_before_retry(
                                        retry_delay(retry_after, retries),
                                        &deadlines,
                                        cancel,
                                    )
                                    .await
                                    {
                                        WaitOutcome::Cancelled => {
                                            cleanup_download(&mut state, &part);
                                            return Err(cancelled_error(url));
                                        }
                                        WaitOutcome::NoBudget => {}
                                        WaitOutcome::Ready => {
                                            if let Some(trace) = trace {
                                                trace(
                                                    "http_retry",
                                                    serde_json::json!({
                                                        "reason": "status",
                                                        "status": status,
                                                        "retry_after_seconds": retry_after,
                                                        "delay_ms": retry_delay(retry_after, retries).as_millis() as u64,
                                                        "next_retry": retries + 1,
                                                        "url": trace_url(current.as_str()),
                                                    }),
                                                );
                                            }
                                            retries += 1;
                                            deadlines.renew_connect(settings.connect_timeout);
                                            current = original.clone();
                                            continue 'attempts;
                                        }
                                    }
                                }
                                return Err(finish_resumable_failure(
                                    &mut state,
                                    &part,
                                    &meta_path,
                                    &original,
                                    &etag,
                                    &last_modified,
                                    total,
                                    spec,
                                    http_status_error(url, status),
                                ));
                            }
                            if status != 206 {
                                // A full response replaces any cached partial file.
                                if state.written > 0 || range.is_some() {
                                    state.reset(&part)?;
                                }
                                let (response_etag, response_modified) =
                                    response_validators(response.headers());
                                etag = response_etag;
                                last_modified = response_modified;
                                total = response
                                    .content_length()
                                    .map(|length| length + state.written);
                            } else {
                                let (response_etag, response_modified) =
                                    response_validators(response.headers());
                                if etag.is_none() {
                                    etag = response_etag;
                                }
                                if last_modified.is_none() {
                                    last_modified = response_modified;
                                }
                                if total.is_none() {
                                    total = response
                                        .content_length()
                                        .map(|length| length + state.written);
                                }
                            }
                            break response;
                        }
                    }
                };

                let status = response.status().as_u16();
                let announced = response.content_length();
                let mut decoder = match ContentDecoder::from_headers(response.headers()) {
                    Ok(decoder) => decoder,
                    Err(detail) => {
                        cleanup_download(&mut state, &part);
                        return Err(transport_failure(url, &detail));
                    }
                };
                if status == 206 && decoder.active() {
                    cleanup_download(&mut state, &part);
                    return Err(source_unreachable(
                        format!("GET {url} returned encoded partial content"),
                        url,
                    ));
                }
                if decoder.active() {
                    total = spec.exact_size;
                }
                let expected_final = total
                    .or(spec.exact_size)
                    .or_else(|| announced.map(|length| length + state.written));
                if !decoder.active() && spec_limit > 0 {
                    if let Some(final_total) = expected_final {
                        if final_total > spec_limit {
                            cleanup_download(&mut state, &part);
                            return Err(Error::new(
                                ErrorCode::IntegrityFailure,
                                format!(
                                "response from {url} is {final_total} bytes, limit is {spec_limit}"
                            ),
                            )
                            .with_phase(ErrorPhase::Http)
                            .with_url(url));
                        }
                    }
                }
                if let Some(final_total) = expected_final {
                    if let Some(error) =
                        check_free_space(destination, final_total.saturating_sub(state.written))
                    {
                        cleanup_download(&mut state, &part);
                        return Err(error);
                    }
                }
                state.announced = if decoder.active() { None } else { announced };
                state.total_hint = expected_final.or(spec.exact_size);
                if settings.resume && !decoder.active() {
                    let _ = write_resume_meta(
                        &meta_path,
                        &original,
                        &etag,
                        &last_modified,
                        total.or(expected_final),
                        &state,
                        spec,
                    );
                }
                (state.on_progress)(state.written, state.total_hint);

                let body_result = read_body_download(
                    &mut response,
                    &mut deadlines,
                    &mut state,
                    &mut decoder,
                    cancel,
                )
                .await;
                if settings.resume && state.written > 0 {
                    let _ = write_resume_meta(
                        &meta_path,
                        &original,
                        &etag,
                        &last_modified,
                        total.or(expected_final),
                        &state,
                        spec,
                    );
                }
                match body_result {
                    BodyResult::Complete => {
                        if !decoder.active() {
                            if let Some(expected) = expected_final {
                                if state.written < expected {
                                    let written = state.written;
                                    return Err(finish_resumable_failure(
                                        &mut state,
                                        &part,
                                        &meta_path,
                                        &original,
                                        &etag,
                                        &last_modified,
                                        total,
                                        spec,
                                        source_unreachable(
                                            format!(
                                            "GET {url} ended after {written} of {expected} bytes"
                                        ),
                                            url,
                                        ),
                                    ));
                                }
                            }
                        }
                        break 'attempts;
                    }
                    BodyResult::Cancelled => {
                        cleanup_download(&mut state, &part);
                        return Err(cancelled_error(url));
                    }
                    BodyResult::TooLarge(message) => {
                        cleanup_download(&mut state, &part);
                        return Err(Error::new(ErrorCode::IntegrityFailure, message)
                            .with_phase(ErrorPhase::Http)
                            .with_url(url));
                    }
                    BodyResult::SinkStopped => {
                        if state.write_failed {
                            let error = state.write_error.take().unwrap_or_else(|| {
                                std::io::Error::other("write to the partial file failed")
                            });
                            cleanup_download(&mut state, &part);
                            return Err(download_write_error(&part, error));
                        }
                        if state.spec_limit_exceeded {
                            let limit = spec_limit;
                            cleanup_download(&mut state, &part);
                            return Err(Error::new(
                                ErrorCode::IntegrityFailure,
                                format!("{url} exceeded the allowed size of {limit} bytes"),
                            )
                            .with_phase(ErrorPhase::Http)
                            .with_url(url));
                        }
                        if state.oversized {
                            let written = state.written;
                            let announced = state.announced.unwrap_or(0) > 0;
                            cleanup_download(&mut state, &part);
                            return Err(source_unreachable(
                                format!(
                                    "GET {url} sent more than the {}; stopped at {written} bytes",
                                    if announced {
                                        "announced length"
                                    } else {
                                        "accepted maximum"
                                    }
                                ),
                                url,
                            ));
                        }
                        cleanup_download(&mut state, &part);
                        return Err(cancelled_error(url));
                    }
                    BodyResult::Failed(detail) => {
                        if retries < MAX_RETRIES && retryable_transport(&detail) {
                            match wait_before_retry(retry_delay(None, retries), &deadlines, cancel)
                                .await
                            {
                                WaitOutcome::Cancelled => {
                                    cleanup_download(&mut state, &part);
                                    return Err(cancelled_error(url));
                                }
                                WaitOutcome::NoBudget => {}
                                WaitOutcome::Ready => {
                                    if let Some(trace) = trace {
                                        trace(
                                            "http_retry",
                                            serde_json::json!({
                                                "reason": "body",
                                                "detail": detail,
                                                "delay_ms": retry_delay(None, retries).as_millis() as u64,
                                                "next_retry": retries + 1,
                                                "url": trace_url(current.as_str()),
                                            }),
                                        );
                                    }
                                    retries += 1;
                                    deadlines.renew_connect(settings.connect_timeout);
                                    current = original.clone();
                                    continue 'attempts;
                                }
                            }
                        }
                        return Err(finish_resumable_failure(
                            &mut state,
                            &part,
                            &meta_path,
                            &original,
                            &etag,
                            &last_modified,
                            total,
                            spec,
                            transport_failure(url, &detail),
                        ));
                    }
                }
            }

            // Verify the complete file; one integrity failure gets a fresh retry.
            let written = state.written;
            let mut verify_error: Option<Error> = None;
            if let Some(expected) = spec.exact_size {
                if written != expected {
                    verify_error = Some(
                        Error::new(
                            ErrorCode::IntegrityFailure,
                            format!("{url} delivered {written} bytes, expected {expected}"),
                        )
                        .with_phase(ErrorPhase::Verify)
                        .with_url(url),
                    );
                }
            }
            if verify_error.is_none() {
                if let Some(expected) = &spec.sha256 {
                    let hasher = std::mem::replace(&mut state.hasher, Sha256::new());
                    let actual = crate::util::to_hex(&hasher.finalize());
                    if !actual.eq_ignore_ascii_case(expected) {
                        verify_error = Some(
                            Error::new(
                                ErrorCode::IntegrityFailure,
                                format!("{url} hashed to {actual}, expected SHA-256 {expected}"),
                            )
                            .with_phase(ErrorPhase::Verify)
                            .with_url(url),
                        );
                    }
                }
            }
            if let Some(error) = verify_error {
                cleanup_download(&mut state, &part);
                let _ = fs::remove_file(&meta_path);
                if !integrity_retry_used {
                    integrity_retry_used = true;
                    if let Some(trace) = trace {
                        trace(
                            "http_retry",
                            serde_json::json!({
                                "reason": "integrity",
                                "detail": error.to_string(),
                                "delay_ms": 0,
                                "next_retry": 1,
                                "url": trace_url(current.as_str()),
                            }),
                        );
                    }
                    state.reset(&part)?;
                    etag = None;
                    last_modified = None;
                    total = spec.exact_size;
                    retries = 0;
                    current = original.clone();
                    continue 'download;
                }
                return Err(error);
            }
            let mut file = match state.file.take() {
                Some(file) => file,
                None => {
                    cleanup_download(&mut state, &part);
                    return Err(Error::new(
                        ErrorCode::StorageFailure,
                        format!("partial file {} was closed unexpectedly", part.display()),
                    )
                    .with_phase(ErrorPhase::Io));
                }
            };
            if let Err(error) = file.flush().and_then(|_| file.sync_all()) {
                drop(file);
                cleanup_download(&mut state, &part);
                return Err(io_error(&part, error));
            }
            drop(file);
            if let Err(error) = fs::rename(&part, destination) {
                cleanup_download(&mut state, &part);
                return Err(io_error(destination, error));
            }
            let _ = fs::remove_file(&meta_path);
            sync_parent(parent);
            return Ok(written);
        }
    }

    async fn send_hop(
        &self,
        method: reqwest::Method,
        url: &Url,
        deadlines: &Deadlines,
        settings: &CompiledSettings,
        cancel: &CancelHandle,
        range: Option<(u64, String)>,
    ) -> SendHop {
        let proxy = match decide_proxy(settings, url) {
            Ok(proxy) => proxy,
            Err(detail) => return SendHop::Failed(detail),
        };
        let client = match self.client_for(&proxy) {
            Ok(client) => client,
            Err(detail) => return SendHop::Failed(detail),
        };
        let mut request = client
            .request(method, url.clone())
            .header(ACCEPT_ENCODING, "gzip, deflate");
        if let Some((start, validator)) = range {
            request = request
                .header(RANGE, format!("bytes={start}-"))
                .header(IF_RANGE, validator);
        }
        let request = request.send();
        tokio::pin!(request);
        let deadline = earliest_deadline(deadlines.connect, deadlines.total);
        let timed = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
        tokio::pin!(timed);
        let response = tokio::select! {
            biased;
            _ = cancellation_watcher(cancel) => return SendHop::Cancelled,
            _ = &mut timed => {
                let detail = match deadlines.total {
                    Some(total) if total < deadlines.connect => "reading the response header timed out",
                    _ => "resolving or connecting to the host timed out",
                };
                return SendHop::Failed(detail.to_string());
            }
            result = &mut request => match result {
                Ok(response) => response,
                Err(error) => {
                    if cancel.is_cancelled() {
                        return SendHop::Cancelled;
                    }
                    return SendHop::Failed(describe_send_error(&error));
                }
            },
        };
        let status = response.status().as_u16();
        if is_redirect_status(status) {
            if let Some(location) = response.headers().get(LOCATION) {
                return match location.to_str() {
                    Ok(location) => SendHop::Redirect(location.to_string()),
                    Err(_) => SendHop::Failed("invalid redirect location".to_string()),
                };
            }
        }
        SendHop::Response(response)
    }
}

#[derive(Clone)]
enum CompiledProxy {
    Auto,
    Disabled,
    Explicit { url: Url, no_proxy: Option<String> },
}

enum HopProxy {
    Direct,
    Explicit(Url),
}

struct CompiledSettings {
    user_agent: String,
    connect_timeout: Duration,
    request_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
    max_body_bytes: u64,
    max_file_bytes: u64,
    max_redirects: u32,
    proxy: CompiledProxy,
    root_certificates: Vec<reqwest::Certificate>,
    resume: bool,
    tls_trust: TlsTrustInfo,
}

enum SendHop {
    Response(Response),
    Redirect(String),
    Failed(String),
    Cancelled,
}

#[derive(Clone, Copy)]
struct Deadlines {
    total: Option<Instant>,
    connect: Instant,
    total_timeout: Option<Duration>,
    idle_body: bool,
}

impl Deadlines {
    fn new(total_timeout: Option<Duration>, connect_timeout: Duration, idle_body: bool) -> Self {
        let now = Instant::now();
        let total_timeout = total_timeout.filter(|timeout| !timeout.is_zero());
        Self {
            total: total_timeout.map(|timeout| add_duration(now, timeout)),
            connect: add_duration(now, connect_timeout),
            total_timeout,
            idle_body,
        }
    }

    fn renew_connect(&mut self, connect_timeout: Duration) {
        self.connect = add_duration(Instant::now(), connect_timeout);
    }

    fn refresh_total(&mut self) {
        if self.idle_body {
            if let Some(timeout) = self.total_timeout {
                self.total = Some(add_duration(Instant::now(), timeout));
            }
        }
    }
}

fn add_duration(start: Instant, duration: Duration) -> Instant {
    start
        .checked_add(duration)
        .unwrap_or_else(|| start + Duration::from_secs(365 * 24 * 3600))
}

fn earliest_deadline(connect: Instant, total: Option<Instant>) -> Instant {
    match total {
        Some(total) if total < connect => total,
        _ => connect,
    }
}

enum WaitOutcome {
    Ready,
    NoBudget,
    Cancelled,
}

async fn wait_before_retry(
    delay: Duration,
    deadlines: &Deadlines,
    cancel: &CancelHandle,
) -> WaitOutcome {
    let now = Instant::now();
    if let Some(total) = deadlines.total {
        if add_duration(now, delay) >= total {
            return WaitOutcome::NoBudget;
        }
    }
    let end = add_duration(now, delay);
    loop {
        if cancel.is_cancelled() {
            return WaitOutcome::Cancelled;
        }
        let now = Instant::now();
        if now >= end {
            return WaitOutcome::Ready;
        }
        let remaining = end - now;
        tokio::time::sleep(remaining.min(CANCEL_POLL)).await;
    }
}

async fn cancellation_watcher(cancel: &CancelHandle) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

async fn sleep_until_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(instant) => {
            tokio::time::sleep_until(tokio::time::Instant::from_std(instant)).await;
        }
        None => std::future::pending::<()>().await,
    }
}

enum BodyResult {
    Complete,
    Failed(String),
    SinkStopped,
    Cancelled,
    TooLarge(String),
}

struct DownloadState<'a, F: FnMut(u64, Option<u64>)> {
    file: Option<File>,
    on_progress: &'a mut F,
    exact_hint: Option<u64>,
    announced: Option<u64>,
    total_hint: Option<u64>,
    written: u64,
    spec_limit: u64,
    spec_limit_exceeded: bool,
    hard_limit: u64,
    oversized: bool,
    write_failed: bool,
    write_error: Option<std::io::Error>,
    cancelled: bool,
    hasher: Sha256,
}

impl<'a, F: FnMut(u64, Option<u64>)> DownloadState<'a, F> {
    fn new(
        file: File,
        on_progress: &'a mut F,
        exact_hint: Option<u64>,
        spec_limit: u64,
        hard_limit: u64,
    ) -> Self {
        Self {
            file: Some(file),
            on_progress,
            exact_hint,
            announced: None,
            total_hint: exact_hint,
            written: 0,
            spec_limit,
            spec_limit_exceeded: false,
            hard_limit,
            oversized: false,
            write_failed: false,
            write_error: None,
            cancelled: false,
            hasher: Sha256::new(),
        }
    }

    fn reset(&mut self, part: &Path) -> Result<()> {
        self.file = None;
        let file = open_download_file(part)?;
        self.file = Some(file);
        self.announced = None;
        self.total_hint = self.exact_hint;
        self.written = 0;
        self.spec_limit_exceeded = false;
        self.oversized = false;
        self.write_failed = false;
        self.write_error = None;
        self.cancelled = false;
        self.hasher = Sha256::new();
        Ok(())
    }

    fn resume_at(&mut self, part: &Path, written: u64, total: Option<u64>) -> Result<()> {
        self.file = None;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(part)
            .map_err(|error| io_error(part, error))?;
        file.seek(SeekFrom::End(0))
            .map_err(|error| io_error(part, error))?;
        let hasher = hash_file_prefix(part)?;
        self.file = Some(file);
        self.hasher = hasher;
        self.written = written;
        self.announced = None;
        self.total_hint = total;
        self.spec_limit_exceeded = false;
        self.oversized = false;
        self.write_failed = false;
        self.write_error = None;
        self.cancelled = false;
        Ok(())
    }

    fn feed(&mut self, chunk: &[u8]) {
        let Some(file) = self.file.as_mut() else {
            self.write_failed = true;
            self.write_error = Some(std::io::Error::other("partial file is closed"));
            return;
        };
        if let Err(error) = file.write_all(chunk) {
            self.write_failed = true;
            self.write_error = Some(error);
            return;
        }
        self.written = self.written.saturating_add(chunk.len() as u64);
        if self.spec_limit > 0 && self.written > self.spec_limit {
            self.spec_limit_exceeded = true;
            return;
        }
        if self.hard_limit > 0 && self.written > self.hard_limit {
            self.oversized = true;
            return;
        }
        self.hasher.update(chunk);
        (self.on_progress)(self.written, self.total_hint);
    }
}

fn cleanup_download<F: FnMut(u64, Option<u64>)>(state: &mut DownloadState<'_, F>, part: &Path) {
    state.file = None;
    let _ = fs::remove_file(part);
    let _ = fs::remove_file(part_meta_path(part));
}

fn hash_file_prefix(part: &Path) -> Result<Sha256> {
    let mut file = File::open(part).map_err(|error| io_error(part, error))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| io_error(part, error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher)
}

enum ChunkOutcome {
    Chunk(Vec<u8>),
    End,
    Failed(String),
    Cancelled,
}

async fn next_body_chunk(
    response: &mut Response,
    deadlines: &mut Deadlines,
    cancel: &CancelHandle,
) -> ChunkOutcome {
    if cancel.is_cancelled() {
        return ChunkOutcome::Cancelled;
    }
    let deadline_future = sleep_until_deadline(deadlines.total);
    tokio::pin!(deadline_future);
    let next = tokio::select! {
        biased;
        _ = cancellation_watcher(cancel) => return ChunkOutcome::Cancelled,
        _ = &mut deadline_future => return ChunkOutcome::Failed("receiving the response body timed out".to_string()),
        result = response.chunk() => result,
    };
    match next {
        Ok(Some(chunk)) => ChunkOutcome::Chunk(chunk.to_vec()),
        Ok(None) => ChunkOutcome::End,
        Err(error) => {
            if cancel.is_cancelled() {
                ChunkOutcome::Cancelled
            } else if error.is_timeout() {
                ChunkOutcome::Failed("receiving the response body timed out".to_string())
            } else {
                ChunkOutcome::Failed(format!("receiving the response body: {error}"))
            }
        }
    }
}

async fn read_body_memory(
    response: &mut Response,
    deadlines: &mut Deadlines,
    body: &mut Vec<u8>,
    limit: u64,
    decoder: &mut ContentDecoder,
    cancel: &CancelHandle,
) -> BodyResult {
    let announced = response.content_length();
    let decoding = decoder.active();
    if limit > 0 {
        if let Some(length) = announced {
            if length > limit {
                return BodyResult::TooLarge(format!(
                    "the response declares {length} bytes, over the configured limit of {limit} bytes"
                ));
            }
        }
    }
    if response.status() == 204 || response.status() == 304 || announced == Some(0) {
        return BodyResult::Complete;
    }
    let mut received = 0u64;
    let mut window_start = Instant::now();
    let mut window_bytes = 0u64;
    loop {
        match next_body_chunk(response, deadlines, cancel).await {
            ChunkOutcome::Chunk(chunk) => {
                if chunk.is_empty() {
                    continue;
                }
                received = received.saturating_add(chunk.len() as u64);
                if decoding {
                    let mut decoded = Vec::new();
                    if let Err(detail) = decoder.push(&chunk, &mut decoded) {
                        return BodyResult::Failed(detail);
                    }
                    if limit > 0 && body.len().saturating_add(decoded.len()) as u64 > limit {
                        return BodyResult::TooLarge(format!(
                            "the decoded body is larger than the configured limit of {limit} bytes"
                        ));
                    }
                    body.extend_from_slice(&decoded);
                } else {
                    if limit > 0 && received > limit {
                        return BodyResult::TooLarge(format!(
                            "the response is larger than the configured limit of {limit} bytes"
                        ));
                    }
                    body.extend_from_slice(&chunk);
                }
                if let Err(detail) = check_low_speed(
                    if decoding { None } else { announced },
                    received,
                    &mut window_start,
                    &mut window_bytes,
                    deadlines.total_timeout,
                ) {
                    return BodyResult::Failed(detail);
                }
            }
            ChunkOutcome::End => break,
            ChunkOutcome::Failed(detail) => return BodyResult::Failed(detail),
            ChunkOutcome::Cancelled => return BodyResult::Cancelled,
        }
    }
    if decoding {
        let mut decoded = Vec::new();
        if let Err(detail) = decoder.finish(&mut decoded) {
            return BodyResult::Failed(detail);
        }
        if limit > 0 && body.len().saturating_add(decoded.len()) as u64 > limit {
            return BodyResult::TooLarge(format!(
                "the decoded body is larger than the configured limit of {limit} bytes"
            ));
        }
        body.extend_from_slice(&decoded);
    } else if let Some(expected) = announced {
        if received < expected {
            return BodyResult::Failed(format!(
                "receiving the response body: the body ended after {received} of {expected} bytes"
            ));
        }
    }
    BodyResult::Complete
}

async fn read_body_download<F: FnMut(u64, Option<u64>)>(
    response: &mut Response,
    deadlines: &mut Deadlines,
    state: &mut DownloadState<'_, F>,
    decoder: &mut ContentDecoder,
    cancel: &CancelHandle,
) -> BodyResult {
    let announced = response.content_length();
    let decoding = decoder.active();
    if decoding {
        state.announced = None;
        if state.total_hint.is_none() {
            state.total_hint = state.exact_hint;
        }
    } else {
        state.announced = announced;
        if state.total_hint.is_none() {
            state.total_hint = announced.or(state.exact_hint);
        }
    }
    if response.status() == 204 || response.status() == 304 || announced == Some(0) {
        return BodyResult::Complete;
    }
    let mut received = 0u64;
    let mut window_start = Instant::now();
    let mut window_bytes = 0u64;
    loop {
        match next_body_chunk(response, deadlines, cancel).await {
            ChunkOutcome::Chunk(chunk) => {
                if chunk.is_empty() {
                    continue;
                }
                received = received.saturating_add(chunk.len() as u64);
                if decoding {
                    let mut decoded = Vec::new();
                    if let Err(detail) = decoder.push(&chunk, &mut decoded) {
                        return BodyResult::Failed(detail);
                    }
                    if !decoded.is_empty() {
                        state.feed(&decoded);
                    }
                } else {
                    state.feed(&chunk);
                }
                if state.write_failed
                    || state.spec_limit_exceeded
                    || state.oversized
                    || state.cancelled
                {
                    return BodyResult::SinkStopped;
                }
                if let Err(detail) = check_low_speed(
                    state.announced,
                    received,
                    &mut window_start,
                    &mut window_bytes,
                    deadlines.total_timeout,
                ) {
                    return BodyResult::Failed(detail);
                }
                deadlines.refresh_total();
            }
            ChunkOutcome::End => break,
            ChunkOutcome::Failed(detail) => return BodyResult::Failed(detail),
            ChunkOutcome::Cancelled => return BodyResult::Cancelled,
        }
    }
    if decoding {
        let mut decoded = Vec::new();
        if let Err(detail) = decoder.finish(&mut decoded) {
            return BodyResult::Failed(detail);
        }
        if !decoded.is_empty() {
            state.feed(&decoded);
            if state.write_failed || state.spec_limit_exceeded || state.oversized || state.cancelled
            {
                return BodyResult::SinkStopped;
            }
        }
    } else if let Some(expected) = announced {
        if received < expected {
            return BodyResult::Failed(format!(
                "receiving the response body: the body ended after {received} of {expected} bytes"
            ));
        }
    }
    BodyResult::Complete
}

fn check_low_speed(
    announced: Option<u64>,
    received: u64,
    window_start: &mut Instant,
    window_bytes: &mut u64,
    total_timeout: Option<Duration>,
) -> std::result::Result<(), String> {
    let Some(timeout) = total_timeout else {
        return Ok(());
    };
    if timeout.is_zero() {
        return Ok(());
    }
    if let Some(total) = announced {
        if total > 0 && total <= LOW_SPEED_EXEMPT_BYTES {
            return Ok(());
        }
    }
    let elapsed = window_start.elapsed();
    let elapsed_seconds = elapsed.as_secs_f64();
    if elapsed_seconds < timeout.as_secs_f64() {
        return Ok(());
    }
    let gained = received.saturating_sub(*window_bytes);
    let needed =
        LOW_SPEED_MIN_BYTES.max((LOW_SPEED_BYTES_PER_SECOND as f64 * elapsed_seconds) as u64);
    if gained >= needed {
        *window_start = Instant::now();
        *window_bytes = received;
        return Ok(());
    }
    Err(format!(
        "the transfer received {gained} bytes in {} s, below the low-speed floor of {needed} bytes",
        elapsed.as_secs()
    ))
}

fn parse_url(url: &str) -> Result<Url> {
    let parsed = Url::parse(url).map_err(|error| {
        Error::new(
            ErrorCode::InvalidArgument,
            format!("invalid URL '{url}': {error}"),
        )
    })?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        scheme => Err(Error::new(
            ErrorCode::InvalidArgument,
            format!("unsupported URL scheme '{scheme}' in '{url}'"),
        )),
    }
}

fn resolve_location(base: &Url, location: &str) -> std::result::Result<Url, String> {
    let target = location.trim();
    if target.is_empty() {
        return Ok(base.clone());
    }
    let joined = base
        .join(target)
        .map_err(|error| format!("invalid redirect location '{location}': {error}"))?;
    match joined.scheme() {
        "http" | "https" => Ok(joined),
        scheme => Err(format!(
            "unsupported redirect scheme '{scheme}' in '{location}'"
        )),
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn retryable_status(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

fn retryable_transport(detail: &str) -> bool {
    if detail.starts_with("TLS handshake failed permanently") {
        return false;
    }
    // A TLS handshake interrupted by the network (EOF, reset, timeout) is
    // transient. Certificate and protocol failures are classified as
    // permanent by `describe_send_error` and never reach this branch.
    if detail.starts_with("TLS handshake failed") {
        return true;
    }
    const PREFIXES: [&str; 5] = [
        "resolving ",
        "connecting to ",
        "sending the request",
        "reading the response header",
        "receiving the response body",
    ];
    PREFIXES.iter().any(|prefix| detail.starts_with(prefix))
}

fn retry_delay(retry_after: Option<u64>, attempt: u32) -> Duration {
    if let Some(seconds) = retry_after {
        return Duration::from_secs(seconds.min(RETRY_AFTER_WAIT_CAP_SECONDS));
    }
    let exponent = attempt.min(RETRY_BACKOFF_MAX_EXPONENT);
    Duration::from_millis(RETRY_BACKOFF_BASE_MS << exponent)
}

fn parse_retry_after(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?;
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        let seconds = text.parse::<u64>().unwrap_or(u64::MAX);
        return Some(seconds.min(MAX_RETRY_AFTER_SECONDS));
    }
    let timestamp = parse_http_date(text)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let seconds = timestamp.saturating_sub(now);
    Some(seconds.min(MAX_RETRY_AFTER_SECONDS))
}

/// Parses an IMF-fixdate value such as `Sun, 06 Nov 1994 08:49:37 GMT` into
/// seconds since the Unix epoch.
fn parse_http_date(text: &str) -> Option<u64> {
    let (_, rest) = text.split_once(',')?;
    let mut parts = rest.split_ascii_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month: u32 = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour: u32 = clock.next()?.parse().ok()?;
    let minute: u32 = clock.next()?.parse().ok()?;
    let second: u32 = clock.next()?.parse().ok()?;
    if parts.next()? != "GMT" || parts.next().is_some() {
        return None;
    }
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    if days < 0 {
        return None;
    }
    let timestamp = (days as u64)
        .checked_mul(86_400)?
        .checked_add(u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second))?;
    Some(timestamp)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

fn describe_send_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        if error.is_connect() {
            "resolving or connecting to the host timed out".to_string()
        } else {
            "reading the response header timed out".to_string()
        }
    } else if is_tls_error(error) {
        if tls_error_is_permanent(error) {
            // Certificate and protocol failures cannot improve by retrying.
            format!("TLS handshake failed permanently: {error}")
        } else {
            // Transport-level handshake interruptions can recover.
            format!("TLS handshake failed: {error}")
        }
    } else if error.is_connect() {
        format!("connecting to the host: {error}")
    } else if error.is_builder() {
        format!("the request could not be built: {error}")
    } else {
        format!("reading the response header: {error}")
    }
}

#[cfg(target_os = "macos")]
fn secure_transport_status(text: &str) -> Option<i32> {
    // Security.framework reports SecureTransport failures as OSStatus values in
    // the -9800..=-9851 range, either as a readable message or in the Debug form
    // `Error { code: -98xx, ... }`.
    text.split(|c: char| !(c.is_ascii_digit() || c == '-'))
        .filter_map(|token| token.parse::<i32>().ok())
        .find(|code| (-9851..=-9800).contains(code))
}

fn is_tls_error(error: &reqwest::Error) -> bool {
    const MARKERS: &[&str] = &[
        "os error -214689",
        "os error -214676",
        "code: -214689",
        "code: -214676",
        "rustls",
        "native-tls",
        "schannel",
        "openssl",
        "handshake",
        "certificate",
        "invalidmessage",
        "invalidcertificate",
        "alertreceived",
        "nocertificatespresented",
        "corrupt message",
        "invalidcontenttype",
        "unknownissuer",
        "peer sent no certificates",
        "received fatal alert",
        "invalid server name",
        "wrong version number",
        "ssl routines",
        "ssl error",
        "tlsv1 alert",
        "tls alert",
        "handshake failed",
        "handshake failure",
        "verify failed",
        "no peer certificate",
        "bad record mac",
        "record layer failure",
        "decryption failed",
    ];
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        let display = current.to_string().to_ascii_lowercase();
        let debug = format!("{current:?}").to_ascii_lowercase();
        if MARKERS
            .iter()
            .any(|marker| display.contains(marker) || debug.contains(marker))
        {
            return true;
        }
        #[cfg(target_os = "macos")]
        if secure_transport_status(&display).is_some() || secure_transport_status(&debug).is_some()
        {
            return true;
        }
        // Windows Schannel reports handshake failures as SEC_E_* HRESULTs
        // whose localized text does not mention TLS or certificates.
        #[cfg(windows)]
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            if let Some(code) = io.raw_os_error() {
                let code = code as u32;
                if (0x8009_0300..=0x8009_03ff).contains(&code)
                    || (0x800b_0000..=0x800b_ffff).contains(&code)
                {
                    return true;
                }
            }
        }
        source = current.source();
    }
    false
}

fn tls_error_is_permanent(error: &reqwest::Error) -> bool {
    // native-tls on Windows wraps Schannel's io::Error and hides it from
    // downcasting, so permanent SEC_E_* HRESULTs are matched as text. These are
    // certificate and protocol failures; transient handshake interruptions
    // (including SEC_E_INCOMPLETE_MESSAGE) remain retryable.
    const MARKERS: &[&str] = &[
        "certificate",
        "unknownissuer",
        "invalidcertificate",
        "nocertificatespresented",
        "peer sent no certificates",
        "invalid server name",
        "received fatal alert",
        "alertreceived",
        "invalidmessage",
        "corrupt message",
        "invalidcontenttype",
        "bad certificate",
        "unknown ca",
        "hostname mismatch",
        "wrong version number",
        "unsupported protocol",
        "invalid token",
        "illegal message",
        "wrong principal",
        "certificate expired",
        "os error -2146893048", // SEC_E_INVALID_TOKEN
        "os error -2146893041", // SEC_E_MESSAGE_ALTERED
        "os error -2146893040", // SEC_E_OUT_OF_SEQUENCE
        "os error -2146893022", // SEC_E_WRONG_PRINCIPAL
        "os error -2146893020", // SEC_E_TIME_SKEW
        "os error -2146893019", // SEC_E_UNTRUSTED_ROOT
        "os error -2146893018", // SEC_E_ILLEGAL_MESSAGE
        "os error -2146893017", // SEC_E_CERT_UNKNOWN
        "os error -2146893016", // SEC_E_CERT_EXPIRED
        "os error -2146893007", // SEC_E_ALGORITHM_MISMATCH
        "os error -2146892976", // SEC_E_DOWNGRADE_DETECTED
        "os error -2146892953", // SEC_E_APPLICATION_PROTOCOL_MISMATCH
        "os error -214676",     // CERT_E_* certificate errors
    ];
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        let display = current.to_string().to_ascii_lowercase();
        let debug = format!("{current:?}").to_ascii_lowercase();
        if MARKERS
            .iter()
            .any(|marker| display.contains(marker) || debug.contains(marker))
        {
            return true;
        }
        #[cfg(target_os = "macos")]
        if let Some(code) =
            secure_transport_status(&display).or_else(|| secure_transport_status(&debug))
        {
            // These are closed/refused or informational SecureTransport
            // statuses; protocol and certificate failures are permanent.
            if !matches!(
                code,
                -9803 | -9805 | -9806 | -9816 | -9841 | -9842 | -9844 | -9851
            ) {
                return true;
            }
        }
        // Schannel exposes certificate and protocol failures as SEC_E_* / CERT_E_*
        // HRESULTs with localized messages that may not contain the markers above.
        #[cfg(windows)]
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            if let Some(code) = io.raw_os_error() {
                let code = code as u32;
                if (0x800b_0000..=0x800b_ffff).contains(&code)
                    || matches!(
                        code,
                        0x8009_0308 // SEC_E_INVALID_TOKEN
                            | 0x8009_030f // SEC_E_MESSAGE_ALTERED
                            | 0x8009_0310 // SEC_E_OUT_OF_SEQUENCE
                            | 0x8009_0322 // SEC_E_WRONG_PRINCIPAL
                            | 0x8009_0324 // SEC_E_TIME_SKEW
                            | 0x8009_0325 // SEC_E_UNTRUSTED_ROOT
                            | 0x8009_0326 // SEC_E_ILLEGAL_MESSAGE
                            | 0x8009_0327 // SEC_E_CERT_UNKNOWN
                            | 0x8009_0328 // SEC_E_CERT_EXPIRED
                            | 0x8009_0331 // SEC_E_ALGORITHM_MISMATCH
                            | 0x8009_0350 // SEC_E_DOWNGRADE_DETECTED
                            | 0x8009_0367 // SEC_E_APPLICATION_PROTOCOL_MISMATCH
                    )
                {
                    return true;
                }
            }
        }
        source = current.source();
    }
    false
}

fn effective_body_limit(requested: u64, configured: u64) -> u64 {
    if requested == 0 {
        configured
    } else if configured == 0 {
        requested
    } else {
        requested.min(configured)
    }
}

fn part_path(destination: &Path) -> Result<PathBuf> {
    let name = destination
        .file_name()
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
    let mut part_name = std::ffi::OsString::from(".");
    part_name.push(name);
    part_name.push(".part");
    Ok(destination.with_file_name(part_name))
}

fn part_meta_path(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_os_string();
    name.push(".meta");
    PathBuf::from(name)
}

/// Removes any partial file and resume metadata for `destination` so a
/// download that cannot be hash-verified never resumes bytes from an earlier
/// URL or request. Missing files are ignored.
pub(crate) fn discard_partial_download(destination: &Path) -> Result<()> {
    let part = part_path(destination)?;
    let meta = part_meta_path(&part);
    for path in [meta, part] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(&path, error)),
        }
    }
    Ok(())
}

/// Sidecar metadata describing a stable partial download.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeMeta {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    total: Option<u64>,
    written: u64,
    sha256: Option<String>,
    exact_size: Option<u64>,
}

fn read_resume_meta(meta_path: &Path, spec: &DownloadSpec, part: &Path) -> Option<ResumeMeta> {
    let bytes = fs::read(meta_path).ok()?;
    let meta: ResumeMeta = serde_json::from_slice(&bytes).ok()?;
    if meta.sha256 != spec.sha256 || meta.exact_size != spec.exact_size {
        return None;
    }
    if meta.written == 0 || meta.written != fs::metadata(part).ok()?.len() {
        return None;
    }
    if let Some(expected) = spec.exact_size {
        if meta.written > expected {
            return None;
        }
        if let Some(total) = meta.total {
            if total != expected {
                return None;
            }
        }
    }
    if meta.etag.is_none() && meta.last_modified.is_none() {
        return None;
    }
    Some(meta)
}

#[allow(clippy::too_many_arguments)]
fn write_resume_meta<F: FnMut(u64, Option<u64>)>(
    meta_path: &Path,
    url: &Url,
    etag: &Option<String>,
    last_modified: &Option<String>,
    total: Option<u64>,
    state: &DownloadState<'_, F>,
    spec: &DownloadSpec,
) -> std::io::Result<()> {
    let meta = ResumeMeta {
        url: url.to_string(),
        etag: etag.clone(),
        last_modified: last_modified.clone(),
        total,
        written: state.written,
        sha256: spec.sha256.clone(),
        exact_size: spec.exact_size,
    };
    let bytes = serde_json::to_vec(&meta).map_err(std::io::Error::other)?;
    fs::write(meta_path, bytes)
}

fn response_validators(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let etag = headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let last_modified = headers
        .get(LAST_MODIFIED)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    (etag, last_modified)
}

fn parse_content_range_start(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    let (range, _) = raw.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    start.trim().parse().ok()
}

fn parse_content_range_total(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get(CONTENT_RANGE)?.to_str().ok()?;
    let (_, total) = raw.trim().strip_prefix("bytes ")?.split_once('/')?;
    if total.trim() == "*" {
        None
    } else {
        total.trim().parse().ok()
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_resumable_failure<F: FnMut(u64, Option<u64>)>(
    state: &mut DownloadState<'_, F>,
    part: &Path,
    meta_path: &Path,
    url: &Url,
    etag: &Option<String>,
    last_modified: &Option<String>,
    total: Option<u64>,
    spec: &DownloadSpec,
    error: Error,
) -> Error {
    if state.written > 0 && (etag.is_some() || last_modified.is_some()) {
        state.file = None;
        let _ = write_resume_meta(meta_path, url, etag, last_modified, total, state, spec);
    } else {
        cleanup_download(state, part);
        let _ = fs::remove_file(meta_path);
    }
    error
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

#[cfg(all(test, unix))]
mod part_path_tests {
    use super::part_path;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;

    #[test]
    fn part_path_accepts_non_utf8_file_names() {
        let destination = Path::new("download").join(OsString::from_vec(vec![b'f', 0xff, b'x']));
        let part = part_path(&destination).expect("non-UTF-8 destination");
        assert!(part.starts_with("download"));
        assert!(part != destination);
    }
}

fn cancelled_error(url: &str) -> Error {
    Error::new(ErrorCode::Cancelled, format!("download cancelled: {url}"))
        .with_phase(ErrorPhase::Http)
        .with_url(url)
}

fn http_error(message: String) -> Error {
    Error::new(ErrorCode::SourceUnreachable, message).with_phase(ErrorPhase::Http)
}

fn source_unreachable(message: String, url: &str) -> Error {
    Error::new(ErrorCode::SourceUnreachable, message)
        .with_phase(ErrorPhase::Http)
        .with_url(url)
}

fn transport_failure(url: &str, detail: &str) -> Error {
    Error::new(
        ErrorCode::SourceUnreachable,
        format!("GET {url} failed: {detail}"),
    )
    .with_phase(ErrorPhase::Http)
    .with_url(url)
    .with_retryable(retryable_transport(detail))
}

fn http_status_error(url: &str, status: u16) -> Error {
    Error::new(
        ErrorCode::SourceUnreachable,
        format!("HTTP {status} from {url}"),
    )
    .with_phase(ErrorPhase::Http)
    .with_url(url)
    .with_retryable(retryable_status(status))
}

fn io_error(path: &Path, error: std::io::Error) -> Error {
    let code = if is_storage_full(&error) {
        ErrorCode::DiskFull
    } else {
        ErrorCode::StorageFailure
    };
    Error::new(code, format!("{}: {error}", path.display())).with_phase(ErrorPhase::Io)
}

fn open_download_file(path: &Path) -> Result<File> {
    File::create(path).map_err(|error| {
        let code = if is_storage_full(&error) {
            ErrorCode::DiskFull
        } else {
            ErrorCode::StorageFailure
        };
        Error::new(
            code,
            format!("cannot open for writing: {}: {error}", path.display()),
        )
        .with_phase(ErrorPhase::Io)
    })
}

fn download_write_error(path: &Path, error: std::io::Error) -> Error {
    let code = if is_storage_full(&error) {
        ErrorCode::DiskFull
    } else {
        ErrorCode::StorageFailure
    };
    Error::new(
        code,
        format!("cannot write to: {}: {error}", path.display()),
    )
    .with_phase(ErrorPhase::Io)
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

pub(crate) fn check_free_space(target: &Path, needed: u64) -> Option<Error> {
    if needed == 0 {
        return None;
    }
    let required = needed
        .saturating_add(needed / DISK_SPACE_HEADROOM_DIVISOR)
        .saturating_add(DISK_SPACE_RESERVE_BYTES);
    let probe = if target.is_dir() {
        target.to_path_buf()
    } else {
        target.parent()?.to_path_buf()
    };
    let available = available_disk_space(&probe)?;
    if available < required {
        Some(
            Error::new(
                ErrorCode::DiskFull,
                format!(
                    "not enough free disk space for {}: need {required} bytes, {available} available",
                    target.display()
                ),
            )
            .with_phase(ErrorPhase::Io),
        )
    } else {
        None
    }
}

#[cfg(windows)]
fn available_disk_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_available: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    let ok =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut total_free) };
    if ok == 0 {
        None
    } else {
        Some(available)
    }
}

#[cfg(unix)]
fn available_disk_space(path: &Path) -> Option<u64> {
    use std::os::raw::{c_char, c_int, c_ulong};
    use std::os::unix::ffi::OsStrExt;

    // Darwin defines fsblkcnt_t as 32-bit; Linux uses 64-bit. The remaining
    // fields keep the FFI buffer layout intact for the platform's statvfs.
    #[cfg(target_vendor = "apple")]
    #[repr(C)]
    struct StatVfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u32,
        f_bfree: u32,
        f_bavail: u32,
        f_files: u32,
        f_ffree: u32,
        f_favail: u32,
        f_fsid: c_ulong,
        f_flag: c_ulong,
        f_namemax: c_ulong,
    }

    #[cfg(not(target_vendor = "apple"))]
    #[repr(C)]
    struct StatVfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        rest: [u64; 32],
    }

    extern "C" {
        fn statvfs(path: *const c_char, buffer: *mut StatVfs) -> c_int;
    }

    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut buffer: StatVfs = unsafe { std::mem::zeroed() };
    let status = unsafe { statvfs(path.as_ptr(), &mut buffer) };
    if status != 0 {
        return None;
    }
    let block_size = if buffer.f_frsize != 0 {
        buffer.f_frsize as u64
    } else {
        buffer.f_bsize as u64
    };
    Some((buffer.f_bavail as u64).saturating_mul(block_size))
}

#[cfg(not(any(windows, unix)))]
fn available_disk_space(_path: &Path) -> Option<u64> {
    None
}

fn invalid_argument(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidArgument, message)
}

fn compile_proxy(config: &ProxyConfig) -> Result<CompiledProxy> {
    match config.mode {
        ProxyMode::Auto => {
            reject_proxy_fields_for_non_explicit(config, "auto")?;
            Ok(CompiledProxy::Auto)
        }
        ProxyMode::Disabled => {
            reject_proxy_fields_for_non_explicit(config, "disabled")?;
            Ok(CompiledProxy::Disabled)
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
            let parsed = Url::parse(raw)
                .map_err(|error| invalid_argument(format!("invalid proxy url '{raw}': {error}")))?;
            match parsed.scheme() {
                "http" | "socks5" | "socks5h" => {}
                scheme => {
                    return Err(invalid_argument(format!(
                        "unsupported proxy url scheme '{scheme}'; expected http, socks5 or socks5h"
                    )))
                }
            }
            if parsed.host_str().is_none_or(str::is_empty) {
                return Err(invalid_argument(format!(
                    "invalid proxy url '{raw}': missing host"
                )));
            }
            Ok(CompiledProxy::Explicit {
                url: parsed,
                no_proxy: config.no_proxy.clone(),
            })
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

fn build_reqwest_client(
    settings: &CompiledSettings,
    proxy: &HopProxy,
) -> std::result::Result<Client, reqwest::Error> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(settings.connect_timeout)
        .https_only(false)
        .user_agent(settings.user_agent.clone());
    if let Some(timeout) = settings.read_timeout {
        builder = builder.read_timeout(timeout);
    }
    builder = match proxy {
        HopProxy::Direct => builder.no_proxy(),
        HopProxy::Explicit(url) => builder.proxy(reqwest::Proxy::all(url.as_str())?),
    };
    for certificate in &settings.root_certificates {
        builder = builder.add_root_certificate(certificate.clone());
    }
    builder.build()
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
        let blocks = decode_certificate_pem(&bytes).map_err(|message| {
            invalid_argument(format!(
                "extra root certificate {} is not valid PEM: {message}",
                path.display()
            ))
        })?;
        for der in blocks {
            let certificate = reqwest::Certificate::from_der(&der).map_err(|error| {
                invalid_argument(format!(
                    "extra root certificate {} could not be parsed: {error}",
                    path.display()
                ))
            })?;
            certificates.push(certificate);
        }
    }
    Ok(certificates)
}

/// Additional trust anchors from the environment and, on Windows, the PEM
/// bundle placed beside the SDK module. These sources are additive like the
/// old OpenSSL stack: each file contributes every valid certificate it holds,
/// and an unreadable or unparsable file contributes none. They never replace
/// the native root store or the explicitly configured certificates above.
fn load_legacy_root_certificates() -> (Vec<reqwest::Certificate>, Vec<String>) {
    #[cfg(windows)]
    let module_directory = windows_module_directory();
    #[cfg(not(windows))]
    let module_directory: Option<PathBuf> = None;
    let ca_bundle = non_empty_env_path("NODESTONE_CA_BUNDLE");
    let ssl_cert_file = non_empty_env_path("SSL_CERT_FILE");
    let certificates = load_legacy_root_certificates_from(
        ca_bundle.clone(),
        module_directory.as_deref(),
        ssl_cert_file.clone(),
    );
    let mut sources = Vec::new();
    if ca_bundle.is_some() {
        sources.push("NODESTONE_CA_BUNDLE".to_string());
    }
    #[cfg(windows)]
    if let Some(directory) = module_directory.as_deref() {
        if directory.join("nodestone-ca.pem").is_file() {
            sources.push("nodestone-ca.pem".to_string());
        }
    }
    if ssl_cert_file.is_some() {
        sources.push("SSL_CERT_FILE".to_string());
    }
    (certificates, sources)
}

fn load_native_root_certificates(info: &mut TlsTrustInfo) -> Vec<reqwest::Certificate> {
    #[cfg(windows)]
    let source = "system: Windows ROOT/CA stores (HKCU + LocalMachine)";
    #[cfg(target_os = "macos")]
    let source = "system: macOS Keychain";
    #[cfg(all(unix, not(target_os = "macos")))]
    let source = "system: Unix CA bundle";
    info.sources.push(source.to_string());
    let result = rustls_native_certs::load_native_certs();
    for error in result.errors {
        info.errors.push(format!("native root store: {error}"));
    }
    let mut certificates = Vec::with_capacity(result.certs.len());
    for der in result.certs {
        match reqwest::Certificate::from_der(der.as_ref()) {
            Ok(certificate) => certificates.push(certificate),
            Err(error) => info.errors.push(format!("native root: {error}")),
        }
    }
    certificates
}

fn load_legacy_root_certificates_from(
    ca_bundle: Option<PathBuf>,
    #[cfg_attr(not(windows), allow(unused_variables))] module_directory: Option<&Path>,
    ssl_cert_file: Option<PathBuf>,
) -> Vec<reqwest::Certificate> {
    let mut certificates = Vec::new();
    if let Some(path) = ca_bundle {
        append_certificates_from_bundle(&mut certificates, &path);
    }
    #[cfg(windows)]
    if let Some(directory) = module_directory {
        let candidate = directory.join("nodestone-ca.pem");
        if candidate.is_file() {
            append_certificates_from_bundle(&mut certificates, &candidate);
        }
    }
    if let Some(path) = ssl_cert_file {
        append_certificates_from_bundle(&mut certificates, &path);
    }
    certificates
}

fn non_empty_env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn append_certificates_from_bundle(certificates: &mut Vec<reqwest::Certificate>, path: &Path) {
    let Ok(bytes) = fs::read(path) else { return };
    if let Ok(parsed) = reqwest::Certificate::from_pem_bundle(&bytes) {
        certificates.extend(parsed);
    }
}

#[cfg(windows)]
fn windows_module_directory() -> Option<PathBuf> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, filename: *mut u16, size: u32) -> u32;
    }

    // The old OpenSSL stack located the module by the address of a static
    // marker in the translation unit. Keep that discovery independent of the
    // loaded file's name and of the current process executable.
    static MODULE_MARKER: u8 = 0;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

    let mut module: *mut c_void = ptr::null_mut();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            (&MODULE_MARKER as *const u8).cast(),
            &mut module,
        )
    };
    if found == 0 || module.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32 * 1024];
    let length = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 || length as usize >= buffer.len() {
        return None;
    }
    buffer.truncate(length as usize);
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buffer));
    path.parent().map(Path::to_path_buf)
}

/// Decodes every well-formed PEM certificate block of a file to DER. The TLS
/// backends only parse the blocks when the client is built and would silently
/// accept a file with no certificate blocks, so validate up front. A single
/// file may carry several certificates (for example a platform trust bundle).
fn decode_certificate_pem(bytes: &[u8]) -> std::result::Result<Vec<Vec<u8>>, String> {
    use base64::Engine as _;

    let text = std::str::from_utf8(bytes)
        .map_err(|_| "certificate file is not valid UTF-8 PEM text".to_string())?;
    let mut certificates = Vec::new();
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
            certificates.push(der);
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
    if certificates.is_empty() {
        return Err("no PEM certificate block found".to_string());
    }
    Ok(certificates)
}

fn effective_port(url: &Url) -> u16 {
    url.port_or_known_default()
        .unwrap_or(if url.scheme() == "https" { 443 } else { 80 })
}

fn decide_proxy(settings: &CompiledSettings, url: &Url) -> std::result::Result<HopProxy, String> {
    match &settings.proxy {
        CompiledProxy::Disabled => Ok(HopProxy::Direct),
        CompiledProxy::Explicit {
            url: proxy_url,
            no_proxy,
        } => {
            let host = url.host_str().unwrap_or("");
            let port = effective_port(url);
            if let Some(no_proxy) = no_proxy {
                if proxy_bypasses(no_proxy, host, port) {
                    return Ok(HopProxy::Direct);
                }
            }
            Ok(HopProxy::Explicit(proxy_url.clone()))
        }
        CompiledProxy::Auto => decide_auto_proxy(url),
    }
}

fn decide_auto_proxy(url: &Url) -> std::result::Result<HopProxy, String> {
    // Legacy escape hatch.
    if std::env::var("NODESTONE_DISABLE_SYSTEM_PROXY").as_deref() == Ok("1") {
        return Ok(HopProxy::Direct);
    }
    let tls = url.scheme() == "https";
    let host = url.host_str().unwrap_or("");
    let port = effective_port(url);
    let configured = proxy_value_for(tls);
    let bypass = first_env(&["no_proxy", "NO_PROXY"]);
    if let Some((value, name)) = configured {
        // no_proxy is consulted before the value is parsed: a malformed proxy
        // setting must not stop an excluded host from being fetched directly.
        if let Some((list, _)) = &bypass {
            if proxy_bypasses(list, host, port) {
                return Ok(HopProxy::Direct);
            }
        }
        let proxy = parse_proxy_endpoint(&value, &name)?;
        return Ok(HopProxy::Explicit(proxy));
    }
    let system = read_system_proxy();
    if !system.enabled && !system.pac {
        return Ok(HopProxy::Direct);
    }
    if let Some((list, _)) = &bypass {
        if proxy_bypasses(list, host, port) {
            return Ok(HopProxy::Direct);
        }
    }
    if system.pac {
        return Err(system.detail);
    }
    if windows_proxy_bypasses(&system.override_list, host, port) {
        return Ok(HopProxy::Direct);
    }
    let server = parse_windows_proxy_server(&system.server, tls)?;
    if server.is_empty() {
        return Ok(HopProxy::Direct);
    }
    let proxy = parse_proxy_endpoint(&server, "Windows system proxy")?;
    Ok(HopProxy::Explicit(proxy))
}

fn proxy_value_for(tls: bool) -> Option<(String, String)> {
    if tls {
        first_env(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"])
    } else {
        first_env(&["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"])
    }
}

fn first_env(names: &[&str]) -> Option<(String, String)> {
    for name in names {
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                return Some((value, (*name).to_string()));
            }
        }
    }
    None
}

fn system_proxy_opt_out() -> bool {
    let Ok(raw) = std::env::var("NODESTONE_SYSTEM_PROXY") else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no" | "disable" | "disabled"
    )
}

#[derive(Default)]
struct SystemProxySettings {
    enabled: bool,
    pac: bool,
    server: String,
    override_list: String,
    detail: String,
}

#[cfg(windows)]
mod windows_system_proxy {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;

    type Hkey = *mut c_void;
    type Dword = u32;
    const HKEY_CURRENT_USER: Hkey = 0x8000_0001usize as Hkey;
    const KEY_QUERY_VALUE: Dword = 0x0001;
    const REG_SZ: Dword = 1;
    const REG_EXPAND_SZ: Dword = 2;
    const REG_DWORD: Dword = 4;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: Hkey,
            subkey: *const u16,
            options: Dword,
            sam: Dword,
            result: *mut Hkey,
        ) -> i32;
        fn RegQueryValueExW(
            key: Hkey,
            value_name: *const u16,
            reserved: *mut Dword,
            value_type: *mut Dword,
            data: *mut u8,
            data_len: *mut Dword,
        ) -> i32;
        fn RegCloseKey(key: Hkey) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query_string(key: Hkey, name: &str) -> String {
        let name = wide(name);
        let mut kind = 0u32;
        let mut bytes = 0u32;
        let status = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut bytes,
            )
        };
        if status != 0 || (kind != REG_SZ && kind != REG_EXPAND_SZ) || bytes == 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; bytes as usize / 2 + 1];
        let mut size = bytes;
        let status = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                buffer.as_mut_ptr() as *mut u8,
                &mut size,
            )
        };
        if status != 0 {
            return String::new();
        }
        let mut length = (size as usize / 2).min(buffer.len());
        while length > 0 && buffer[length - 1] == 0 {
            length -= 1;
        }
        if length == 0 {
            return String::new();
        }
        OsString::from_wide(&buffer[..length])
            .to_string_lossy()
            .into_owned()
    }

    fn query_dword(key: Hkey, name: &str) -> u32 {
        let name = wide(name);
        let mut kind = 0u32;
        let mut value = 0u32;
        let mut bytes = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                &mut value as *mut u32 as *mut u8,
                &mut bytes,
            )
        };
        if status != 0 || kind != REG_DWORD || bytes != 4 {
            0
        } else {
            value
        }
    }

    pub(super) fn read() -> super::SystemProxySettings {
        let mut out = super::SystemProxySettings::default();
        let mut key: Hkey = std::ptr::null_mut();
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut key,
            )
        };
        if status != 0 {
            return out;
        }
        let enabled = query_dword(key, "ProxyEnable");
        let server = query_string(key, "ProxyServer").trim().to_string();
        let override_list = query_string(key, "ProxyOverride").trim().to_string();
        let pac_url = query_string(key, "AutoConfigURL").trim().to_string();
        unsafe {
            RegCloseKey(key);
        }
        if !pac_url.is_empty() {
            out.pac = true;
            out.detail = "the Windows system proxy is configured by AutoConfigURL (PAC), which this SDK does not evaluate; configure a static ProxyServer, set http_proxy/https_proxy, or set NODESTONE_SYSTEM_PROXY=off to ignore the system proxy".to_string();
            return out;
        }
        if enabled == 0 || server.is_empty() {
            return out;
        }
        out.enabled = true;
        out.server = server;
        out.override_list = override_list;
        out
    }
}

fn read_system_proxy() -> SystemProxySettings {
    if system_proxy_opt_out() {
        return SystemProxySettings::default();
    }
    #[cfg(windows)]
    {
        windows_system_proxy::read()
    }
    #[cfg(not(windows))]
    {
        SystemProxySettings::default()
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() {
        return Some(0);
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u32 = text.parse().ok()?;
    if value == 0 || value > 65535 {
        None
    } else {
        Some(value as u16)
    }
}

fn split_authority(authority: &str) -> Option<(String, u16)> {
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        if host.is_empty() {
            return None;
        }
        let tail = &rest[close + 1..];
        if tail.is_empty() {
            return Some((host.to_string(), 0));
        }
        let port_text = tail.strip_prefix(':')?;
        let port = parse_port(port_text)?;
        return Some((host.to_string(), port));
    }
    match authority.rfind(':') {
        None => Some((authority.to_string(), 0)),
        Some(index) => {
            let host = &authority[..index];
            let port = parse_port(&authority[index + 1..])?;
            if host.is_empty() {
                return None;
            }
            Some((host.to_string(), port))
        }
    }
}

fn parse_proxy_endpoint(value: &str, source: &str) -> std::result::Result<Url, String> {
    let text = value.trim();
    let (scheme, rest) = match text.find("://") {
        Some(index) => (text[..index].to_ascii_lowercase(), &text[index + 3..]),
        None => ("http".to_string(), text),
    };
    let default_port: u16 = match scheme.as_str() {
        "http" => 80,
        "socks5" | "socks5h" => 1080,
        other => {
            return Err(format!(
                "the proxy in {source} uses the \"{other}://\" scheme, but only http://, socks5:// and socks5h:// proxies are supported"
            ))
        }
    };
    let rest = match rest.find(['/', '?', '#']) {
        Some(index) => &rest[..index],
        None => rest,
    };
    let (userinfo, hostport) = match rest.rfind('@') {
        Some(index) => (Some(&rest[..index]), &rest[index + 1..]),
        None => (None, rest),
    };
    let (host, port) = split_authority(hostport)
        .ok_or_else(|| format!("the proxy in {source} is not a usable \"host[:port]\": {value}"))?;
    let host = host.to_ascii_lowercase();
    let port = if port == 0 { default_port } else { port };
    let mut user = String::new();
    let mut password = String::new();
    let mut has_password = false;
    if let Some(userinfo) = userinfo {
        if !userinfo.is_empty() {
            let (raw_user, raw_password) = match userinfo.find(':') {
                Some(index) => (&userinfo[..index], Some(&userinfo[index + 1..])),
                None => (userinfo, None),
            };
            user = percent_decode(raw_user);
            if let Some(raw_password) = raw_password {
                password = percent_decode(raw_password);
                has_password = true;
            }
        }
    }
    if matches!(scheme.as_str(), "socks5" | "socks5h") {
        if user.len() > 255 || password.len() > 255 {
            return Err(format!(
                "the proxy in {source} has credentials longer than the 255 bytes SOCKS5 authentication allows"
            ));
        }
        if user.is_empty() && has_password && !password.is_empty() {
            return Err(format!(
                "the proxy in {source} carries a password without a user name, which SOCKS5 cannot send"
            ));
        }
    }
    let host_for_url = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let mut url = Url::parse(&format!("{scheme}://{host_for_url}"))
        .map_err(|_| format!("the proxy in {source} is not a usable \"host[:port]\": {value}"))?;
    url.set_port(Some(port))
        .map_err(|_| format!("the proxy in {source} is not a usable \"host[:port]\": {value}"))?;
    if !user.is_empty() || has_password {
        url.set_username(&user)
            .map_err(|_| format!("the proxy in {source} has an unusable user name"))?;
        if has_password {
            url.set_password(Some(&password))
                .map_err(|_| format!("the proxy in {source} has an unusable password"))?;
        }
    }
    Ok(url)
}

fn proxy_bypasses(no_proxy_list: &str, host: &str, port: u16) -> bool {
    if no_proxy_list.is_empty() {
        return false;
    }
    let target = host.to_ascii_lowercase();
    for raw in no_proxy_list.split(',') {
        let mut token = raw.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        if token == "*" {
            return true;
        }
        if token.starts_with("*.") {
            token.remove(0);
        }
        if token.starts_with('.') {
            token.remove(0);
        }
        if token.is_empty() {
            continue;
        }
        let Some((entry_host, entry_port)) = split_authority(&token) else {
            continue;
        };
        if entry_port != 0 && entry_port != port {
            continue;
        }
        if target == entry_host {
            return true;
        }
        if target.ends_with(&format!(".{entry_host}")) {
            return true;
        }
    }
    false
}

fn parse_windows_proxy_server(value: &str, tls: bool) -> std::result::Result<String, String> {
    let text = value.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    if !text.contains('=') {
        if text.contains(';') || text.contains(',') {
            return Err(format!(
                "the Windows system proxy server value is not a single host:port or a scheme=host:port list: {text}"
            ));
        }
        return Ok(text.to_string());
    }
    let wanted = if tls { "https" } else { "http" };
    let mut out = String::new();
    let mut socks_seen = false;
    for raw in text.split(';') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let Some(equals) = token.find('=') else {
            return Err(format!(
                "the Windows system proxy server value mixes a bare server with scheme=server entries: {text}"
            ));
        };
        let key = token[..equals].trim().to_ascii_lowercase();
        let item = token[equals + 1..].trim();
        if item.is_empty() {
            continue;
        }
        if key == "http" || key == "https" {
            if key == wanted {
                if !out.is_empty() {
                    return Err(format!(
                        "the Windows system proxy server value names {key} more than once"
                    ));
                }
                out = item.to_string();
            }
        } else if key == "socks" {
            socks_seen = true;
        }
    }
    if out.is_empty() && socks_seen {
        return Err("the Windows system proxy uses a socks= server, which this build does not support; configure an HTTP proxy or set http_proxy/https_proxy".to_string());
    }
    Ok(out)
}

fn windows_proxy_bypasses(override_list: &str, host: &str, port: u16) -> bool {
    if override_list.is_empty() {
        return false;
    }
    let target = host.to_ascii_lowercase();
    for raw in override_list.split([';', ',']) {
        let mut token = raw.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        if token == "*" {
            return true;
        }
        if token == "<local>" {
            if !target.contains('.') && !target.contains(':') {
                return true;
            }
            continue;
        }
        if token.starts_with("*.") {
            token.remove(0);
        }
        if token.starts_with('.') {
            token.remove(0);
        }
        if token.is_empty() {
            continue;
        }
        let Some((entry_host, entry_port)) = split_authority(&token) else {
            continue;
        };
        if entry_port != 0 && entry_port != port {
            continue;
        }
        if target == entry_host {
            return true;
        }
        if entry_host.contains('*') || entry_host.contains('?') {
            if wildcard_match(&entry_host, &target) {
                return true;
            }
        } else if target.ends_with(&format!(".{entry_host}")) {
            return true;
        }
    }
    false
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut pattern_index = 0usize;
    let mut text_index = 0usize;
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star = Some(pattern_index);
            pattern_index += 1;
            mark = text_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            mark += 1;
            text_index = mark;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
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
    fn tls_trust_info_reports_extra_roots_and_native_source() {
        let dir = temp_dir("trust-info");
        let extra = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-ca.pem");
        let client = HttpClient::with_settings(HttpSettings {
            proxy: ProxyConfig {
                mode: ProxyMode::Disabled,
                ..ProxyConfig::default()
            },
            tls: TlsConfig {
                extra_root_certificates: vec![extra],
            },
            ..HttpSettings::default()
        })
        .expect("client");
        let info = client.tls_trust_info();
        assert_eq!(info.extra_roots, 1);
        assert!(info
            .sources
            .iter()
            .any(|source| source == "extra_root_certificates"));
        assert!(info
            .sources
            .iter()
            .any(|source| source.starts_with("system:")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extra_root_certificate_file_may_hold_multiple_certificates() {
        let dir = temp_dir("multi-root");
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-ca.pem");
        let single = fs::read(&fixture).unwrap();
        let mut bundle = single.clone();
        if !bundle.ends_with(b"\n") {
            bundle.push(b'\n');
        }
        bundle.extend_from_slice(&single);
        let bundle_path = dir.join("bundle.pem");
        fs::write(&bundle_path, bundle).unwrap();
        let client = HttpClient::with_settings(HttpSettings {
            proxy: ProxyConfig {
                mode: ProxyMode::Disabled,
                ..ProxyConfig::default()
            },
            tls: TlsConfig {
                extra_root_certificates: vec![bundle_path],
            },
            ..HttpSettings::default()
        })
        .expect("client");
        let info = client.tls_trust_info();
        assert_eq!(info.extra_roots, 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_ca_bundles_are_additive_and_bad_files_are_ignored() {
        let dir = temp_dir("legacy-ca");
        let valid = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy-ca.pem");
        let invalid = dir.join("invalid.pem");
        fs::write(&invalid, b"not a certificate").unwrap();

        let certificates = load_legacy_root_certificates_from(
            Some(invalid.clone()),
            Some(&dir),
            Some(valid.clone()),
        );
        assert_eq!(certificates.len(), 1);

        fs::copy(&valid, dir.join("nodestone-ca.pem")).unwrap();
        let certificates = load_legacy_root_certificates_from(
            Some(valid.clone()),
            Some(&dir),
            Some(valid.clone()),
        );
        #[cfg(windows)]
        assert_eq!(certificates.len(), 3);
        #[cfg(not(windows))]
        assert_eq!(certificates.len(), 2);

        let certificates =
            load_legacy_root_certificates_from(Some(dir.join("missing.pem")), None, Some(invalid));
        assert!(certificates.is_empty());
        let _ = fs::remove_dir_all(dir);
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
        assert_eq!(error.code, ErrorCode::SourceUnreachable);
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
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = read_request(&mut stream);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad",
                );
            }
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
    fn retry_delay_and_retry_after_follow_the_0_4_rules() {
        assert_eq!(retry_delay(None, 0), Duration::from_millis(500));
        assert_eq!(retry_delay(None, 1), Duration::from_millis(1000));
        assert_eq!(retry_delay(None, 2), Duration::from_millis(2000));
        assert_eq!(retry_delay(None, 9), Duration::from_millis(8000));
        assert_eq!(retry_delay(Some(3), 0), Duration::from_secs(3));
        assert_eq!(retry_delay(Some(3600), 0), Duration::from_secs(10));
        assert_eq!(retry_delay(Some(0), 0), Duration::from_secs(0));

        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "3600".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(3600));
        headers.insert(RETRY_AFTER, "999999".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(3600));
        headers.insert(
            RETRY_AFTER,
            "Sun, 06 Nov 1994 08:49:37 GMT".parse().unwrap(),
        );
        assert_eq!(parse_retry_after(&headers), Some(0));
        headers.insert(RETRY_AFTER, "not-a-date".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), None);
    }

    #[test]
    fn transient_tls_handshake_errors_are_retryable_but_permanent_ones_are_not() {
        assert!(retryable_transport(
            "TLS handshake failed: error sending request for url (https://example.invalid/)"
        ));
        assert!(!retryable_transport(
            "TLS handshake failed permanently: invalid peer certificate: UnknownIssuer"
        ));
        assert!(!retryable_transport(
            "TLS handshake failed permanently: received fatal alert: HandshakeFailure"
        ));
        assert!(retryable_transport("receiving the response body"));
        assert!(!retryable_transport("the request could not be built"));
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
