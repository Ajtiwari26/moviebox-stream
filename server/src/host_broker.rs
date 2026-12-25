use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::{oneshot, watch};

/// Cancel-safe, race-free broadcast cancellation token backed by `tokio::sync::watch`.
#[derive(Clone)]
pub struct CancellationToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct HostKey(pub String);

impl HostKey {
    pub fn from_url(raw_url: &str) -> Self {
        let host = url::Url::parse(raw_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            .unwrap_or_else(|| "unknown".to_string());
        Self::from_host_or_hint(&host)
    }

    pub fn from_host_or_hint(hint: &str) -> Self {
        let lower = hint.to_ascii_lowercase();
        if lower.contains("pixeldrain") {
            Self("pixeldrain".to_string())
        } else if lower.contains("r2.cloudflarestorage") || lower.contains("fsl") {
            Self("r2_fsl".to_string())
        } else if lower.contains("hubcloud") || lower.contains("hubcdn") {
            Self("hubcloud".to_string())
        } else if lower.contains("hakunaymatata") || lower.contains("aoneroom") {
            Self("moviebox_cdn".to_string())
        } else if lower.is_empty() {
            Self("unknown".to_string())
        } else {
            Self(lower)
        }
    }

    pub fn is_pixeldrain(&self) -> bool {
        self.0 == "pixeldrain"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FetchPriority {
    DemandActive = 0,
    PinnedMeta = 1,
    Prefetch = 2,
    Prewarm = 3,
    Thumbs = 4,
}

#[derive(Debug, Clone, Copy)]
pub struct HostPolicy {
    pub initial_limit: usize,
    pub min_limit: usize,
    pub max_limit: usize,
    pub max_hedges: usize,
    pub aimd_step_up_streak: usize,
    pub cooldown_base_ms: u64,
    pub cooldown_cap_ms: u64,
    pub default_block_bytes: u64,
    pub idle_pool_timeout_secs: u64,
}

impl HostPolicy {
    pub fn for_host(key: &HostKey) -> Self {
        if key.is_pixeldrain() {
            // Calibrated to live OCI Mumbai probe: n=2 reliable (9.4 Mbps),
            // n=4 ok (12.7 Mbps), n=5-6 intermittent 403 max_concurrent_downloads.
            Self {
                initial_limit: 2,
                min_limit: 1,
                max_limit: 4,
                max_hedges: 1,
                aimd_step_up_streak: 10,
                cooldown_base_ms: 500,
                cooldown_cap_ms: 3_000,
                default_block_bytes: 1024 * 1024, // 1 MiB halves slot hold time & seek TTFB
                idle_pool_timeout_secs: 2,
            }
        } else if key.0 == "r2_fsl" {
            Self {
                initial_limit: 6,
                min_limit: 2,
                max_limit: 10,
                max_hedges: 2,
                aimd_step_up_streak: 4,
                cooldown_base_ms: 200,
                cooldown_cap_ms: 1_500,
                default_block_bytes: 2 * 1024 * 1024,
                idle_pool_timeout_secs: 15,
            }
        } else {
            Self {
                initial_limit: 4,
                min_limit: 1,
                max_limit: 6,
                max_hedges: 2,
                aimd_step_up_streak: 6,
                cooldown_base_ms: 350,
                cooldown_cap_ms: 2_500,
                default_block_bytes: 2 * 1024 * 1024,
                idle_pool_timeout_secs: 8,
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HostStats {
    pub host: String,
    pub active_count: usize,
    pub active_limit: usize,
    pub waiter_count: usize,
    pub ewma_bps: u64,
    pub throttles_1m: usize,
    pub throttles_total: u64,
    pub preemptions_total: u64,
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn is_concurrency_limit_body(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("max_concurrent_downloads")
        || lower.contains("too many requests")
        || lower.contains("rate limit")
}

struct ActiveLeaseEntry {
    lease_id: u64,
    priority: FetchPriority,
    cancel: CancellationToken,
}

struct Waiter {
    priority: FetchPriority,
    seq: u64,
    tx: oneshot::Sender<HostLease>,
}

impl PartialEq for Waiter {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.seq == other.seq
    }
}

impl Eq for Waiter {}

impl PartialOrd for Waiter {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Waiter {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct HostSchedulerInner {
    active_limit: usize,
    success_streak: usize,
    consec_throttles: u32,
    active: Vec<ActiveLeaseEntry>,
    waiters: BinaryHeap<Reverse<Waiter>>,
    next_id: u64,
    recent_throttles: VecDeque<Instant>,
}

impl HostSchedulerInner {
    fn prune_throttles(&mut self, now: Instant) {
        while let Some(front) = self.recent_throttles.front() {
            if now.duration_since(*front) > Duration::from_secs(60) {
                self.recent_throttles.pop_front();
            } else {
                break;
            }
        }
    }
}

struct HostState {
    key: HostKey,
    policy: HostPolicy,
    inner: Mutex<HostSchedulerInner>,
    ewma_bps: AtomicU64,
    cooldown_until_ms: AtomicU64,
    throttles_total: AtomicU64,
    preemptions_total: AtomicU64,
    last_throttle_log_ms: AtomicU64,
}

impl HostState {
    fn new(key: HostKey) -> Self {
        let policy = HostPolicy::for_host(&key);
        Self {
            key,
            policy,
            inner: Mutex::new(HostSchedulerInner {
                active_limit: policy.initial_limit,
                success_streak: 0,
                consec_throttles: 0,
                active: Vec::new(),
                waiters: BinaryHeap::new(),
                next_id: 1,
                recent_throttles: VecDeque::new(),
            }),
            ewma_bps: AtomicU64::new(0),
            cooldown_until_ms: AtomicU64::new(0),
            throttles_total: AtomicU64::new(0),
            preemptions_total: AtomicU64::new(0),
            last_throttle_log_ms: AtomicU64::new(0),
        }
    }

    fn drain_waiters_locked(&self, host_arc: &Arc<HostState>, inner: &mut HostSchedulerInner) {
        while inner.active.len() < inner.active_limit {
            let Some(Reverse(waiter)) = inner.waiters.pop() else {
                break;
            };
            if waiter.tx.is_closed() {
                continue;
            }
            let lease_id = inner.next_id;
            inner.next_id = inner.next_id.saturating_add(1);
            let cancel = CancellationToken::new();
            inner.active.push(ActiveLeaseEntry {
                lease_id,
                priority: waiter.priority,
                cancel: cancel.clone(),
            });
            let lease = HostLease {
                host: Arc::clone(host_arc),
                lease_id,
                priority: waiter.priority,
                cancel,
            };
            if waiter.tx.send(lease).is_err() {
                inner.active.retain(|e| e.lease_id != lease_id);
            }
        }
    }
}

pub struct HostLease {
    host: Arc<HostState>,
    lease_id: u64,
    pub priority: FetchPriority,
    pub cancel: CancellationToken,
}

impl HostLease {
    pub fn host_key(&self) -> &HostKey {
        &self.host.key
    }

    pub fn policy(&self) -> HostPolicy {
        self.host.policy
    }

    pub fn record_success(&self, bytes: u64, elapsed: Duration) {
        let secs = elapsed.as_secs_f64();
        if bytes > 0 && secs > 0.005 {
            let active_count = self
                .host
                .inner
                .lock()
                .map(|g| g.active.len().max(1))
                .unwrap_or(1) as u64;
            let sample = ((bytes as f64 * 8.0) / secs) as u64;
            let scaled = sample.saturating_mul(active_count);
            let prev = self.host.ewma_bps.load(Ordering::Acquire);
            let next = if prev == 0 {
                scaled
            } else {
                (scaled / 4).saturating_add(prev.saturating_mul(3) / 4)
            };
            self.host.ewma_bps.store(next, Ordering::Release);
        }

        if let Ok(mut inner) = self.host.inner.lock() {
            inner.consec_throttles = 0;
            inner.success_streak = inner.success_streak.saturating_add(1);
            if inner.success_streak >= self.host.policy.aimd_step_up_streak {
                inner.success_streak = 0;
                if inner.active_limit < self.host.policy.max_limit {
                    inner.active_limit += 1;
                    self.host.drain_waiters_locked(&self.host, &mut inner);
                }
            }
        }
    }

    pub fn record_throttle(&self, status: u16, snippet: &str) {
        self.host.throttles_total.fetch_add(1, Ordering::Relaxed);
        let (new_limit, backoff_ms, preempted) = if let Ok(mut inner) = self.host.inner.lock() {
            let now = Instant::now();
            inner.prune_throttles(now);
            inner.recent_throttles.push_back(now);
            inner.success_streak = 0;
            inner.consec_throttles = inner.consec_throttles.saturating_add(1);
            let exp = inner.consec_throttles.saturating_sub(1).min(3);
            let backoff = self
                .host
                .policy
                .cooldown_base_ms
                .saturating_mul(1 << exp)
                .min(self.host.policy.cooldown_cap_ms);
            let halved = (inner.active_limit / 2).max(self.host.policy.min_limit);
            inner.active_limit = halved;

            let until = now_epoch_ms().saturating_add(backoff);
            self.host
                .cooldown_until_ms
                .fetch_max(until, Ordering::AcqRel);

            // Immediately abort background Thumbs and Prewarm leases on this host so
            // upstream slots release fast without starving active video playback.
            let mut aborted = 0u64;
            for entry in &inner.active {
                if entry.lease_id != self.lease_id && entry.priority >= FetchPriority::Prewarm {
                    entry.cancel.cancel();
                    aborted += 1;
                }
            }
            (halved, backoff, aborted)
        } else {
            (
                self.host.policy.min_limit,
                self.host.policy.cooldown_base_ms,
                0,
            )
        };

        if preempted > 0 {
            self.host
                .preemptions_total
                .fetch_add(preempted, Ordering::Relaxed);
        }

        let now = now_epoch_ms();
        let prev_log = self.host.last_throttle_log_ms.load(Ordering::Acquire);
        if now.saturating_sub(prev_log) >= 2000
            && self
                .host
                .last_throttle_log_ms
                .compare_exchange(prev_log, now, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            log::warn!(
                "HostBroker throttled host={} status={} new_limit={} cooldown={}ms preempted={} body={}",
                self.host.key.0,
                status,
                new_limit,
                backoff_ms,
                preempted,
                snippet
            );
        }
    }
}

impl Drop for HostLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.host.inner.lock() {
            inner.active.retain(|e| e.lease_id != self.lease_id);
            self.host.drain_waiters_locked(&self.host, &mut inner);
        }
    }
}

#[derive(Default)]
pub struct HostBroker {
    hosts: Mutex<HashMap<HostKey, Arc<HostState>>>,
}

static GLOBAL_BROKER: OnceLock<HostBroker> = OnceLock::new();

impl HostBroker {
    pub fn global() -> &'static Self {
        GLOBAL_BROKER.get_or_init(Self::default)
    }

    pub fn new() -> Self {
        Self::default()
    }

    fn host_state(&self, key: &HostKey) -> Arc<HostState> {
        let mut map = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(key.clone())
            .or_insert_with(|| Arc::new(HostState::new(key.clone())))
            .clone()
    }

    pub fn policy_for_host(&self, key: &HostKey) -> HostPolicy {
        HostPolicy::for_host(key)
    }

    pub fn stats(&self, key: &HostKey) -> HostStats {
        let host = self.host_state(key);
        let (active_count, active_limit, waiter_count, throttles_1m) = host
            .inner
            .lock()
            .map(|mut inner| {
                inner.prune_throttles(Instant::now());
                (
                    inner.active.len(),
                    inner.active_limit,
                    inner.waiters.len(),
                    inner.recent_throttles.len(),
                )
            })
            .unwrap_or((0, host.policy.initial_limit, 0, 0));
        HostStats {
            host: host.key.0.clone(),
            active_count,
            active_limit,
            waiter_count,
            ewma_bps: host.ewma_bps.load(Ordering::Acquire),
            throttles_1m,
            throttles_total: host.throttles_total.load(Ordering::Relaxed),
            preemptions_total: host.preemptions_total.load(Ordering::Relaxed),
        }
    }

    pub fn all_stats(&self) -> Vec<HostStats> {
        let keys: Vec<HostKey> = self
            .hosts
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        keys.iter().map(|k| self.stats(k)).collect()
    }

    pub fn ewma_bps(&self, key: &HostKey) -> Option<u64> {
        let host = self.hosts.lock().ok()?.get(key).cloned()?;
        let val = host.ewma_bps.load(Ordering::Acquire);
        (val > 0).then_some(val)
    }

    pub fn recent_throttles(&self, key: &HostKey) -> usize {
        let Some(host) = self.hosts.lock().ok().and_then(|m| m.get(key).cloned()) else {
            return 0;
        };
        host.inner
            .lock()
            .map(|mut inner| {
                inner.prune_throttles(Instant::now());
                inner.recent_throttles.len()
            })
            .unwrap_or(0)
    }

    pub async fn acquire(
        &self,
        key: &HostKey,
        priority: FetchPriority,
        timeout: Duration,
    ) -> Result<HostLease, String> {
        let deadline = Instant::now() + timeout;
        let host = self.host_state(key);

        let until = host.cooldown_until_ms.load(Ordering::Acquire);
        let now = now_epoch_ms();
        if until > now {
            let max_sleep = if priority <= FetchPriority::PinnedMeta {
                400
            } else {
                host.policy.cooldown_cap_ms
            };
            let wait_ms = (until - now).min(max_sleep);
            let rem = deadline.saturating_duration_since(Instant::now());
            let sleep_dur = Duration::from_millis(wait_ms).min(rem);
            if !sleep_dur.is_zero() {
                tokio::time::sleep(sleep_dur).await;
            }
        }

        let rx = {
            let mut inner = host.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.active.len() < inner.active_limit {
                let lease_id = inner.next_id;
                inner.next_id = inner.next_id.saturating_add(1);
                let cancel = CancellationToken::new();
                inner.active.push(ActiveLeaseEntry {
                    lease_id,
                    priority,
                    cancel: cancel.clone(),
                });
                return Ok(HostLease {
                    host: Arc::clone(&host),
                    lease_id,
                    priority,
                    cancel,
                });
            }

            if priority <= FetchPriority::PinnedMeta {
                // Preempt the newest lowest-priority active lease (Thumbs > Prewarm > Prefetch).
                if let Some((idx, victim_cancel)) = inner
                    .active
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.priority > priority && !e.cancel.is_cancelled())
                    .max_by_key(|(idx, e)| (e.priority, *idx))
                    .map(|(idx, e)| (idx, e.cancel.clone()))
                {
                    let _ = idx;
                    victim_cancel.cancel();
                    host.preemptions_total.fetch_add(1, Ordering::Relaxed);
                }
            }

            let seq = inner.next_id;
            inner.next_id = inner.next_id.saturating_add(1);
            let (tx, rx) = oneshot::channel();
            inner.waiters.push(Reverse(Waiter { priority, seq, tx }));
            rx
        };

        let rem = deadline.saturating_duration_since(Instant::now());
        tokio::time::timeout(rem, rx)
            .await
            .map_err(|_| format!("Timed out acquiring HostBroker lease for {}", key.0))?
            .map_err(|_| format!("HostBroker waiter dropped for {}", key.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pixeldrain_policy_caps_concurrency_and_demand_preempts_thumbs() {
        let broker = HostBroker::new();
        let key = HostKey::from_url("https://pixeldrain.dev/api/file/abc?download");
        assert_eq!(key.0, "pixeldrain");

        // Initial PixelDrain limit is 2.
        let l1 = broker
            .acquire(&key, FetchPriority::Thumbs, Duration::from_secs(1))
            .await
            .expect("l1");
        let l2 = broker
            .acquire(&key, FetchPriority::Prefetch, Duration::from_secs(1))
            .await
            .expect("l2");

        let b_clone = broker.host_state(&key);
        let stats = broker.stats(&key);
        assert_eq!(stats.active_count, 2);
        assert_eq!(stats.active_limit, 2);

        // Acquiring DemandActive preempts Thumbs (l1), NOT Prefetch (l2).
        let waiter = tokio::spawn(async move {
            let inner = b_clone.inner.lock().unwrap();
            assert_eq!(inner.active.len(), 2);
            inner
                .active
                .iter()
                .filter(|e| e.priority == FetchPriority::Thumbs)
                .count()
        });
        assert_eq!(waiter.await.unwrap(), 1);

        let acquire_fut = broker.acquire(&key, FetchPriority::DemandActive, Duration::from_secs(1));
        tokio::pin!(acquire_fut);
        // Poll once so preemption triggers before dropping l1.
        tokio::select! {
            _ = &mut acquire_fut => panic!("cannot succeed before victim drops"),
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
        assert!(l1.cancel.is_cancelled());
        assert!(!l2.cancel.is_cancelled());

        drop(l1);
        let l3 = acquire_fut.await.expect("demand granted after victim drop");
        assert_eq!(l3.priority, FetchPriority::DemandActive);
        drop(l2);
        drop(l3);
    }

    #[tokio::test]
    async fn throttle_halves_limit_and_cancels_background_leases() {
        let broker = HostBroker::new();
        let key = HostKey::from_url("https://pixeldrain.dev/api/file/xyz");

        let l_demand = broker
            .acquire(&key, FetchPriority::DemandActive, Duration::from_secs(1))
            .await
            .expect("demand");
        let l_prewarm = broker
            .acquire(&key, FetchPriority::Prewarm, Duration::from_secs(1))
            .await
            .expect("prewarm");

        l_demand.record_throttle(403, "max_concurrent_downloads");
        assert!(l_prewarm.cancel.is_cancelled());
        assert!(!l_demand.cancel.is_cancelled());
        assert_eq!(broker.stats(&key).active_limit, 1);
        assert_eq!(broker.recent_throttles(&key), 1);

        drop(l_prewarm);
        drop(l_demand);
    }
}
