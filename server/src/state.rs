use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, RwLock, broadcast};

use moviebox_tui::favorites::FavoritesManager;
use moviebox_tui::history::HistoryManager;
use moviebox_tui::models::Release;
use moviebox_tui::service::MovieBoxService;

pub const DEFAULT_PORT: u16 = 3030;
pub const MAX_RELAY_ENTRIES: usize = 512;
pub const MAX_RELEASE_ENTRIES: usize = 2048;
pub const MAX_SUBTITLE_ENTRIES: usize = 1024;
pub const MAX_CACHED_SEGMENTS: usize = 96;
pub const MAX_SEGMENT_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_POSTER_CACHE: usize = 256;
pub const MAX_POSTER_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct StoragePaths {
    pub config_path: PathBuf,
    pub history_path: PathBuf,
    pub favorites_path: PathBuf,
    pub addons_path: PathBuf,
    pub tv_path: PathBuf,
    pub cache_dir: PathBuf,
    pub thumbs_dir: PathBuf,
}

impl StoragePaths {
    pub fn from_moviebox_defaults() -> Self {
        let config_dir = moviebox_tui::config::config_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("moviebox-stream-config"));
        let data_dir = moviebox_tui::config::data_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("moviebox-stream-data"));
        let cache_dir = moviebox_tui::config::cache_dir();

        let _ = std::fs::create_dir_all(&config_dir);
        let _ = std::fs::create_dir_all(&data_dir);
        let _ = std::fs::create_dir_all(&cache_dir);
        let thumbs_dir = cache_dir.join("web_thumbs");
        let _ = std::fs::create_dir_all(&thumbs_dir);

        Self {
            config_path: moviebox_tui::config::config_path()
                .unwrap_or_else(|| config_dir.join("config.json")),
            history_path: moviebox_tui::config::history_path()
                .unwrap_or_else(|| data_dir.join("history.json")),
            favorites_path: moviebox_tui::config::favorites_path()
                .unwrap_or_else(|| data_dir.join("favorites.json")),
            addons_path: moviebox_tui::config::addons_path()
                .unwrap_or_else(|| config_dir.join("addons_config.json")),
            tv_path: moviebox_tui::config::tv_path()
                .unwrap_or_else(|| config_dir.join("tv_config.json")),
            cache_dir,
            thumbs_dir,
        }
    }

    pub fn in_root(root: &std::path::Path) -> Self {
        let config_dir = root.join("config");
        let data_dir = root.join("data");
        let cache_dir = root.join("cache");
        let thumbs_dir = cache_dir.join("web_thumbs");
        let _ = std::fs::create_dir_all(&config_dir);
        let _ = std::fs::create_dir_all(&data_dir);
        let _ = std::fs::create_dir_all(&thumbs_dir);

        Self {
            config_path: config_dir.join("config.json"),
            history_path: data_dir.join("history.json"),
            favorites_path: data_dir.join("favorites.json"),
            addons_path: config_dir.join("addons_config.json"),
            tv_path: config_dir.join("tv_config.json"),
            cache_dir,
            thumbs_dir,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ApiErrorBody {
    pub error: String,
    pub code: &'static str,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "BAD_REQUEST",
            message: message.into(),
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "FORBIDDEN",
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "NOT_FOUND",
            message: message.into(),
        }
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: "UPSTREAM_ERROR",
            message: message.into(),
        }
    }

    pub fn host_saturated(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "HOST_SATURATED",
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "INTERNAL_ERROR",
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorBody {
                error: self.message,
                code: self.code,
            }),
        )
            .into_response()
    }
}

#[derive(Debug, Clone)]
pub struct RegisteredRelease {
    pub key: String,
    pub subject_id: String,
    pub title: String,
    pub season: usize,
    pub episode: usize,
    pub release: Release,
}

#[derive(Default)]
pub struct ReleaseRegistry {
    map: RwLock<HashMap<String, RegisteredRelease>>,
    order: Mutex<VecDeque<String>>,
}

impl ReleaseRegistry {
    pub async fn register(&self, entry: RegisteredRelease) {
        let key = entry.key.clone();
        {
            let mut map = self.map.write().await;
            map.insert(key.clone(), entry);
        }
        let evicted = if let Ok(mut order) = self.order.lock() {
            order.retain(|k| k != &key);
            order.push_back(key);
            let mut stale = Vec::new();
            while order.len() > MAX_RELEASE_ENTRIES {
                if let Some(old) = order.pop_front() {
                    stale.push(old);
                }
            }
            stale
        } else {
            Vec::new()
        };
        if !evicted.is_empty() {
            let mut map = self.map.write().await;
            for old in evicted {
                map.remove(&old);
            }
        }
    }

    pub async fn get(&self, key: &str) -> Option<RegisteredRelease> {
        self.map.read().await.get(key).cloned()
    }

    pub async fn list_for_episode(
        &self,
        subject_id: &str,
        season: usize,
        episode: usize,
        provider: Option<moviebox_tui::providers::models::ProviderKind>,
    ) -> Vec<RegisteredRelease> {
        let map = self.map.read().await;
        let mut out: Vec<RegisteredRelease> = map
            .values()
            .filter(|r| {
                r.subject_id == subject_id
                    && r.season == season
                    && r.episode == episode
                    && provider.is_none_or(|p| r.release.provider == p)
            })
            .cloned()
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.release.resolution_u64()));
        out
    }
}

#[derive(Debug, Clone)]
pub struct RelayEntry {
    pub key: String,
    pub initial_url: String,
    pub target_host: Option<String>,
    pub headers: Vec<(String, String)>,
    pub max_height: Option<u64>,
    pub allowed_hosts: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct TvChannelEntry {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub max_height: Option<u64>,
}

#[derive(Default)]
pub struct SegmentCache {
    pub completed: Mutex<VecDeque<(String, String, bytes::Bytes)>>,
    pub in_flight: Mutex<HashMap<String, Arc<Notify>>>,
    pub total_bytes: std::sync::atomic::AtomicUsize,
}

impl SegmentCache {
    pub fn get(&self, url: &str) -> Option<(String, bytes::Bytes)> {
        let lock = self.completed.lock().ok()?;
        lock.iter()
            .find(|(u, _, _)| u == url)
            .map(|(_, ct, data)| (ct.clone(), data.clone()))
    }

    pub fn contains_or_in_flight(&self, url: &str) -> bool {
        if let Ok(lock) = self.completed.lock()
            && lock.iter().any(|(u, _, _)| u == url)
        {
            return true;
        }
        if let Ok(lock) = self.in_flight.lock()
            && lock.contains_key(url)
        {
            return true;
        }
        false
    }

    pub fn insert(&self, url: String, content_type: String, data: bytes::Bytes) {
        if data.len() > MAX_SEGMENT_CACHE_BYTES {
            return;
        }
        if let Ok(mut lock) = self.completed.lock() {
            if lock.iter().any(|(u, _, _)| u == &url) {
                return;
            }
            let mut cur_bytes = lock.iter().map(|(_, _, b)| b.len()).sum::<usize>();
            while lock.len() >= MAX_CACHED_SEGMENTS
                || cur_bytes.saturating_add(data.len()) > MAX_SEGMENT_CACHE_BYTES
            {
                if let Some((_, _, old_data)) = lock.pop_front() {
                    cur_bytes = cur_bytes.saturating_sub(old_data.len());
                } else {
                    break;
                }
            }
            cur_bytes = cur_bytes.saturating_add(data.len());
            lock.push_back((url, content_type, data));
            self.total_bytes
                .store(cur_bytes, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
pub struct RelayRegistry {
    pub entries: RwLock<HashMap<String, Arc<RelayEntry>>>,
    pub order: Mutex<VecDeque<String>>,
    pub segment_cache: Arc<SegmentCache>,
}

impl RelayRegistry {
    pub async fn register(&self, entry: RelayEntry) -> Arc<RelayEntry> {
        let key = entry.key.clone();
        let arc = Arc::new(entry);
        let mut map = self.entries.write().await;
        map.insert(key.clone(), Arc::clone(&arc));
        if let Ok(mut order) = self.order.lock() {
            order.retain(|k| k != &key);
            order.push_back(key);
            while order.len() > MAX_RELAY_ENTRIES {
                if let Some(old) = order.pop_front() {
                    map.remove(&old);
                }
            }
        }
        arc
    }

    pub async fn get(&self, key: &str) -> Option<Arc<RelayEntry>> {
        let found = self.entries.read().await.get(key).cloned();
        if found.is_some()
            && let Ok(mut order) = self.order.lock()
            && order.back().map(String::as_str) != Some(key)
            && let Some(pos) = order.iter().position(|k| k == key)
        {
            order.remove(pos);
            order.push_back(key.to_string());
        }
        found
    }
}

#[derive(Debug, Clone)]
pub struct SubtitleEntry {
    pub id: String,
    pub name: String,
    pub url: String,
    pub format: String,
    pub headers: Vec<(String, String)>,
    pub embedded_sub_index: Option<usize>,
    pub raw_content: Option<String>,
    pub vtt_content: Option<String>,
}

#[derive(Default)]
pub struct SubtitleRegistry {
    entries: RwLock<HashMap<String, SubtitleEntry>>,
    order: Mutex<VecDeque<String>>,
}

impl SubtitleRegistry {
    pub async fn register(&self, entry: SubtitleEntry) -> String {
        let id = entry.id.clone();
        {
            let mut map = self.entries.write().await;
            map.insert(id.clone(), entry);
        }
        let evicted = if let Ok(mut order) = self.order.lock() {
            order.retain(|k| k != &id);
            order.push_back(id.clone());
            let mut stale = Vec::new();
            while order.len() > MAX_SUBTITLE_ENTRIES {
                if let Some(old) = order.pop_front() {
                    stale.push(old);
                }
            }
            stale
        } else {
            Vec::new()
        };
        if !evicted.is_empty() {
            let mut map = self.entries.write().await;
            for old in evicted {
                map.remove(&old);
            }
        }
        id
    }

    pub async fn get(&self, id: &str) -> Option<SubtitleEntry> {
        self.entries.read().await.get(id).cloned()
    }

    pub async fn cache_converted(&self, id: &str, raw: String, vtt: String) {
        let mut map = self.entries.write().await;
        if let Some(entry) = map.get_mut(id) {
            entry.raw_content = Some(raw);
            entry.vtt_content = Some(vtt);
        }
    }
}

#[derive(Default)]
pub struct PosterCache {
    pub map: HashMap<String, (String, bytes::Bytes)>,
    pub order: VecDeque<String>,
    pub total_bytes: usize,
}

impl PosterCache {
    pub fn get(&self, key: &str) -> Option<(String, bytes::Bytes)> {
        self.map.get(key).cloned()
    }

    pub fn insert(&mut self, key: String, ct: String, data: bytes::Bytes) {
        if let Some((_, old)) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
            self.order.retain(|k| k != &key);
        }
        if data.len() > MAX_POSTER_CACHE_BYTES {
            return;
        }
        while self.order.len() >= MAX_POSTER_CACHE
            || self.total_bytes.saturating_add(data.len()) > MAX_POSTER_CACHE_BYTES
        {
            if let Some(old_key) = self.order.pop_front() {
                if let Some((_, old_data)) = self.map.remove(&old_key) {
                    self.total_bytes = self.total_bytes.saturating_sub(old_data.len());
                }
            } else {
                break;
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(data.len());
        self.order.push_back(key.clone());
        self.map.insert(key, (ct, data));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThumbEvent {
    pub job_id: String,
    pub status: String,
    pub ready_sprites: usize,
    pub vtt_url: Option<String>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_until: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadJobSnapshot {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub subject_id: String,
    pub season: usize,
    pub episode: usize,
    pub quality: String,
    pub status: DownloadStatus,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_second: f64,
    pub progress_pct: f64,
    pub destination_path: String,
    pub error: Option<String>,
    pub created_at: u64,
}

pub struct DownloadJobHandle {
    pub snapshot: Mutex<DownloadJobSnapshot>,
    pub cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    pub removed: std::sync::atomic::AtomicBool,
}

pub struct DownloadCoordinator {
    pub jobs: RwLock<HashMap<String, Arc<DownloadJobHandle>>>,
    pub dismissed_paths: RwLock<HashSet<String>>,
    pub events_tx: broadcast::Sender<DownloadJobSnapshot>,
}

impl DownloadCoordinator {
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(128);
        Self {
            jobs: RwLock::new(HashMap::new()),
            dismissed_paths: RwLock::new(HashSet::new()),
            events_tx,
        }
    }

    pub async fn list(&self) -> Vec<DownloadJobSnapshot> {
        let map = self.jobs.read().await;
        let mut items: Vec<DownloadJobSnapshot> = map
            .values()
            .filter_map(|h| h.snapshot.lock().ok().map(|s| s.clone()))
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        items
    }
}

impl Default for DownloadCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

pub struct TranscodeAudioTrack {
    pub index: usize,
    pub codec: String,
    pub channels: u32,
    pub language: String,
    pub title: String,
}

pub struct TranscodeSubtitleTrack {
    pub index: usize,
    pub codec: String,
    pub language: String,
    pub title: String,
}

pub struct TranscodeSession {
    pub owner: PathBuf,
    pub id: String,
    pub source_url: String,
    pub headers: Vec<(String, String)>,
    pub work_dir: PathBuf,
    pub duration_secs: Option<f64>,
    pub video_codec: String,
    pub can_copy_video: bool,
    pub source_height: u32,
    pub output_heights: Vec<u32>,
    pub quality_mode: &'static str,
    pub audio_tracks: Vec<TranscodeAudioTrack>,
    pub subtitle_tracks: Vec<TranscodeSubtitleTrack>,
    pub start_offset_secs: Mutex<f64>,
    pub current_generation: std::sync::atomic::AtomicU64,
    pub is_live_tv: bool,
    pub processing_mode: &'static str,
    pub last_access: Mutex<Instant>,
    pub child: Mutex<Option<tokio::process::Child>>,
    pub seek_lock: tokio::sync::Mutex<()>,
    pub seek_cancel: Mutex<crate::host_broker::CancellationToken>,
    pub active_seek_epoch: std::sync::atomic::AtomicU64,
    pub reservoir: Option<Arc<crate::reservoir::ReservoirHandle>>,
}

impl TranscodeSession {
    pub fn touch(&self) {
        if let Ok(mut lock) = self.last_access.lock() {
            *lock = Instant::now();
        }
    }
}

pub struct ThumbSource {
    pub source_url: String,
    pub headers: Vec<(String, String)>,
    pub is_local_file: bool,
    pub reservoir: Option<std::sync::Weak<crate::reservoir::ReservoirHandle>>,
}

pub struct ThumbJob {
    pub id: String,
    pub dir: PathBuf,
    pub status: Mutex<ThumbEvent>,
}

pub struct Library {
    paths: StoragePaths,
    pub viewer: bool,
    pub user_id: Option<String>,
    pub is_guest: bool,
    pub history: Mutex<HistoryManager>,
    pub favorites: Mutex<FavoritesManager>,
    pub sync: Mutex<crate::sync_store::SyncSnapshot>,
}

impl Library {
    pub fn open(paths: StoragePaths, viewer: bool) -> Self {
        Self::open_for_user(paths, viewer, None, false)
    }

    pub fn open_for_user(
        paths: StoragePaths,
        viewer: bool,
        user_id: Option<String>,
        is_guest: bool,
    ) -> Self {
        let mut history = if paths.history_path.exists()
            && let Ok(content) = std::fs::read_to_string(&paths.history_path)
            && let Ok(parsed) = serde_json::from_str::<HistoryManager>(&content)
        {
            parsed
        } else {
            HistoryManager::default()
        };
        history.set_storage_path(paths.history_path.clone());
        if paths.history_path.exists() {
            history.reconcile_pending_playback_states();
        }

        let mut favorites = FavoritesManager::load_from_path(&paths.favorites_path);
        favorites.set_storage_path(paths.favorites_path.clone());

        let sync_path = paths.history_path.with_file_name("sync_state.json");
        let sync = if sync_path.exists()
            && let Ok(raw) = std::fs::read_to_string(&sync_path)
            && let Ok(parsed) = serde_json::from_str::<crate::sync_store::SyncSnapshot>(&raw)
        {
            parsed
        } else {
            crate::sync_store::SyncSnapshot::default()
        };

        Self {
            paths,
            viewer,
            user_id,
            is_guest,
            history: Mutex::new(history),
            favorites: Mutex::new(favorites),
            sync: Mutex::new(sync),
        }
    }

    pub fn sync_state_path(&self) -> PathBuf {
        self.paths.history_path.with_file_name("sync_state.json")
    }

    pub(crate) fn owner(&self) -> &std::path::Path {
        &self.paths.history_path
    }

    pub fn try_save_history(&self, guard: &HistoryManager) -> Result<(), ApiError> {
        guard
            .save_to_path(&self.paths.history_path)
            .map_err(|e| ApiError::internal(format!("Failed saving history: {e}")))
    }

    pub fn save_history(&self, guard: &HistoryManager) {
        if let Err(err) = self.try_save_history(guard) {
            log::warn!("{}", err.message);
        }
    }

    pub fn try_save_favorites(&self, guard: &FavoritesManager) -> Result<(), ApiError> {
        guard
            .try_save_to_path(&self.paths.favorites_path)
            .map_err(|e| ApiError::internal(format!("Failed saving favorites: {e}")))
    }

    pub fn try_save_sync(&self, guard: &crate::sync_store::SyncSnapshot) -> Result<(), ApiError> {
        let json = serde_json::to_string_pretty(guard)
            .map_err(|e| ApiError::internal(format!("Failed serializing sync state: {e}")))?;
        moviebox_tui::cache::atomic_write_file(&self.sync_state_path(), json.as_bytes())
            .map_err(|e| ApiError::internal(format!("Failed saving sync state: {e}")))
    }

    pub fn export_history_doc(&self) -> Result<crate::sync_store::HistoryDoc, ApiError> {
        let hist = self
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        let sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        let items = hist
            .recent
            .iter()
            .map(|i| {
                let k = crate::sync_store::history_key(&i.provider, &i.subject_id, i.season, i.episode);
                let ts = sync
                    .history_updated_at
                    .get(&k)
                    .copied()
                    .unwrap_or_else(|| (i.timestamp as i64).saturating_mul(1000));
                crate::sync_store::SyncedHistoryItem::from_watch_item(i, ts)
            })
            .collect();
        Ok(crate::sync_store::HistoryDoc {
            items,
            deleted: sync.history_deleted.clone(),
            revision: sync.history_revision,
        })
    }

    pub fn export_likes_doc(&self) -> Result<crate::sync_store::LikesDoc, ApiError> {
        let favs = self
            .favorites
            .lock()
            .map_err(|_| ApiError::internal("Favorites lock poisoned"))?;
        let sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        let items = favs
            .items
            .iter()
            .map(|i| {
                let k = crate::sync_store::like_key(&i.provider, &i.subject_id);
                let ts = sync
                    .likes_updated_at
                    .get(&k)
                    .copied()
                    .unwrap_or_else(|| (i.added_at as i64).saturating_mul(1000));
                crate::sync_store::SyncedLikeItem::from_fav(i, ts)
            })
            .collect();
        Ok(crate::sync_store::LikesDoc {
            items,
            deleted: sync.likes_deleted.clone(),
            revision: sync.likes_revision,
        })
    }

    pub fn export_lists_doc(&self) -> Result<crate::sync_store::ListsDoc, ApiError> {
        let sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        Ok(crate::sync_store::ListsDoc {
            lists: sync.lists.clone(),
            deleted: sync.lists_deleted.clone(),
            revision: sync.lists_revision,
        })
    }

    pub fn export_prefs_doc(&self) -> Result<crate::sync_store::PrefsDoc, ApiError> {
        let sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        Ok(crate::sync_store::PrefsDoc {
            prefs: sync.prefs.clone(),
            revision: sync.prefs_revision,
        })
    }

    pub fn apply_history_doc(&self, doc: crate::sync_store::HistoryDoc) -> Result<(), ApiError> {
        let mut hist = self
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        let mut sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        let mut by_show: HashMap<String, crate::sync_store::SyncedHistoryItem> = HashMap::new();
        for mut item in doc.items {
            if item.updated_at_ms == 0 && item.timestamp > 0 {
                item.updated_at_ms = (item.timestamp as i64).saturating_mul(1000);
            }
            let sk = item.show_key();
            match by_show.get(&sk) {
                None => {
                    by_show.insert(sk, item);
                }
                Some(prev) => {
                    let same_ep = prev.season == item.season && prev.episode == item.episode;
                    if item.updated_at_ms > prev.updated_at_ms
                        || (item.updated_at_ms == prev.updated_at_ms
                            && (item.season, item.episode, item.progress_seconds, item.completed)
                                > (prev.season, prev.episode, prev.progress_seconds, prev.completed))
                    {
                        if same_ep {
                            if item.duration_seconds.is_none() {
                                item.duration_seconds = prev.duration_seconds;
                            }
                            if item.stream_filename.is_none() {
                                item.stream_filename = prev.stream_filename.clone();
                            }
                        }
                        if item.cover_url.is_none() {
                            item.cover_url = prev.cover_url.clone();
                        }
                        if crate::sync_store::is_likely_filename(&item.title)
                            && !crate::sync_store::is_likely_filename(&prev.title)
                        {
                            item.title = prev.title.clone();
                        }
                        by_show.insert(sk, item);
                    }
                }
            }
        }
        let mut items: Vec<_> = by_show.into_values().collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.updated_at_ms));
        hist.recent = items.iter().map(|i| i.to_watch_item()).collect();
        sync.history_updated_at = items
            .iter()
            .map(|i| (i.key(), i.updated_at_ms))
            .collect();
        sync.history_deleted = doc.deleted;
        sync.history_revision = doc.revision;
        let _ = self.try_save_history(&hist);
        let _ = self.try_save_sync(&sync);
        Ok(())
    }

    pub fn apply_likes_doc(&self, doc: crate::sync_store::LikesDoc) -> Result<(), ApiError> {
        let mut favs = self
            .favorites
            .lock()
            .map_err(|_| ApiError::internal("Favorites lock poisoned"))?;
        let mut sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        favs.items = doc.items.iter().map(|i| i.to_fav()).collect();
        favs.rebuild_index();
        sync.likes_updated_at = doc
            .items
            .iter()
            .map(|i| (i.key(), i.updated_at_ms))
            .collect();
        sync.likes_deleted = doc.deleted;
        sync.likes_revision = doc.revision;
        let _ = self.try_save_favorites(&favs);
        let _ = self.try_save_sync(&sync);
        Ok(())
    }

    pub fn apply_lists_doc(&self, doc: crate::sync_store::ListsDoc) -> Result<(), ApiError> {
        let mut sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        sync.lists = doc.lists;
        sync.lists_deleted = doc.deleted;
        sync.lists_revision = doc.revision;
        self.try_save_sync(&sync)
    }

    pub fn apply_prefs_doc(&self, doc: crate::sync_store::PrefsDoc) -> Result<(), ApiError> {
        let mut sync = self
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        sync.prefs = doc.prefs;
        sync.prefs_revision = doc.revision;
        self.try_save_sync(&sync)
    }
}

pub struct AppState {
    pub service: MovieBoxService,
    pub http: reqwest::Client,
    pub stream_http: reqwest::Client,
    pub paths: StoragePaths,
    pub allow_private_net: bool,
    pub api_token: Option<String>,
    pub cache: Arc<crate::cache::CacheLayer>,
    pub release_registry: Arc<ReleaseRegistry>,
    pub relay_registry: Arc<RelayRegistry>,
    pub tv_channels: RwLock<HashMap<String, TvChannelEntry>>,
    pub subtitle_registry: Arc<SubtitleRegistry>,
    pub poster_cache: Arc<RwLock<PosterCache>>,
    pub library: Arc<Library>,
    pub accounts: crate::accounts::Accounts,
    pub firestore: Option<Arc<crate::firestore::FirestoreClient>>,
    pub transcodes: Arc<RwLock<HashMap<String, Arc<TranscodeSession>>>>,
    pub transcode_semaphore: Arc<tokio::sync::Semaphore>,
    pub thumb_jobs: Arc<RwLock<HashMap<String, Arc<ThumbJob>>>>,
    pub thumb_sources: Arc<RwLock<HashMap<String, ThumbSource>>>,
    pub thumb_frame_semaphore: Arc<tokio::sync::Semaphore>,
    pub thumb_tx: broadcast::Sender<ThumbEvent>,
    pub downloads: Arc<DownloadCoordinator>,
    pub download_semaphore: Arc<tokio::sync::Semaphore>,
    pub media_dirs: RwLock<Vec<PathBuf>>,
    pub started_at: Instant,
}

impl AppState {
    pub fn new(paths: StoragePaths) -> Arc<Self> {
        let allow_private_net =
            std::env::var("MOVIEBOX_ALLOW_PRIVATE_NET").ok().as_deref() == Some("1");
        let api_token = std::env::var("MOVIEBOX_API_TOKEN")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        Self::new_with_options(paths, allow_private_net, api_token)
    }

    pub fn new_with_options(
        paths: StoragePaths,
        allow_private_net: bool,
        api_token: Option<String>,
    ) -> Arc<Self> {
        Self::with_accounts(paths, allow_private_net, api_token, crate::accounts::Accounts::from_env())
    }

    pub(crate) fn with_accounts(
        paths: StoragePaths,
        allow_private_net: bool,
        api_token: Option<String>,
        accounts: crate::accounts::Accounts,
    ) -> Arc<Self> {
        let http = moviebox_tui::net::http_client_builder_base()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();

        // Streaming client omits total timeout so long video relays are not aborted at 30s.
        let stream_http = moviebox_tui::net::http_client_builder_base()
            .connect_timeout(std::time::Duration::from_secs(15))
            .read_timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| http.clone());

        let firestore = crate::firestore::FirestoreClient::from_env(http.clone());
        let library = Arc::new(Library::open(paths.clone(), false));
        let (thumb_tx, _) = broadcast::channel(64);

        let dl_dir = moviebox_tui::service::resolve_download_dir(None);
        crate::reservoir::configure_disk_cache_root(&paths.cache_dir.join("reservoir"));
        let cache = Arc::new(crate::cache::CacheLayer::new(&paths.cache_dir));
        let state = Arc::new(Self {
            service: MovieBoxService::new(),
            http,
            stream_http,
            paths,
            allow_private_net,
            api_token,
            cache,
            release_registry: Arc::new(ReleaseRegistry::default()),
            relay_registry: Arc::new(RelayRegistry::default()),
            tv_channels: RwLock::new(HashMap::new()),
            subtitle_registry: Arc::new(SubtitleRegistry::default()),
            poster_cache: Arc::new(RwLock::new(PosterCache::default())),
            library,
            accounts,
            firestore,
            transcodes: Arc::new(RwLock::new(HashMap::new())),
            transcode_semaphore: Arc::new(tokio::sync::Semaphore::new(4)),
            thumb_jobs: Arc::new(RwLock::new(HashMap::new())),
            thumb_sources: Arc::new(RwLock::new(HashMap::new())),
            thumb_frame_semaphore: Arc::new(tokio::sync::Semaphore::new(2)),
            thumb_tx,
            downloads: Arc::new(DownloadCoordinator::new()),
            download_semaphore: Arc::new(tokio::sync::Semaphore::new(2)),
            media_dirs: RwLock::new(vec![dl_dir]),
            started_at: Instant::now(),
        });

        crate::ffmpeg::spawn_session_reaper(Arc::clone(&state));
        state
    }

    pub fn load_config(&self) -> moviebox_tui::config::Config {
        if self.paths.config_path.exists()
            && let Ok(raw) = std::fs::read_to_string(&self.paths.config_path)
            && let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw)
        {
            if let Some(obj) = val.as_object_mut()
                && let Some(prov) = obj.get("active_provider").and_then(|v| v.as_str())
            {
                let normalized = moviebox_tui::providers::models::ProviderKind::parse(prov)
                    .map(|p| p.cache_key().to_string())
                    .unwrap_or_else(|| "moviebox".to_string());
                obj.insert("active_provider".to_string(), serde_json::Value::String(normalized));
            }
            if let Ok(cfg) = serde_json::from_value::<moviebox_tui::config::Config>(val) {
                return cfg;
            }
        }
        moviebox_tui::config::Config::default()
    }

    pub fn try_save_config(&self, cfg: &moviebox_tui::config::Config) -> Result<(), ApiError> {
        let json = serde_json::to_string_pretty(cfg)
            .map_err(|e| ApiError::internal(format!("Failed serializing config: {e}")))?;
        moviebox_tui::cache::atomic_write_file(&self.paths.config_path, json.as_bytes())
            .map_err(|e| ApiError::internal(format!("Failed saving config: {e}")))
    }

    pub fn save_config(&self, cfg: &moviebox_tui::config::Config) {
        if let Err(err) = self.try_save_config(cfg) {
            log::warn!("{}", err.message);
        }
    }

    pub fn load_tv_playlists(&self) -> Vec<String> {
        if self.paths.tv_path.exists()
            && let Ok(raw) = std::fs::read_to_string(&self.paths.tv_path)
            && let Ok(list) = serde_json::from_str::<Vec<String>>(&raw)
        {
            return list;
        }
        Vec::new()
    }

    pub fn try_save_tv_playlists(&self, list: &[String]) -> Result<(), ApiError> {
        let json = serde_json::to_string_pretty(list)
            .map_err(|e| ApiError::internal(format!("Failed serializing TV playlists: {e}")))?;
        moviebox_tui::cache::atomic_write_file(&self.paths.tv_path, json.as_bytes())
            .map_err(|e| ApiError::internal(format!("Failed saving TV playlists: {e}")))
    }

    pub fn save_tv_playlists(&self, list: &[String]) {
        if let Err(err) = self.try_save_tv_playlists(list) {
            log::warn!("{}", err.message);
        }
    }

    pub fn load_addons(&self) -> Vec<moviebox_tui::providers::addons::InstalledAddon> {
        let mut list = if self.paths.addons_path.exists()
            && let Ok(raw) = std::fs::read_to_string(&self.paths.addons_path)
            && let Ok(parsed) =
                serde_json::from_str::<Vec<moviebox_tui::providers::addons::InstalledAddon>>(&raw)
        {
            parsed
        } else {
            Vec::new()
        };
        if !list.iter().any(|a| a.is_core()) {
            list.insert(
                0,
                moviebox_tui::providers::addons::InstalledAddon::cinemeta_default(),
            );
        } else {
            for addon in &mut list {
                if addon.is_core() {
                    addon.enabled = true;
                }
            }
        }
        list
    }

    pub fn try_save_addons(
        &self,
        addons: &[moviebox_tui::providers::addons::InstalledAddon],
    ) -> Result<(), ApiError> {
        let json = serde_json::to_string_pretty(addons)
            .map_err(|e| ApiError::internal(format!("Failed serializing addons: {e}")))?;
        moviebox_tui::cache::atomic_write_file(&self.paths.addons_path, json.as_bytes())
            .map_err(|e| ApiError::internal(format!("Failed saving addons: {e}")))
    }

    pub fn save_addons(&self, addons: &[moviebox_tui::providers::addons::InstalledAddon]) {
        if let Err(err) = self.try_save_addons(addons) {
            log::warn!("{}", err.message);
        }
    }
}
