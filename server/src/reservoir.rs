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
use tokio::sync::{Notify, OnceCell, RwLock};
use tokio_stream::StreamExt;

pub const DEFAULT_BLOCK_SIZE: u64 = 2 * 1024 * 1024;
pub const DEFAULT_WINDOW_BLOCKS: usize = 48; // 96 MiB sliding ahead-of-cursor reservoir
pub const DEFAULT_CONCURRENCY: usize = 6;
const MIN_RESERVOIR_FILE_SIZE: u64 = 8 * 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const BLOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BLOCK_RETRIES: u32 = 5;

type ReservoirRegistry = Arc<RwLock<HashMap<String, Arc<ReservoirCore>>>>;

struct LoopbackServer {
    port: u16,
    registry: ReservoirRegistry,
}

static LOOPBACK: OnceCell<Result<LoopbackServer, String>> = OnceCell::const_new();

async fn ensure_loopback_server() -> Option<&'static LoopbackServer> {
    let res = LOOPBACK
        .get_or_init(|| async {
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
        })
        .await;
    match res {
        Ok(srv) => Some(srv),
        Err(err) => {
            log::warn!("{err}");
            None
        }
    }
}

struct ReservoirCore {
    http: reqwest::Client,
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

impl ReservoirCore {
    fn block_range(&self, idx: u64) -> (u64, u64) {
        let start = idx * self.block_size;
        let end = (start + self.block_size).min(self.total_size).saturating_sub(1);
        (start, end)
    }

    fn is_pinned(&self, idx: u64) -> bool {
        self.pinned.contains(&idx)
    }

    fn next_block_to_fetch(&self) -> Option<u64> {
        if self.cancelled.load(Ordering::Acquire) {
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
            return Some(d);
        }

        // 2. Pinned header/tail blocks keep ffprobe & MKV Cues seeks instant in RAM.
        let mut pinned_sorted: Vec<u64> = self.pinned.iter().copied().collect();
        pinned_sorted.sort_unstable();
        for p in pinned_sorted {
            if eligible(p) {
                in_flight.insert(p);
                return Some(p);
            }
        }

        // 3. Sliding ahead-of-cursor window ("capacitor" reservoir).
        let cursor = self.cursor_block.load(Ordering::Acquire);
        let limit = (cursor + self.window_blocks as u64).min(self.total_blocks);
        for idx in cursor..limit {
            if eligible(idx) {
                in_flight.insert(idx);
                return Some(idx);
            }
        }
        None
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
            // Evict far-behind/out-of-window blocks to keep RAM strictly bounded.
            if blocks.len() > self.window_blocks + self.pinned.len() + 6 {
                blocks.retain(|&k, _| self.is_pinned(k) || (k >= keep_min && k <= keep_max));
            }
        }
        self.ready_notify.notify_waiters();
        self.work_notify.notify_one();
    }

    fn record_failure(&self, idx: u64, fatal: bool, msg: String) {
        if let Ok(mut in_flight) = self.in_flight.lock() {
            in_flight.remove(&idx);
        }
        if fatal {
            if let Ok(mut f) = self.fatal_error.lock() {
                *f = Some(msg);
            }
            self.ready_notify.notify_waiters();
            return;
        }
        let attempts = if let Ok(mut failed) = self.failed.lock() {
            let entry = failed.entry(idx).or_insert((0, Instant::now()));
            entry.0 += 1;
            let backoff_ms = 250u64.saturating_mul(1 << entry.0.min(4));
            entry.1 = Instant::now() + Duration::from_millis(backoff_ms);
            entry.0
        } else {
            MAX_BLOCK_RETRIES
        };
        if attempts >= MAX_BLOCK_RETRIES {
            if let Ok(mut f) = self.fatal_error.lock() {
                *f = Some(format!("Block {idx} failed after {attempts} attempts: {msg}"));
            }
            self.ready_notify.notify_waiters();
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
        let Some(idx) = core.next_block_to_fetch() else {
            let notified = core.work_notify.notified();
            if core.cancelled.load(Ordering::Acquire) {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), notified).await;
            continue;
        };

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

        let resp = match tokio::time::timeout(Duration::from_secs(10), req.send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                core.record_failure(idx, false, e.to_string());
                continue;
            }
            Err(_) => {
                core.record_failure(idx, false, "range request timed out".to_string());
                continue;
            }
        };

        let status = resp.status();
        if status == StatusCode::NOT_FOUND || status == StatusCode::GONE || status == StatusCode::FORBIDDEN {
            core.record_failure(idx, true, format!("Upstream rejected range with HTTP {status}"));
            continue;
        }
        if status != StatusCode::PARTIAL_CONTENT && status != StatusCode::OK {
            core.record_failure(idx, false, format!("Unexpected HTTP {status}"));
            continue;
        }
        if status == StatusCode::OK && start > 0 {
            core.record_failure(idx, true, "Upstream ignored byte-range request".to_string());
            continue;
        }

        let mut buf = BytesMut::with_capacity(expected_len);
        let mut stream = resp.bytes_stream();
        let mut chunk_err: Option<String> = None;
        while let Some(item) = tokio::time::timeout(Duration::from_secs(12), stream.next())
            .await
            .ok()
            .flatten()
        {
            if core.cancelled.load(Ordering::Acquire) {
                core.record_failure(idx, false, "cancelled".to_string());
                return;
            }
            match item {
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

        if let Some(err) = chunk_err {
            core.record_failure(idx, false, err);
            continue;
        }
        if buf.len() < expected_len {
            core.record_failure(
                idx,
                false,
                format!("short block read ({} < {expected_len})", buf.len()),
            );
            continue;
        }

        core.store_block(idx, buf.freeze());
    }
}

pub struct ReservoirHandle {
    token: String,
    pub local_url: String,
    pub total_size: u64,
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

fn configured_concurrency() -> usize {
    std::env::var("MOVIEBOX_RESERVOIR_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 12))
        .unwrap_or(DEFAULT_CONCURRENCY)
}

fn configured_window_blocks() -> usize {
    std::env::var("MOVIEBOX_RESERVOIR_WINDOW_BLOCKS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(8, 128))
        .unwrap_or(DEFAULT_WINDOW_BLOCKS)
}

pub async fn create_reservoir(
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    min_size: Option<u64>,
) -> Option<Arc<ReservoirHandle>> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return None;
    }
    let clean_path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if clean_path.ends_with(".m3u8") || clean_path.ends_with(".mpd") {
        return None;
    }

    let mut probe_req = http.get(url).header(header::RANGE, "bytes=0-0");
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            probe_req = probe_req.header(name, val);
        }
    }
    let resp = tokio::time::timeout(PROBE_TIMEOUT, probe_req.send())
        .await
        .ok()?
        .ok()?;
    if resp.status() != StatusCode::PARTIAL_CONTENT {
        return None;
    }
    let total_size = resp
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_total_size_from_content_range)?;
    if total_size < min_size.unwrap_or(MIN_RESERVOIR_FILE_SIZE) {
        return None;
    }

    let srv = ensure_loopback_server().await?;
    let block_size = DEFAULT_BLOCK_SIZE;
    let total_blocks = total_size.div_ceil(block_size);
    let mut pinned = HashSet::new();
    pinned.insert(0);
    if total_blocks > 1 {
        pinned.insert(1);
    }
    if total_blocks > 2 {
        pinned.insert(total_blocks - 1);
    }

    let concurrency = configured_concurrency();
    let window_blocks = configured_window_blocks();
    let core = Arc::new(ReservoirCore {
        http: http.clone(),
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

    for _ in 0..concurrency {
        tokio::spawn(run_worker(Arc::clone(&core)));
    }

    let token = uuid::Uuid::new_v4().simple().to_string();
    srv.registry
        .write()
        .await
        .insert(token.clone(), Arc::clone(&core));

    let local_url = format!("http://127.0.0.1:{}/r/{token}/media", srv.port);
    log::info!(
        "Created byte-range reservoir ({:.1} MiB, {total_blocks} blocks, {concurrency} workers, window={window_blocks})",
        total_size as f64 / (1024.0 * 1024.0),
    );
    Some(Arc::new(ReservoirHandle {
        token,
        local_url,
        total_size,
        core,
        registry: Arc::clone(&srv.registry),
    }))
}

fn parse_range_header(raw: &str, total: u64) -> Option<(u64, u64)> {
    let spec = raw.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
    if start_s.is_empty() {
        let suffix = end_s.parse::<u64>().ok()?;
        if suffix == 0 || total == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start = start_s.parse::<u64>().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end).then_some((start, end))
}

async fn handle_reservoir_req(
    State(registry): State<ReservoirRegistry>,
    Path(token): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(core) = registry.read().await.get(&token).cloned() else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    };

    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (start, end, status) = if let Some(raw) = range_hdr {
        match parse_range_header(raw, core.total_size) {
            Some((s, e)) => (s, e, StatusCode::PARTIAL_CONTENT),
            None => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes */{}", core.total_size),
                    )
                    .body(Body::empty())
                    .unwrap_or_else(|_| Response::new(Body::empty()));
            }
        }
    } else {
        (0, core.total_size.saturating_sub(1), StatusCode::OK)
    };

    let content_len = end.saturating_sub(start) + 1;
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

    let core_stream = Arc::clone(&core);
    let body_stream = async_stream_bytes(core_stream, start, end);
    builder
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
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
                // Advance cursor hint so workers immediately prefetch the next block.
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

    #[test]
    fn parses_content_range_and_byte_ranges() {
        assert_eq!(parse_total_size_from_content_range("bytes 0-0/2739345782"), Some(2739345782));
        assert_eq!(parse_total_size_from_content_range("bytes 0-0/*"), None);
        assert_eq!(parse_range_header("bytes=0-10", 100), Some((0, 10)));
        assert_eq!(parse_range_header("bytes=50-", 100), Some((50, 99)));
        assert_eq!(parse_range_header("bytes=-16", 100), Some((84, 99)));
        assert_eq!(parse_range_header("bytes=100-120", 100), None);
    }

    #[tokio::test]
    async fn parallel_reservoir_serves_exact_bytes_across_ranges_and_seeks() {
        // 5 MiB synthetic buffer (spans 3 blocks of 2 MiB each)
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

        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/video.mkv");
        let resv = create_reservoir(&client, &url, &[], Some(1024))
            .await
            .expect("reservoir created");

        // Mid-file range crossing block 0->1->2 boundary
        let r1 = client
            .get(&resv.local_url)
            .header(header::RANGE, "bytes=1900000-4300000")
            .send()
            .await
            .expect("range req");
        assert_eq!(r1.status(), StatusCode::PARTIAL_CONTENT);
        let b1 = r1.bytes().await.expect("bytes");
        assert_eq!(&b1[..], &payload[1900000..=4300000]);

        // Tail range (MKV Cues region)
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
}
