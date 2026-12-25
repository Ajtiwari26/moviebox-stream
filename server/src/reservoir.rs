use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use bytes::{Bytes, BytesMut};
use tokio::net::TcpListener;
#[cfg(not(test))]
use tokio::sync::OnceCell;
use tokio::sync::{Notify, RwLock};
use tokio_stream::StreamExt;

use crate::host_broker::{
    FetchPriority, HostBroker, HostKey, HostPolicy, is_concurrency_limit_body,
};
use crate::state::ApiError;

pub const DEFAULT_BLOCK_SIZE: u64 = 2 * 1024 * 1024;
pub const DEFAULT_WINDOW_BYTES: u64 = 48 * 1024 * 1024; // 48 MiB per-session RAM window
pub const DEFAULT_CONCURRENCY: usize = 6;
const MIN_RESERVOIR_FILE_SIZE: u64 = 8 * 1024 * 1024;
const PROBE_BYTES: u64 = 64 * 1024; // 64 KiB probe returns Content-Range + EBML header in 1 RTT
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const BLOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BLOCK_RETRIES: u32 = 5;
const MAX_RATE_LIMIT_RETRIES: u32 = 12;

fn build_reservoir_http(policy: HostPolicy, fallback: &reqwest::Client) -> reqwest::Client {
    // Dedicated HTTP/1.1 client with no compression so byte-range offsets stay exact and
    // match curl/ffmpeg behavior. Short idle timeout releases slots quickly on hosts
    // like PixelDrain that count open sockets against max_concurrent_downloads.
    moviebox_tui::net::http_client_builder_base()
        .http1_only()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(policy.idle_pool_timeout_secs))
        .pool_max_idle_per_host(policy.max_limit.max(2))
        .build()
        .unwrap_or_else(|_| fallback.clone())
}

pub enum ReservoirAttach {
    Attached(Arc<ReservoirHandle>),
    DirectAllowed { reason: &'static str },
    UpstreamFatal(ApiError),
    HostSaturated(ApiError),
}

type ReservoirRegistry = Arc<RwLock<HashMap<String, Arc<ReservoirCore>>>>;

struct LoopbackServer {
    port: u16,
    registry: ReservoirRegistry,
}

#[cfg(not(test))]
static LOOPBACK: OnceCell<Result<LoopbackServer, String>> = OnceCell::const_new();

async fn bind_loopback_server() -> Result<LoopbackServer, String> {
    let registry: ReservoirRegistry = Arc::new(RwLock::new(HashMap::new()));
    let app = Router::new()
        .route("/r/{token}/media", get(handle_reservoir_req).head(handle_reservoir_req))
        .with_state(Arc::clone(&registry));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("Failed binding reservoir loopback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed reading reservoir local_addr: {e}"))?
        .port();
    tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            log::warn!("Reservoir loopback server exited: {err}");
        }
    });
    log::info!("Byte-range reservoir loopback server bound on 127.0.0.1:{port}");
    Ok(LoopbackServer { port, registry })
}

#[cfg(not(test))]
async fn ensure_loopback_server() -> Option<(u16, ReservoirRegistry)> {
    let res = LOOPBACK.get_or_init(bind_loopback_server).await;
    match res {
        Ok(srv) => Some((srv.port, Arc::clone(&srv.registry))),
        Err(err) => {
            log::warn!("{err}");
            None
        }
    }
}

#[cfg(test)]
async fn ensure_loopback_server() -> Option<(u16, ReservoirRegistry)> {
    // Isolate each #[tokio::test] runtime so exiting tests cannot tear down
    // a sibling test's shared loopback server mid-stream.
    match bind_loopback_server().await {
        Ok(srv) => Some((srv.port, srv.registry)),
        Err(err) => {
            log::warn!("{err}");
            None
        }
    }
}

struct ReservoirCore {
    http: reqwest::Client,
    broker: Arc<HostBrokerRef>,
    host_key: HostKey,
    url: String,
    headers: Vec<(String, String)>,
    total_size: u64,
    block_size: u64,
    total_blocks: u64,
    window_blocks: usize,
    pinned: HashSet<u64>,
    blocks: Mutex<HashMap<u64, Bytes>>,
    in_flight: Mutex<HashSet<u64>>,
    failed: Mutex<HashMap<u64, (u32, Instant)>>,
    cursor_block: AtomicU64,
    demand_block: Mutex<Option<u64>>,
    fatal_error: Mutex<Option<String>>,
    cancelled: AtomicBool,
    work_notify: Notify,
    ready_notify: Notify,
}

enum HostBrokerRef {
    Global(&'static HostBroker),
    #[cfg(test)]
    Local(HostBroker),
}

impl HostBrokerRef {
    fn get(&self) -> &HostBroker {
        match self {
            Self::Global(b) => b,
            #[cfg(test)]
            Self::Local(b) => b,
        }
    }
}

impl ReservoirCore {
    fn block_range(&self, idx: u64) -> (u64, u64) {
        let start = idx * self.block_size;
        let end = (start + self.block_size).min(self.total_size).saturating_sub(1);
        (start, end)
    }

    fn is_pinned(&self, idx: u64) -> bool {
        self.pinned.contains(&idx)
    }

    fn next_block_with_priority(&self) -> Option<(u64, FetchPriority)> {
        if self.cancelled.load(Ordering::Acquire) {
            return None;
        }
        if self.fatal_error.lock().ok().is_some_and(|f| f.is_some()) {
            return None;
        }
        let now = Instant::now();
        let blocks = self.blocks.lock().ok()?;
        let mut in_flight = self.in_flight.lock().ok()?;
        let failed = self.failed.lock().ok()?;

        let eligible = |idx: u64| -> bool {
            if idx >= self.total_blocks {
                return false;
            }
            if blocks.contains_key(&idx) || in_flight.contains(&idx) {
                return false;
            }
            if let Some((_, retry_at)) = failed.get(&idx)
                && *retry_at > now
            {
                return false;
            }
            true
        };

        // 1. Exact block an active reader is waiting on gets highest priority.
        if let Ok(dem) = self.demand_block.lock()
            && let Some(d) = *dem
            && eligible(d)
        {
            in_flight.insert(d);
            return Some((d, FetchPriority::DemandActive));
        }

        // 2. Pinned header/tail blocks keep ffprobe & MKV Cues seeks instant in RAM.
        let mut pinned_sorted: Vec<u64> = self.pinned.iter().copied().collect();
        pinned_sorted.sort_unstable();
        for p in pinned_sorted {
            if eligible(p) {
                in_flight.insert(p);
                return Some((p, FetchPriority::PinnedMeta));
            }
        }

        // 3. Sliding ahead-of-cursor window ("capacitor" reservoir).
        let cursor = self.cursor_block.load(Ordering::Acquire);
        let limit = (cursor + self.window_blocks as u64).min(self.total_blocks);
        for idx in cursor..limit {
            if eligible(idx) {
                in_flight.insert(idx);
                return Some((idx, FetchPriority::Prefetch));
            }
        }
        None
    }

    fn requeue_without_penalty(&self, idx: u64) {
        if let Ok(mut in_flight) = self.in_flight.lock() {
            in_flight.remove(&idx);
        }
        self.work_notify.notify_one();
    }

    fn store_block(&self, idx: u64, data: Bytes) {
        if let Ok(mut in_flight) = self.in_flight.lock() {
            in_flight.remove(&idx);
        }
        if let Ok(mut failed) = self.failed.lock() {
            failed.remove(&idx);
        }
        if let Ok(mut dem) = self.demand_block.lock()
            && *dem == Some(idx)
        {
            *dem = None;
        }
        if self.cancelled.load(Ordering::Acquire) {
            self.ready_notify.notify_waiters();
            return;
        }
        let cursor = self.cursor_block.load(Ordering::Acquire);
        let keep_min = cursor.saturating_sub(2);
        let keep_max = cursor + self.window_blocks as u64 + 4;
        if let Ok(mut blocks) = self.blocks.lock() {
            blocks.insert(idx, data);
            if blocks.len() > self.window_blocks + self.pinned.len() + 6 {
                blocks.retain(|&k, _| self.is_pinned(k) || (k >= keep_min && k <= keep_max));
            }
        }
        self.ready_notify.notify_waiters();
        self.work_notify.notify_waiters();
    }

    fn record_failure(&self, idx: u64, fatal: bool, is_rate_limit: bool, msg: String) {
        if let Ok(mut in_flight) = self.in_flight.lock() {
            in_flight.remove(&idx);
        }
        if fatal {
            if let Ok(mut f) = self.fatal_error.lock() {
                *f = Some(msg);
            }
            self.cancelled.store(true, Ordering::Release);
            self.ready_notify.notify_waiters();
            self.work_notify.notify_waiters();
            return;
        }
        let max_attempts = if is_rate_limit {
            MAX_RATE_LIMIT_RETRIES
        } else {
            MAX_BLOCK_RETRIES
        };
        let attempts = if let Ok(mut failed) = self.failed.lock() {
            let entry = failed.entry(idx).or_insert((0, Instant::now()));
            entry.0 += 1;
            let base = if is_rate_limit { 400u64 } else { 250u64 };
            let backoff_ms = base.saturating_mul(1 << entry.0.saturating_sub(1).min(3)).min(2500);
            entry.1 = Instant::now() + Duration::from_millis(backoff_ms);
            entry.0
        } else {
            max_attempts
        };
        if attempts >= max_attempts {
            if let Ok(mut f) = self.fatal_error.lock() {
                *f = Some(format!("Block {idx} failed after {attempts} attempts: {msg}"));
            }
            self.cancelled.store(true, Ordering::Release);
            self.ready_notify.notify_waiters();
            self.work_notify.notify_waiters();
        } else {
            self.work_notify.notify_one();
        }
    }

    async fn get_block(&self, idx: u64) -> Result<Bytes, String> {
        self.cursor_block.store(idx, Ordering::Release);
        let deadline = Instant::now() + BLOCK_WAIT_TIMEOUT;
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err("Reservoir cancelled".to_string());
            }
            if let Ok(blocks) = self.blocks.lock()
                && let Some(data) = blocks.get(&idx)
            {
                return Ok(data.clone());
            }
            if let Ok(err) = self.fatal_error.lock()
                && let Some(msg) = err.as_ref()
            {
                return Err(msg.clone());
            }
            if let Ok(mut dem) = self.demand_block.lock() {
                *dem = Some(idx);
            }
            let notified = self.ready_notify.notified();
            self.work_notify.notify_waiters();
            if Instant::now() >= deadline {
                return Err(format!("Timed out waiting for reservoir block {idx}"));
            }
            let _ = tokio::time::timeout(Duration::from_millis(350), notified).await;
        }
    }
}

async fn run_worker(core: Arc<ReservoirCore>) {
    loop {
        if core.cancelled.load(Ordering::Acquire) {
            return;
        }
        let Some((idx, prio)) = core.next_block_with_priority() else {
            let notified = core.work_notify.notified();
            if core.cancelled.load(Ordering::Acquire) {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(250), notified).await;
            continue;
        };

        let lease = match core
            .broker
            .get()
            .acquire(&core.host_key, prio, Duration::from_secs(12))
            .await
        {
            Ok(l) => l,
            Err(_) => {
                core.requeue_without_penalty(idx);
                continue;
            }
        };

        if core.cancelled.load(Ordering::Acquire) {
            core.requeue_without_penalty(idx);
            return;
        }

        let (start, end) = core.block_range(idx);
        let expected_len = (end - start + 1) as usize;
        let mut req = core
            .http
            .get(&core.url)
            .header(header::RANGE, format!("bytes={start}-{end}"));
        for (k, v) in &core.headers {
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                req = req.header(name, val);
            }
        }

        let req_started = Instant::now();
        let resp = tokio::select! {
            _ = lease.cancel.cancelled() => {
                core.requeue_without_penalty(idx);
                continue;
            }
            res = tokio::time::timeout(Duration::from_secs(10), req.send()) => {
                match res {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => {
                        core.record_failure(idx, false, false, e.to_string());
                        continue;
                    }
                    Err(_) => {
                        core.record_failure(idx, false, false, "range request timed out".to_string());
                        continue;
                    }
                }
            }
        };

        let status = resp.status();
        let ver = resp.version();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = tokio::time::timeout(Duration::from_secs(2), resp.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let snippet: String = body.chars().take(240).collect();
            lease.record_throttle(status.as_u16(), &snippet);
            core.record_failure(idx, false, true, format!("HTTP {status}"));
            continue;
        }
        if status == StatusCode::NOT_FOUND
            || status == StatusCode::GONE
            || status == StatusCode::FORBIDDEN
        {
            let body = tokio::time::timeout(Duration::from_secs(2), resp.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let snippet: String = body.chars().take(240).collect();
            if status == StatusCode::FORBIDDEN && is_concurrency_limit_body(&body) {
                lease.record_throttle(status.as_u16(), &snippet);
                core.record_failure(idx, false, true, "max_concurrent_downloads".to_string());
                continue;
            }
            let clean_url = moviebox_tui::logging::sanitize_url(&core.url);
            log::warn!(
                "Reservoir {ver:?} HTTP {status} on block {idx} ({start}-{end}) url={clean_url} body={snippet}"
            );
            core.record_failure(
                idx,
                true,
                false,
                format!("Upstream rejected range with HTTP {status}"),
            );
            return;
        }
        if status != StatusCode::PARTIAL_CONTENT && status != StatusCode::OK {
            core.record_failure(idx, false, false, format!("Unexpected HTTP {status}"));
            continue;
        }
        if status == StatusCode::OK && start > 0 {
            core.record_failure(
                idx,
                true,
                false,
                "Upstream ignored byte-range request".to_string(),
            );
            return;
        }

        let mut buf = BytesMut::with_capacity(expected_len);
        let mut stream = resp.bytes_stream();
        let mut chunk_err: Option<String> = None;
        let mut preempted = false;
        loop {
            let next_item = tokio::select! {
                _ = lease.cancel.cancelled() => {
                    preempted = true;
                    break;
                }
                item = tokio::time::timeout(Duration::from_secs(12), stream.next()) => {
                    match item {
                        Ok(Some(v)) => v,
                        Ok(None) => break,
                        Err(_) => {
                            chunk_err = Some("block stream stalled".to_string());
                            break;
                        }
                    }
                }
            };
            if core.cancelled.load(Ordering::Acquire) {
                core.requeue_without_penalty(idx);
                return;
            }
            match next_item {
                Ok(chunk) => {
                    buf.extend_from_slice(&chunk);
                    if buf.len() >= expected_len {
                        buf.truncate(expected_len);
                        break;
                    }
                }
                Err(e) => {
                    chunk_err = Some(e.to_string());
                    break;
                }
            }
        }

        if preempted {
            core.requeue_without_penalty(idx);
            continue;
        }
        if let Some(err) = chunk_err {
            core.record_failure(idx, false, false, err);
            continue;
        }
        if buf.len() < expected_len {
            core.record_failure(
                idx,
                false,
                false,
                format!("short block read ({} < {expected_len})", buf.len()),
            );
            continue;
        }

        lease.record_success(expected_len as u64, req_started.elapsed());
        core.store_block(idx, buf.freeze());
    }
}

pub struct ReservoirHandle {
    token: String,
    pub local_url: String,
    pub total_size: u64,
    pub host_key: HostKey,
    core: Arc<ReservoirCore>,
    registry: ReservoirRegistry,
}

impl Drop for ReservoirHandle {
    fn drop(&mut self) {
        self.core.cancelled.store(true, Ordering::Release);
        self.core.work_notify.notify_waiters();
        self.core.ready_notify.notify_waiters();
        let token = self.token.clone();
        let registry = Arc::clone(&self.registry);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                registry.write().await.remove(&token);
            });
        }
    }
}

fn parse_total_size_from_content_range(val: &str) -> Option<u64> {
    let (_, total_str) = val.rsplit_once('/')?;
    let trimmed = total_str.trim();
    if trimmed == "*" {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

fn configured_concurrency(policy: HostPolicy) -> usize {
    std::env::var("MOVIEBOX_RESERVOIR_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, policy.max_limit.max(DEFAULT_CONCURRENCY)))
        .unwrap_or_else(|| policy.max_limit.clamp(2, DEFAULT_CONCURRENCY))
}

fn configured_window_blocks(block_size: u64) -> usize {
    std::env::var("MOVIEBOX_RESERVOIR_WINDOW_BLOCKS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(8, 128))
        .unwrap_or_else(|| (DEFAULT_WINDOW_BYTES / block_size.max(1)).clamp(16, 64) as usize)
}

pub async fn attach_reservoir(
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    min_size: Option<u64>,
) -> ReservoirAttach {
    attach_reservoir_with_broker(
        Arc::new(HostBrokerRef::Global(HostBroker::global())),
        http,
        url,
        headers,
        min_size,
    )
    .await
}

async fn attach_reservoir_with_broker(
    broker: Arc<HostBrokerRef>,
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    min_size: Option<u64>,
) -> ReservoirAttach {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return ReservoirAttach::DirectAllowed {
            reason: "local_or_non_http",
        };
    }
    let clean_path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if clean_path.ends_with(".m3u8") || clean_path.ends_with(".mpd") {
        return ReservoirAttach::DirectAllowed {
            reason: "manifest_stream",
        };
    }

    let host_key = HostKey::from_url(url);
    let policy = broker.get().policy_for_host(&host_key);
    let client = build_reservoir_http(policy, http);

    // 64 KiB single-RTT probe through the global HostBroker at PinnedMeta priority.
    // Retries transient concurrency caps up to 3x instead of falling back to 0.27x direct.
    let probe_end = PROBE_BYTES.saturating_sub(1);
    let mut probe_result: Option<(u64, Bytes)> = None;
    for attempt in 0..3u32 {
        let lease = match broker
            .get()
            .acquire(&host_key, FetchPriority::PinnedMeta, Duration::from_secs(10))
            .await
        {
            Ok(l) => l,
            Err(e) => {
                if attempt == 2 {
                    return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
                        "Host {} saturated waiting for probe lease: {e}",
                        host_key.0
                    )));
                }
                continue;
            }
        };

        let mut probe_req = client
            .get(url)
            .header(header::RANGE, format!("bytes=0-{probe_end}"));
        for (k, v) in headers {
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                probe_req = probe_req.header(name, val);
            }
        }

        let started = Instant::now();
        let resp = match tokio::time::timeout(PROBE_TIMEOUT, probe_req.send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                if attempt == 2 {
                    return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
                        "Reservoir probe error on {}: {e}",
                        host_key.0
                    )));
                }
                tokio::time::sleep(Duration::from_millis(300 * (attempt as u64 + 1))).await;
                continue;
            }
            Err(_) => {
                if attempt == 2 {
                    return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
                        "Reservoir probe timed out on {}",
                        host_key.0
                    )));
                }
                continue;
            }
        };

        let status = resp.status();
        let ver = resp.version();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = tokio::time::timeout(Duration::from_secs(2), resp.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let snippet: String = body.chars().take(240).collect();
            lease.record_throttle(status.as_u16(), &snippet);
            if attempt == 2 {
                return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
                    "Upstream {} rate-limited probe (HTTP {status})",
                    host_key.0
                )));
            }
            continue;
        }
        if status == StatusCode::NOT_FOUND
            || status == StatusCode::GONE
            || status == StatusCode::FORBIDDEN
        {
            let body = tokio::time::timeout(Duration::from_secs(2), resp.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let snippet: String = body.chars().take(240).collect();
            if status == StatusCode::FORBIDDEN && is_concurrency_limit_body(&body) {
                lease.record_throttle(status.as_u16(), &snippet);
                if attempt == 2 {
                    return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
                        "Upstream {} reached max_concurrent_downloads during probe",
                        host_key.0
                    )));
                }
                continue;
            }
            log::warn!(
                "Reservoir probe fatal ({ver:?} HTTP {status}) url={} body={snippet}",
                moviebox_tui::logging::sanitize_url(url)
            );
            return ReservoirAttach::UpstreamFatal(ApiError::upstream(format!(
                "Upstream rejected probe with HTTP {status}"
            )));
        }
        if status == StatusCode::OK {
            return ReservoirAttach::DirectAllowed {
                reason: "non_range_upstream",
            };
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
                "Unexpected probe HTTP {status} on {}",
                host_key.0
            )));
        }

        let Some(total_size) = resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_total_size_from_content_range)
        else {
            return ReservoirAttach::DirectAllowed {
                reason: "missing_content_range_total",
            };
        };

        if total_size < min_size.unwrap_or(MIN_RESERVOIR_FILE_SIZE) {
            return ReservoirAttach::DirectAllowed {
                reason: "small_file",
            };
        }

        let expected = (probe_end + 1).min(total_size) as usize;
        let mut pbuf = BytesMut::with_capacity(expected);
        let mut stream = resp.bytes_stream();
        while let Some(item) = tokio::time::timeout(PROBE_TIMEOUT, stream.next())
            .await
            .ok()
            .flatten()
        {
            let Ok(chunk) = item else {
                break;
            };
            pbuf.extend_from_slice(&chunk);
            if pbuf.len() >= expected {
                pbuf.truncate(expected);
                break;
            }
        }
        lease.record_success(pbuf.len() as u64, started.elapsed());
        probe_result = Some((total_size, pbuf.freeze()));
        break;
    }

    let Some((total_size, _head_sample)) = probe_result else {
        return ReservoirAttach::HostSaturated(ApiError::host_saturated(format!(
            "Host {} saturated during reservoir probe",
            host_key.0
        )));
    };

    let Some((srv_port, srv_registry)) = ensure_loopback_server().await else {
        return ReservoirAttach::DirectAllowed {
            reason: "loopback_unavailable",
        };
    };

    let block_size = policy.default_block_bytes;
    let total_blocks = total_size.div_ceil(block_size);
    let mut pinned = HashSet::new();
    pinned.insert(0);
    if total_blocks > 1 {
        pinned.insert(1);
    }
    if total_blocks > 2 {
        pinned.insert(total_blocks - 1);
    }

    let workers = configured_concurrency(policy);
    let window_blocks = configured_window_blocks(block_size);
    let core = Arc::new(ReservoirCore {
        http: client,
        broker,
        host_key: host_key.clone(),
        url: url.to_string(),
        headers: headers.to_vec(),
        total_size,
        block_size,
        total_blocks,
        window_blocks,
        pinned,
        blocks: Mutex::new(HashMap::new()),
        in_flight: Mutex::new(HashSet::new()),
        failed: Mutex::new(HashMap::new()),
        cursor_block: AtomicU64::new(0),
        demand_block: Mutex::new(None),
        fatal_error: Mutex::new(None),
        cancelled: AtomicBool::new(false),
        work_notify: Notify::new(),
        ready_notify: Notify::new(),
    });

    for _ in 0..workers {
        tokio::spawn(run_worker(Arc::clone(&core)));
    }

    let token = uuid::Uuid::new_v4().simple().to_string();
    srv_registry
        .write()
        .await
        .insert(token.clone(), Arc::clone(&core));

    let local_url = format!("http://127.0.0.1:{srv_port}/r/{token}/media");
    log::info!(
        "Created Reservoir v2 host={} ({:.1} MiB, {total_blocks}x{}KiB blocks, {workers} workers, window={window_blocks})",
        host_key.0,
        total_size as f64 / (1024.0 * 1024.0),
        block_size / 1024,
    );
    ReservoirAttach::Attached(Arc::new(ReservoirHandle {
        token,
        local_url,
        total_size,
        host_key,
        core,
        registry: srv_registry,
    }))
}

async fn handle_reservoir_req(
    State(registry): State<ReservoirRegistry>,
    Path(token): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let core = {
        let map = registry.read().await;
        map.get(&token).cloned()
    };
    let Some(core) = core else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    };

    let range_str = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    let (status, start, end) = match range_str {
        Some(raw) => match parse_range_header(raw, core.total_size) {
            Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
            None => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{}", core.total_size))
                    .body(Body::empty())
                    .unwrap_or_else(|_| Response::new(Body::empty()));
            }
        },
        None => (StatusCode::OK, 0, core.total_size.saturating_sub(1)),
    };

    let content_len = end.saturating_sub(start).saturating_add(1);
    let mut builder = Response::builder()
        .status(status)
        .header(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"))
        .header(header::CONTENT_LENGTH, content_len.to_string())
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", core.total_size),
        );
    }
    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }

    let body_stream = async_stream_bytes(Arc::clone(&core), start, end);
    builder
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn parse_range_header(raw: &str, total_size: u64) -> Option<(u64, u64)> {
    let spec = raw.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix = end_s.trim().parse::<u64>().ok()?;
        if suffix == 0 || total_size == 0 {
            return None;
        }
        let start = total_size.saturating_sub(suffix);
        return Some((start, total_size - 1));
    }
    let start = start_s.trim().parse::<u64>().ok()?;
    if start >= total_size {
        return None;
    }
    let end = if end_s.trim().is_empty() {
        total_size - 1
    } else {
        end_s.trim().parse::<u64>().ok()?.min(total_size - 1)
    };
    (start <= end).then_some((start, end))
}

fn async_stream_bytes(
    core: Arc<ReservoirCore>,
    start: u64,
    end: u64,
) -> impl futures::Stream<Item = Result<Bytes, Infallible>> + Send + 'static {
    futures::stream::unfold((core, start, end), |(core, pos, end)| async move {
        if pos > end {
            return None;
        }
        let block_idx = pos / core.block_size;
        let block_start = block_idx * core.block_size;
        match core.get_block(block_idx).await {
            Ok(block) => {
                let slice_start = (pos - block_start) as usize;
                let max_in_block = (block.len() as u64).saturating_sub(pos - block_start);
                let remaining = end - pos + 1;
                let take = remaining.min(max_in_block) as usize;
                if take == 0 {
                    return None;
                }
                let out = block.slice(slice_start..slice_start + take);
                let next_pos = pos + take as u64;
                core.cursor_block
                    .store(next_pos / core.block_size, Ordering::Release);
                core.work_notify.notify_waiters();
                Some((Ok(out), (core, next_pos, end)))
            }
            Err(err) => {
                log::warn!("Reservoir read stopped at byte {pos}: {err}");
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn parses_content_range_and_byte_ranges() {
        assert_eq!(
            parse_total_size_from_content_range("bytes 0-65535/2739345782"),
            Some(2739345782)
        );
        assert_eq!(parse_total_size_from_content_range("bytes 0-0/*"), None);
        assert_eq!(parse_range_header("bytes=0-10", 100), Some((0, 10)));
        assert_eq!(parse_range_header("bytes=50-", 100), Some((50, 99)));
        assert_eq!(parse_range_header("bytes=-16", 100), Some((84, 99)));
        assert_eq!(parse_range_header("bytes=100-120", 100), None);
    }

    #[tokio::test]
    async fn parallel_reservoir_serves_exact_bytes_across_ranges_and_seeks() {
        let total = 5 * 1024 * 1024usize;
        let payload = Arc::new(
            (0..total)
                .map(|i| ((i * 31 + 7) % 251) as u8)
                .collect::<Vec<u8>>(),
        );
        let p_clone = Arc::clone(&payload);
        let app = Router::new().route(
            "/video.mkv",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&p_clone);
                async move {
                    let total_len = data.len() as u64;
                    let raw = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
                    if let Some(spec) = raw
                        && let Some((s, e)) = parse_range_header(spec, total_len)
                    {
                        let slice = Bytes::copy_from_slice(&data[s as usize..=e as usize]);
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_RANGE, format!("bytes {s}-{e}/{total_len}"))
                            .header(header::ACCEPT_RANGES, "bytes")
                            .body(Body::from(slice))
                            .expect("206 resp");
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .body(Body::from(Bytes::copy_from_slice(&data)))
                        .expect("200 resp")
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let broker = Arc::new(HostBrokerRef::Local(HostBroker::new()));
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/video.mkv");
        let ReservoirAttach::Attached(resv) =
            attach_reservoir_with_broker(broker, &client, &url, &[], Some(1024)).await
        else {
            panic!("expected Attached");
        };

        let r1 = client
            .get(&resv.local_url)
            .header(header::RANGE, "bytes=1900000-4300000")
            .send()
            .await
            .expect("range req");
        assert_eq!(r1.status(), StatusCode::PARTIAL_CONTENT);
        let b1 = r1.bytes().await.expect("bytes");
        assert_eq!(&b1[..], &payload[1900000..=4300000]);

        let r2 = client
            .get(&resv.local_url)
            .header(header::RANGE, format!("bytes={}-{}", total - 12345, total - 1))
            .send()
            .await
            .expect("tail req");
        assert_eq!(r2.status(), StatusCode::PARTIAL_CONTENT);
        let b2 = r2.bytes().await.expect("tail bytes");
        assert_eq!(&b2[..], &payload[total - 12345..total]);

        let local_url = resv.local_url.clone();
        drop(resv);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let gone = client.get(&local_url).send().await.expect("after drop");
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);

        server_task.abort();
    }

    #[tokio::test]
    async fn pixeldrain_max_concurrent_downloads_retries_through_broker() {
        let total = 3 * 1024 * 1024usize;
        let payload = Arc::new(
            (0..total)
                .map(|i| ((i * 17 + 3) % 251) as u8)
                .collect::<Vec<u8>>(),
        );
        let p_clone = Arc::clone(&payload);
        let throttled = Arc::new(AtomicUsize::new(0));
        let t_clone = Arc::clone(&throttled);

        let app = Router::new().route(
            "/pixeldrain.dev/api/file/test",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&p_clone);
                let t = Arc::clone(&t_clone);
                async move {
                    let total_len = data.len() as u64;
                    let raw = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
                    if let Some(spec) = raw
                        && let Some((s, e)) = parse_range_header(spec, total_len)
                    {
                        if s >= 1024 * 1024 && t.fetch_add(1, Ordering::AcqRel) < 2 {
                            return Response::builder()
                                .status(StatusCode::FORBIDDEN)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Body::from(
                                    r#"{"success":false,"value":"max_concurrent_downloads","message":"limit"}"#,
                                ))
                                .expect("403 resp");
                        }
                        let slice = Bytes::copy_from_slice(&data[s as usize..=e as usize]);
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_RANGE, format!("bytes {s}-{e}/{total_len}"))
                            .header(header::ACCEPT_RANGES, "bytes")
                            .body(Body::from(slice))
                            .expect("206 resp");
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from(Bytes::copy_from_slice(&data)))
                        .expect("200 resp")
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let broker = Arc::new(HostBrokerRef::Local(HostBroker::new()));
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/pixeldrain.dev/api/file/test");
        let ReservoirAttach::Attached(resv) =
            attach_reservoir_with_broker(Arc::clone(&broker), &client, &url, &[], Some(1024)).await
        else {
            panic!("expected Attached");
        };

        let resp = client
            .get(&resv.local_url)
            .header(header::RANGE, "bytes=900000-2500000")
            .send()
            .await
            .expect("range req");
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        let bytes = resp.bytes().await.expect("bytes");
        assert_eq!(&bytes[..], &payload[900000..=2500000]);
        assert!(throttled.load(Ordering::Acquire) >= 2);
        assert_eq!(broker.get().recent_throttles(&resv.host_key), 2);

        drop(resv);
        server_task.abort();
    }

    #[tokio::test]
    async fn saturated_probe_returns_host_saturated_not_direct_fallback() {
        let app = Router::new().route(
            "/pixeldrain.dev/api/file/busy",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"success":false,"value":"max_concurrent_downloads","message":"busy"}"#,
                    ))
                    .expect("403 resp")
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let broker = Arc::new(HostBrokerRef::Local(HostBroker::new()));
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/pixeldrain.dev/api/file/busy");
        match attach_reservoir_with_broker(broker, &client, &url, &[], Some(1024)).await {
            ReservoirAttach::HostSaturated(err) => assert_eq!(err.code, "HOST_SATURATED"),
            _ => panic!("expected HostSaturated instead of silent direct fallback"),
        }
        server_task.abort();
    }
}
