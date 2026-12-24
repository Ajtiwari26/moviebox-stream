use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::history::WatchHistoryItem;

use crate::routes::catalog::{CatalogCardDto, proxied_poster};
use crate::state::{ApiError, AppState, Library};
use crate::sync_store::{history_key, now_ms, prune_tombstones};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/history", get(get_history).delete(clear_history))
        .route("/api/history/progress", post(update_progress))
        .route("/api/history/watched", post(mark_watched))
        .route(
            "/api/history/{provider}/{subject_id}/{season}/{episode}",
            delete(remove_history_item),
        )
}

#[derive(Serialize)]
struct HistoryItemDto {
    #[serde(flatten)]
    item: WatchHistoryItem,
    poster_proxy_url: Option<String>,
    progress_pct: Option<f32>,
    time_ago: String,
}

#[derive(Serialize)]
struct HistoryResponse {
    continue_watching: Vec<CatalogCardDto>,
    recent: Vec<HistoryItemDto>,
}

async fn get_history(axum::Extension(state): axum::Extension<Arc<Library>>) -> Result<Json<HistoryResponse>, ApiError> {
    let recent_items = {
        let mut guard = state
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        guard.reconcile_pending_playback_states();
        let mut items = guard.recent.clone();
        items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        items
    };

    let continue_watching = recent_items
        .iter()
        .filter(|i| i.is_in_progress())
        .map(CatalogCardDto::from_history_item)
        .collect();

    let recent = recent_items
        .into_iter()
        .map(|item| {
            let poster_proxy_url = proxied_poster(item.cover_url.as_deref());
            let progress_pct = item.progress_percentage();
            let time_ago = item.formatted_relative_time();
            HistoryItemDto {
                item,
                poster_proxy_url,
                progress_pct,
                time_ago,
            }
        })
        .collect();

    Ok(Json(HistoryResponse {
        continue_watching,
        recent,
    }))
}

#[derive(Deserialize)]
struct ProgressUpdateRequest {
    provider: String,
    subject_id: String,
    title: String,
    cover_url: Option<String>,
    is_series: Option<bool>,
    release_year: Option<String>,
    season: Option<usize>,
    episode: Option<usize>,
    progress_seconds: u64,
    duration_seconds: Option<u64>,
    completed: Option<bool>,
    stream_filename: Option<String>,
}

async fn persist_history_cloud(app: &Arc<AppState>, lib: &Arc<Library>, rev: i64) {
    if let (Some(fs), Some(uid)) = (&app.firestore, &lib.user_id)
        && let Ok(doc) = lib.export_history_doc()
    {
        if let Err(e) = fs.set_json(&format!("users/{uid}/sync/history"), &doc).await {
            log::warn!("Cloud history write failed for {uid}: {}", e.message);
            return;
        }
        app.accounts
            .bump_revision_and_persist_user(app, Some(uid), Some(rev), None, None, None)
            .await;
    }
}

fn record_history_mutation(
    lib: &Library,
    item_key: Option<String>,
    deleted_keys: Vec<String>,
) -> Result<i64, ApiError> {
    let now = now_ms();
    let mut sync = lib
        .sync
        .lock()
        .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
    if let Some(k) = item_key {
        sync.history_deleted.remove(&k);
        sync.history_updated_at.insert(k, now);
    }
    for dk in deleted_keys {
        sync.history_updated_at.remove(&dk);
        sync.history_deleted.insert(dk, now);
    }
    prune_tombstones(&mut sync.history_deleted, now);
    let rev = now.max(sync.history_revision + 1);
    sync.history_revision = rev;
    let _ = lib.try_save_sync(&sync);
    Ok(rev)
}

async fn update_progress(
    State(app): State<Arc<AppState>>,
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Json(req): Json<ProgressUpdateRequest>,
) -> Result<StatusCode, ApiError> {
    let completed = req.completed.unwrap_or_else(|| {
        req.duration_seconds
            .filter(|&d| d > 0)
            .is_some_and(|d| req.progress_seconds >= ((d as f64) * 0.90) as u64)
    });

    let season = req.season.unwrap_or(0);
    let episode = req.episode.unwrap_or(0);
    let key = history_key(&req.provider, &req.subject_id, season, episode);

    {
        let mut guard = state
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        let preserved_stream_filename = req.stream_filename.or_else(|| {
            guard
                .get_item(
                    &req.provider,
                    &req.subject_id,
                    season,
                    episode,
                    Some(&req.title),
                )
                .and_then(|prev| prev.stream_filename.clone())
        });

        let item = WatchHistoryItem {
            provider: req.provider,
            subject_id: req.subject_id,
            title: req.title,
            cover_url: req.cover_url,
            stype: if req.is_series.unwrap_or(false) { 2 } else { 1 },
            release_year: req.release_year.unwrap_or_default(),
            season,
            episode,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            duration_seconds: req.duration_seconds,
            progress_seconds: req.progress_seconds,
            completed,
            stream_filename: preserved_stream_filename,
        };

        guard.update_progress(item, req.progress_seconds, req.duration_seconds, completed);
        state.try_save_history(&guard)?;
    }
    let rev = record_history_mutation(&state, Some(key), Vec::new())?;
    persist_history_cloud(&app, &state, rev).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn mark_watched(
    State(app): State<Arc<AppState>>,
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Json(req): Json<ProgressUpdateRequest>,
) -> Result<StatusCode, ApiError> {
    let season = req.season.unwrap_or(0);
    let episode = req.episode.unwrap_or(0);
    let key = history_key(&req.provider, &req.subject_id, season, episode);
    {
        let item = WatchHistoryItem {
            provider: req.provider,
            subject_id: req.subject_id,
            title: req.title,
            cover_url: req.cover_url,
            stype: if req.is_series.unwrap_or(false) { 2 } else { 1 },
            release_year: req.release_year.unwrap_or_default(),
            season,
            episode,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            duration_seconds: req.duration_seconds,
            progress_seconds: req.duration_seconds.unwrap_or(req.progress_seconds),
            completed: true,
            stream_filename: req.stream_filename,
        };
        let mut guard = state
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        guard.mark_watched(item);
        state.try_save_history(&guard)?;
    }
    let rev = record_history_mutation(&state, Some(key), Vec::new())?;
    persist_history_cloud(&app, &state, rev).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_history_item(
    State(app): State<Arc<AppState>>,
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Path((provider, subject_id, season, episode)): Path<(String, String, usize, usize)>,
) -> Result<StatusCode, ApiError> {
    let key = history_key(&provider, &subject_id, season, episode);
    {
        let mut guard = state
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        guard.remove(&provider, &subject_id, season, episode);
        state.try_save_history(&guard)?;
    }
    let rev = record_history_mutation(&state, None, vec![key])?;
    persist_history_cloud(&app, &state, rev).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_history(
    State(app): State<Arc<AppState>>,
    axum::Extension(state): axum::Extension<Arc<Library>>,
) -> Result<StatusCode, ApiError> {
    let deleted_keys: Vec<String> = {
        let mut guard = state
            .history
            .lock()
            .map_err(|_| ApiError::internal("History lock poisoned"))?;
        let keys = guard
            .recent
            .iter()
            .map(|i| history_key(&i.provider, &i.subject_id, i.season, i.episode))
            .collect();
        guard.clear();
        state.try_save_history(&guard)?;
        keys
    };
    let rev = record_history_mutation(&state, None, deleted_keys)?;
    persist_history_cloud(&app, &state, rev).await;
    Ok(StatusCode::NO_CONTENT)
}
