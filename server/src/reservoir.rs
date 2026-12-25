use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use bytes::{Bytes, BytesMut};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
#[cfg(not(test))]
use tokio::sync::OnceCell;
use tokio::sync::{Notify, RwLock};
use tokio_stream::StreamExt;

use crate::cache::CacheLayer;
use crate::host_broker::{
    FetchPriority, HostBroker, HostKey, HostPolicy, is_concurrency_limit_body,
};
use crate::mkv_cues::{MkvCuesIndex, build_mkv_stream_prefix, parse_cues, parse_mkv_header};
use crate::state::ApiError;

pub const DEFAULT_BLOCK_SIZE: u64 = 2 * 1024 * 1024;
pub const DEFAULT_WINDOW_BYTES: u64 = 48 * 1024 * 1024; // 48 MiB per-session RAM window
pub const DEFAULT_CONCURRENCY: usize = 6;
const GLOBAL_RAM_CEILING_BYTES: usize = 384 * 1024 * 1024; // 384 MiB global RAM cap
const DISK_CACHE_HARD_CAP_BYTES: u64 = 8 * 1024 * 1024 * 1024; // 8 GiB (safe on 48 GiB OCI disk)
const DISK_CACHE_EVICT_TARGET_BYTES: u64 = 6 * 1024 * 1024 * 1024;
const DISK_CACHE_SWEEP_TRIGGER_BYTES: u64 = 7 * 1024 * 1024 * 1024;
const MIN_RESERVOIR_FILE_SIZE: u64 = 8 * 1024 * 1024;
const PROBE_BYTES: u64 = 64 * 1024; // 64 KiB single-RTT probe returns Content-Range + EBML header
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const BLOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BLOCK_RETRIES: u32 = 5;
const MAX_RATE_LIMIT_RETRIES: u32 = 12;
const CUES_REDIS_TTL_SECS: u64 = 604_800; // 7 days

static GLOBAL_RAM_BYTES: AtomicUsize = AtomicUsize::new(0);
static DISK_CACHE_ROOT: OnceLock<PathBuf> = OnceLock::new();
static DISK_WRITER_TX: OnceLock<std::sync::mpsc::SyncSender<DiskWriteJob>> = OnceLock::new();
static DISK_SWEEP_RUNNING: AtomicBool = AtomicBool::new(false);

struct DiskWriteJob {
    root: PathBuf,
    media_id: String,
    block_size: u64,
    idx: u64,
    data: Bytes,
}

/// Return current global RAM/disk tier metrics for `/api/internal/metrics`.
pub fn runtime_stats() -> serde_json::Value {
    serde_json::json!({
        "ram_bytes": GLOBAL_RAM_BYTES.load(Ordering::Acquire),
        "ram_ceiling_bytes": GLOBAL_RAM_CEILING_BYTES,
        "disk_cap_bytes": DISK_CACHE_HARD_CAP_BYTES,
        "disk_trigger_bytes": DISK_CACHE_SWEEP_TRIGGER_BYTES,
        "disk_root": DISK_CACHE_ROOT.get().map(|p| p.display().to_string()),
    })
}

/// Configure the Tier-2 SSD cache directory (`/data/cache/reservoir` inside Docker).
pub fn configure_disk_cache_root(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = DISK_CACHE_ROOT.set(dir.to_path_buf());
    let _ = ensure_disk_writer();
}

fn ensure_disk_writer() -> Option<&'static std::sync::mpsc::SyncSender<DiskWriteJob>> {
    DISK_CACHE_ROOT.get()?;
    Some(DISK_WRITER_TX.get_or_init(|| {
        // Dedicated blocking writer thread keeps SSD writes off Tokio workers
        // and survives across per-test runtimes without orphaned channels.
        let (tx, rx) = std::sync::mpsc::sync_channel::<DiskWriteJob>(64);
        let _ = std::thread::Builder::new()
            .name("reservoir-disk-writer".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let dir = job
                        .root
                        .join(&job.media_id)
                        .join(job.block_size.to_string());
                    if std::fs::create_dir_all(&dir).is_ok() {
                        let tmp = dir.join(format!("{}.blk.tmp", job.idx));
                        let dst = dir.join(format!("{}.blk", job.idx));
                        if std::fs::write(&tmp, &job.data).is_ok() {
                            let _ = std::fs::rename(&tmp, &dst);
                        }
                    }
                    if DISK_SWEEP_RUNNING
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        sweep_disk_cache_dir(
                            &job.root,
                            DISK_CACHE_SWEEP_TRIGGER_BYTES,
                            DISK_CACHE_EVICT_TARGET_BYTES,
                        );
                        DISK_SWEEP_RUNNING.store(false, Ordering::Release);
                    }
                }
            });
        tx
    }))
}

fn disk_block_path(root: &Path, media_id: &str, block_size: u64, idx: u64) -> PathBuf {
    root.join(media_id)
        .join(block_size.to_string())
        .join(format!("{idx}.blk"))
}

fn sweep_disk_cache_dir(root: &Path, trigger_bytes: u64, target_bytes: u64) {
    let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total_bytes = 0u64;
    let Ok(media_dirs) = std::fs::read_dir(root) else {
        return;
    };
    for m_ent in media_dirs.flatten() {
        let Ok(sz_dirs) = std::fs::read_dir(m_ent.path()) else {
            continue;
        };
        for s_ent in sz_dirs.flatten() {
            let Ok(files) = std::fs::read_dir(s_ent.path()) else {
                continue;
            };
            for f_ent in files.flatten() {
                let p = f_ent.path();
                if p.extension().and_then(|e| e.to_str()) != Some("blk") {
                    continue;
                }
                if let Ok(meta) = f_ent.metadata() {
                    let len = meta.len();
                    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    total_bytes = total_bytes.saturating_add(len);
                    entries.push((mtime, len, p));
                }
            }
        }
    }
    if total_bytes <= trigger_bytes.min(DISK_CACHE_HARD_CAP_BYTES) {
        return;
    }
    entries.sort_by_key(|(mtime, _, _)| *mtime);
    for (_, len, path) in entries {
        if total_bytes <= target_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

/// Canonical cache key stripping expiring signed query tokens so re-resolved URLs
/// hit the exact same Tier-2 SSD blocks and MKV Cues index.
pub fn canonical_media_id(host_key: &HostKey, raw_url: &str, total_size: u64) -> String {
    let clean_path = raw_url.split(['?', '#']).next().unwrap_or(raw_url);
    let path_only = url::Url::parse(clean_path)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| clean_path.to_string());
    let mut hasher = Sha256::new();
    hasher.update(host_key.0.as_bytes());
    hasher.update(b"|");
    hasher.update(path_only.as_bytes());
    hasher.update(b"|");
    hasher.update(total_size.to_string().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

fn build_reservoir_http(policy: HostPolicy, fallback: &reqwest::Client) -> reqwest::Client {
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
    cache: Option<Arc<CacheLayer>>,
    disk_root: Option<PathBuf>,
    host_key: HostKey,
    media_id: String,
    url: String,
    headers: Vec<(String, String)>,
    total_size: u64,
    block_size: u64,
    total_blocks: u64,
    window_blocks: usize,
    pinned: HashSet<u64>,
    blocks: Mutex<HashMap<u64, Bytes>>,
    local_ram_bytes: AtomicUsize,
    in_flight: Mutex<HashSet<u64>>,
    failed: Mutex<HashMap<u64, (u32, Instant)>>,
    cursor_block: AtomicU64,
    demand_block: Mutex<Option<u64>>,
    cues: Mutex<Option<MkvCuesIndex>>,
    cues_attempted: AtomicBool,
    mkv_prefix: Mutex<Option<Bytes>>,
    fatal_error: Mutex<Option<String>>,
    cancelled: AtomicBool,
    work_notify: Notify,
    ready_notify: Notify,
}

impl Drop for ReservoirCore {
    fn drop(&mut self) {
        let held = self.local_ram_bytes.swap(0, Ordering::AcqRel);
        if held > 0 {
            GLOBAL_RAM_BYTES
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    Some(cur.saturating_sub(held))
                })
                .ok();
        }
    }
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

    fn add_ram_bytes(&self, n: usize) {
        self.local_ram_bytes.fetch_add(n, Ordering::AcqRel);
        GLOBAL_RAM_BYTES.fetch_add(n, Ordering::AcqRel);
    }

    fn sub_ram_bytes(&self, n: usize) {
        self.local_ram_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                Some(cur.saturating_sub(n))
            })
            .ok();
        GLOBAL_RAM_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                Some(cur.saturating_sub(n))
            })
            .ok();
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

        if let Ok(dem) = self.demand_block.lock()
            && let Some(d) = *dem
            && eligible(d)
        {
            in_flight.insert(d);
            return Some((d, FetchPriority::DemandActive));
        }

        let mut pinned_sorted: Vec<u64> = self.pinned.iter().copied().collect();
        pinned_sorted.sort_unstable();
        for p in pinned_sorted {
            if eligible(p) {
                in_flight.insert(p);
                return Some((p, FetchPriority::PinnedMeta));
            }
        }

        let cursor = self.cursor_block.load(Ordering::Acquire);
        let effective_window = if GLOBAL_RAM_BYTES.load(Ordering::Acquire) > GLOBAL_RAM_CEILING_BYTES
        {
            8usize
        } else {
            self.window_blocks
        };
        let limit = (cursor + effective_window as u64).min(self.total_blocks);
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

    fn store_block(&self, idx: u64, data: Bytes, spill_to_disk: bool) {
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

        if spill_to_disk
            && let Some(ref root) = self.disk_root
            && let Some(tx) = ensure_disk_writer()
        {
            let _ = tx.try_send(DiskWriteJob {
                root: root.clone(),
                media_id: self.media_id.clone(),
                block_size: self.block_size,
                idx,
                data: data.clone(),
            });
        }

        let cursor = self.cursor_block.load(Ordering::Acquire);
        let pressure = GLOBAL_RAM_BYTES.load(Ordering::Acquire) > GLOBAL_RAM_CEILING_BYTES;
        let keep_min = if pressure {
            cursor
        } else {
            cursor.saturating_sub(2)
        };
        let keep_max = if pressure {
            cursor + 8
        } else {
            cursor + self.window_blocks as u64 + 4
        };

        let mut evicted_bytes = 0usize;
        let added_bytes = data.len();
        if let Ok(mut blocks) = self.blocks.lock() {
            if let Some(prev) = blocks.insert(idx, data) {
                evicted_bytes = evicted_bytes.saturating_add(prev.len());
            }
            if pressure || blocks.len() > self.window_blocks + self.pinned.len() + 6 {
                blocks.retain(|&k, v| {
                    let keep = self.is_pinned(k) || (k >= keep_min && k <= keep_max);
                    if !keep {
                        evicted_bytes = evicted_bytes.saturating_add(v.len());
                    }
                    keep
                });
            }
        }
        if added_bytes >= evicted_bytes {
            self.add_ram_bytes(added_bytes - evicted_bytes);
        } else {
            self.sub_ram_bytes(evicted_bytes - added_bytes);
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
            let backoff_ms = base
                .saturating_mul(1 << entry.0.saturating_sub(1).min(3))
                .min(2500);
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

    fn try_disk_hit(&self, idx: u64) -> Option<PathBuf> {
        let root = self.disk_root.as_ref()?;
        let p = disk_block_path(root, &self.media_id, self.block_size, idx);
        p.is_file().then_some(p)
    }

    fn maybe_parse_cues_from_pinned(self: &Arc<Self>) {
        if self.cues_attempted.load(Ordering::Acquire) {
            return;
        }
        if self.cues.lock().ok().is_some_and(|c| c.is_some()) {
            return;
        }
        let (b0, tail_opt) = {
            let Ok(blocks) = self.blocks.lock() else {
                return;
            };
            let Some(b0) = blocks.get(&0).cloned() else {
                return;
            };
            let tail = blocks.get(&(self.total_blocks.saturating_sub(1))).cloned();
            (b0, tail)
        };
        let Some(meta) = parse_mkv_header(&b0) else {
            self.cues_attempted.store(true, Ordering::Release);
            return;
        };
        let Some(cues_abs) = meta.cues_abs_offset else {
            return;
        };
        let cues_blk = cues_abs / self.block_size;
        let cues_in_blk = (cues_abs % self.block_size) as usize;
        let Some(cues_data) = self
            .blocks
            .lock()
            .ok()
            .and_then(|b| b.get(&cues_blk).cloned())
            .or_else(|| {
                (cues_blk == self.total_blocks.saturating_sub(1))
                    .then_some(tail_opt)
                    .flatten()
            })
        else {
            return;
        };
        self.cues_attempted.store(true, Ordering::Release);
        if cues_in_blk >= cues_data.len() {
            return;
        }
        if let Some(parsed) = parse_cues(meta, &cues_data[cues_in_blk..]) {
            log::info!(
                "Reservoir v2 parsed MKV Cues media={} points={}",
                self.media_id,
                parsed.points.len()
            );
            if let Ok(mut guard) = self.cues.lock() {
                *guard = Some(parsed.clone());
            }
            if let Some(cache) = self.cache.clone() {
                let ck = format!("media:cues:{}", self.media_id);
                tokio::spawn(async move {
                    cache.set_json(&ck, &parsed, CUES_REDIS_TTL_SECS).await;
                });
            }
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
            if let Some(disk_path) = self.try_disk_hit(idx)
                && let Ok(raw) = tokio::fs::read(&disk_path).await
            {
                let (s, e) = self.block_range(idx);
                let expected = (e - s + 1) as usize;
                if raw.len() == expected {
                    let b = Bytes::from(raw);
                    self.store_block(idx, b.clone(), false);
                    return Ok(b);
                }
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

        // Check Tier-2 SSD cache before consuming an upstream HostBroker lease.
        if let Some(disk_path) = core.try_disk_hit(idx)
            && let Ok(raw) = tokio::fs::read(&disk_path).await
        {
            let (s, e) = core.block_range(idx);
            let expected = (e - s + 1) as usize;
            if raw.len() == expected {
                core.store_block(idx, Bytes::from(raw), false);
                core.maybe_parse_cues_from_pinned();
                continue;
            }
        }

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
        core.store_block(idx, buf.freeze(), true);
        core.maybe_parse_cues_from_pinned();
    }
}

pub struct ReservoirHandle {
    token: String,
    pub local_url: String,
    pub total_size: u64,
    pub host_key: HostKey,
    pub media_id: String,
    core: Arc<ReservoirCore>,
    registry: ReservoirRegistry,
}

impl ReservoirHandle {
    /// Pre-position the reservoir cursor & demand block for an upcoming seek.
    /// Returns a keyframe-aligned PTS (seconds) when MKV Cues has an entry within 2.5s.
    pub fn prime_seek_target(&self, start_secs: f64, duration_secs: Option<f64>) -> Option<f64> {
        let target_ms = (start_secs.max(0.0) * 1000.0) as u32;
        let cues_match = self
            .core
            .cues
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|idx| idx.lookup_offset(target_ms)));

        let (snapped_secs, byte_offset) = if let Some((kf_ms, off)) = cues_match {
            let kf_secs = kf_ms as f64 / 1000.0;
            let snapped = ((start_secs - kf_secs).abs() <= 2.5).then_some(kf_secs);
            (snapped, off)
        } else {
            let dur = duration_secs.filter(|d| *d > 1.0)?;
            let frac = (start_secs / dur).clamp(0.0, 0.99);
            (None, (frac * self.core.total_size as f64) as u64)
        };

        let blk = (byte_offset / self.core.block_size).min(self.core.total_blocks.saturating_sub(1));
        self.core.cursor_block.store(blk, Ordering::Release);
        if let Ok(mut dem) = self.core.demand_block.lock() {
            *dem = Some(blk);
        }
        self.core.work_notify.notify_waiters();
        snapped_secs
    }

    pub fn has_cues(&self) -> bool {
        self.core.cues.lock().ok().is_some_and(|c| c.is_some())
    }

    pub fn block_size(&self) -> u64 {
        self.core.block_size
    }

    pub fn cues_snapshot(&self) -> Option<MkvCuesIndex> {
        self.core.cues.lock().ok().and_then(|c| c.clone())
    }

    /// True when playback has healthy headroom (no active seek demand, no recent host
    /// throttles, no queued waiters, and >=4 MiB ahead buffered or host idle).
    pub fn has_playback_headroom(&self) -> bool {
        if self.core.cancelled.load(Ordering::Acquire) {
            return false;
        }
        if self
            .core
            .demand_block
            .lock()
            .ok()
            .is_some_and(|d| d.is_some())
        {
            return false;
        }
        if self.core.broker.get().recent_throttles(&self.host_key) > 0 {
            return false;
        }
        let stats = self.core.broker.get().stats(&self.host_key);
        if stats.waiter_count > 0 {
            return false;
        }
        if stats.active_count == 0 {
            return true;
        }
        let cursor = self.core.cursor_block.load(Ordering::Acquire);
        let target_ahead = (4 * 1024 * 1024u64).div_ceil(self.core.block_size.max(1));
        let ahead = self
            .core
            .blocks
            .lock()
            .ok()
            .map(|b| {
                (cursor..cursor.saturating_add(target_ahead))
                    .filter(|i| b.contains_key(i))
                    .count() as u64
            })
            .unwrap_or(0);
        ahead >= target_ahead
    }

    /// Read bytes strictly from RAM or Tier-2 SSD cache (zero network I/O).
    pub async fn read_cached_range(&self, offset: u64, len: usize) -> Option<Bytes> {
        if len == 0 || offset >= self.total_size {
            return None;
        }
        let end = offset.saturating_add(len as u64).min(self.total_size);
        let first_blk = offset / self.core.block_size;
        let last_blk = (end - 1) / self.core.block_size;
        let mut out = BytesMut::with_capacity((end - offset) as usize);

        for idx in first_blk..=last_blk {
            let cached = self
                .core
                .blocks
                .lock()
                .ok()
                .and_then(|b| b.get(&idx).cloned());
            let blk_bytes = if let Some(b) = cached {
                b
            } else {
                let disk_path = self.core.try_disk_hit(idx)?;
                let raw = tokio::fs::read(&disk_path).await.ok()?;
                let (s, e) = self.core.block_range(idx);
                if raw.len() != (e - s + 1) as usize {
                    return None;
                }
                Bytes::from(raw)
            };

            let (blk_start, _) = self.core.block_range(idx);
            let slice_start = offset.saturating_sub(blk_start) as usize;
            let slice_end = (end.saturating_sub(blk_start) as usize).min(blk_bytes.len());
            if slice_start >= slice_end {
                return None;
            }
            out.extend_from_slice(&blk_bytes[slice_start..slice_end]);
        }

        Some(out.freeze())
    }

    /// Return the cached minimal Matroska stream prefix (`EBML` + unknown-size `Segment` +
    /// `Info` + `Tracks`), built lazily from pinned block 0 (plus block 1 when needed).
    pub async fn mkv_stream_prefix(&self) -> Option<Bytes> {
        if let Ok(guard) = self.core.mkv_prefix.lock()
            && let Some(ref p) = *guard
        {
            return Some(p.clone());
        }
        let b0 = self
            .read_cached_range(0, self.core.block_size.min(self.total_size) as usize)
            .await?;
        let prefix = if let Some(p) = build_mkv_stream_prefix(&b0) {
            Some(Bytes::from(p))
        } else if self.total_size > self.core.block_size {
            let second_len = self
                .core
                .block_size
                .min(self.total_size - self.core.block_size) as usize;
            if let Some(b1) = self.read_cached_range(self.core.block_size, second_len).await {
                let mut combined = Vec::with_capacity(b0.len() + b1.len());
                combined.extend_from_slice(&b0);
                combined.extend_from_slice(&b1);
                build_mkv_stream_prefix(&combined).map(Bytes::from)
            } else {
                None
            }
        } else {
            None
        }?;
        if let Ok(mut guard) = self.core.mkv_prefix.lock() {
            *guard = Some(prefix.clone());
        }
        Some(prefix)
    }

    /// Fetch a byte slice for thumbnail keyframe decoding. Checks RAM/SSD cache first
    /// (zero network cost), otherwise issues a preemptible `FetchPriority::Thumbs` Range GET.
    pub async fn fetch_thumbnail_chunk(&self, offset: u64, len: usize) -> Result<Bytes, String> {
        if let Some(cached) = self.read_cached_range(offset, len).await {
            return Ok(cached);
        }
        if offset >= self.total_size || len == 0 {
            return Err("Thumbnail range out of bounds".to_string());
        }
        let end = offset
            .saturating_add(len as u64)
            .min(self.total_size)
            .saturating_sub(1);
        let expected_len = (end - offset + 1) as usize;

        let lease = self
            .core
            .broker
            .get()
            .acquire(&self.host_key, FetchPriority::Thumbs, Duration::from_secs(10))
            .await?;

        let mut req = self
            .core
            .http
            .get(&self.core.url)
            .header(header::RANGE, format!("bytes={offset}-{end}"));
        for (k, v) in &self.core.headers {
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                req = req.header(name, val);
            }
        }

        let started = Instant::now();
        let resp = tokio::select! {
            _ = lease.cancel.cancelled() => {
                return Err("preempted by active playback".to_string());
            }
            res = tokio::time::timeout(Duration::from_secs(8), req.send()) => {
                match res {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => return Err(format!("thumb range request error: {e}")),
                    Err(_) => return Err("thumb range request timed out".to_string()),
                }
            }
        };

        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::FORBIDDEN
        {
            let body = tokio::time::timeout(Duration::from_secs(2), resp.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let snippet: String = body.chars().take(240).collect();
            if status == StatusCode::TOO_MANY_REQUESTS
                || is_concurrency_limit_body(&body)
            {
                lease.record_throttle(status.as_u16(), &snippet);
            }
            return Err(format!("thumb range rejected with HTTP {status}"));
        }
        if status != StatusCode::PARTIAL_CONTENT && !(status == StatusCode::OK && offset == 0) {
            return Err(format!("unexpected thumb range HTTP {status}"));
        }

        let mut buf = BytesMut::with_capacity(expected_len);
        let mut stream = resp.bytes_stream();
        loop {
            let next_item = tokio::select! {
                _ = lease.cancel.cancelled() => {
                    return Err("preempted by active playback".to_string());
                }
                item = tokio::time::timeout(Duration::from_secs(8), stream.next()) => {
                    match item {
                        Ok(Some(v)) => v,
                        Ok(None) => break,
                        Err(_) => return Err("thumb range stream stalled".to_string()),
                    }
                }
            };
            let chunk = next_item.map_err(|e| format!("thumb range stream error: {e}"))?;
            buf.extend_from_slice(&chunk);
            if buf.len() >= expected_len {
                buf.truncate(expected_len);
                break;
            }
        }
        if buf.is_empty() {
            return Err("empty thumb range body".to_string());
        }
        lease.record_success(buf.len() as u64, started.elapsed());
        Ok(buf.freeze())
    }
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
    cache: Option<Arc<CacheLayer>>,
) -> ReservoirAttach {
    attach_reservoir_internal(
        Arc::new(HostBrokerRef::Global(HostBroker::global())),
        http,
        url,
        headers,
        min_size,
        cache,
        DISK_CACHE_ROOT.get().cloned(),
    )
    .await
}

async fn attach_reservoir_internal(
    broker: Arc<HostBrokerRef>,
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    min_size: Option<u64>,
    cache: Option<Arc<CacheLayer>>,
    disk_root: Option<PathBuf>,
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

    let probe_end = PROBE_BYTES.saturating_sub(1);
    let mut probe_result: Option<u64> = None;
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
        let mut read = 0usize;
        let mut stream = resp.bytes_stream();
        while let Some(item) = tokio::time::timeout(PROBE_TIMEOUT, stream.next())
            .await
            .ok()
            .flatten()
        {
            if let Ok(chunk) = item {
                read += chunk.len();
                if read >= expected {
                    break;
                }
            } else {
                break;
            }
        }
        lease.record_success(read as u64, started.elapsed());
        probe_result = Some(total_size);
        break;
    }

    let Some(total_size) = probe_result else {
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

    let media_id = canonical_media_id(&host_key, url, total_size);
    let cached_cues = if let Some(ref c) = cache {
        c.get_json::<MkvCuesIndex>(&format!("media:cues:{media_id}"))
            .await
    } else {
        None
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
        cache,
        disk_root,
        host_key: host_key.clone(),
        media_id: media_id.clone(),
        url: url.to_string(),
        headers: headers.to_vec(),
        total_size,
        block_size,
        total_blocks,
        window_blocks,
        pinned,
        blocks: Mutex::new(HashMap::new()),
        local_ram_bytes: AtomicUsize::new(0),
        in_flight: Mutex::new(HashSet::new()),
        failed: Mutex::new(HashMap::new()),
        cursor_block: AtomicU64::new(0),
        demand_block: Mutex::new(None),
        cues: Mutex::new(cached_cues),
        cues_attempted: AtomicBool::new(false),
        mkv_prefix: Mutex::new(None),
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
        "Created Reservoir v2 id={media_id} host={} ({:.1} MiB, {total_blocks}x{}KiB blocks, {workers} workers, window={window_blocks})",
        host_key.0,
        total_size as f64 / (1024.0 * 1024.0),
        block_size / 1024,
    );
    ReservoirAttach::Attached(Arc::new(ReservoirHandle {
        token,
        local_url,
        total_size,
        host_key,
        media_id,
        core,
        registry: srv_registry,
    }))
}

async fn handle_reservoir_req(
    State(registry): State<ReservoirRegistry>,
    AxumPath(token): AxumPath<String>,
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

    #[test]
    fn canonical_media_id_ignores_signed_query_tokens() {
        let hk = HostKey::from_url("https://pixeldrain.dev/api/file/WffL7Mzd?download=1&sig=aaa");
        let id1 = canonical_media_id(
            &hk,
            "https://pixeldrain.dev/api/file/WffL7Mzd?download=1&sig=aaa",
            2739345782,
        );
        let id2 = canonical_media_id(
            &hk,
            "https://pixeldrain.dev/api/file/WffL7Mzd?download=1&sig=bbb",
            2739345782,
        );
        assert_eq!(id1, id2);
    }

    #[tokio::test]
    async fn parallel_reservoir_serves_exact_bytes_and_hits_disk_tier() {
        let tmp = tempfile::tempdir().expect("tempdir");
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

        configure_disk_cache_root(tmp.path());
        let broker = Arc::new(HostBrokerRef::Local(HostBroker::new()));
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/video.mkv");
        let ReservoirAttach::Attached(resv) = attach_reservoir_internal(
            broker,
            &client,
            &url,
            &[],
            Some(1024),
            None,
            Some(tmp.path().to_path_buf()),
        )
        .await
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

        // Give async disk writer a moment and verify block 0 exists on disk.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let b0_path = disk_block_path(tmp.path(), &resv.media_id, DEFAULT_BLOCK_SIZE, 0);
        assert!(b0_path.is_file(), "expected Tier-2 block 0 at {b0_path:?}");

        let _ = resv.prime_seek_target(50.0, Some(100.0));
        assert_eq!(resv.core.cursor_block.load(Ordering::Acquire), 1);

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
        let ReservoirAttach::Attached(resv) = attach_reservoir_internal(
            Arc::clone(&broker),
            &client,
            &url,
            &[],
            Some(1024),
            None,
            None,
        )
        .await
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
        match attach_reservoir_internal(broker, &client, &url, &[], Some(1024), None, None).await {
            ReservoirAttach::HostSaturated(err) => assert_eq!(err.code, "HOST_SATURATED"),
            _ => panic!("expected HostSaturated instead of silent direct fallback"),
        }
        server_task.abort();
    }
}
