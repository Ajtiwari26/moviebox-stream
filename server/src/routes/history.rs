use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::history::WatchHistoryItem;

use crate::routes::catalog::{CatalogCardDto, proxied_poster};
use crate::state::{ApiError, AppState, Library};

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

async fn update_progress(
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
    Ok(StatusCode::NO_CONTENT)
}

async fn mark_watched(
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Json(req): Json<ProgressUpdateRequest>,
) -> Result<StatusCode, ApiError> {
    let item = WatchHistoryItem {
        provider: req.provider,
        subject_id: req.subject_id,
        title: req.title,
        cover_url: req.cover_url,
        stype: if req.is_series.unwrap_or(false) { 2 } else { 1 },
        release_year: req.release_year.unwrap_or_default(),
        season: req.season.unwrap_or(0),
        episode: req.episode.unwrap_or(0),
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
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_history_item(
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Path((provider, subject_id, season, episode)): Path<(String, String, usize, usize)>,
) -> Result<StatusCode, ApiError> {
    let mut guard = state
        .history
        .lock()
        .map_err(|_| ApiError::internal("History lock poisoned"))?;
    guard.remove(&provider, &subject_id, season, episode);
    state.try_save_history(&guard)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_history(axum::Extension(state): axum::Extension<Arc<Library>>) -> Result<StatusCode, ApiError> {
    let mut guard = state
        .history
        .lock()
        .map_err(|_| ApiError::internal("History lock poisoned"))?;
    guard.clear();
    state.try_save_history(&guard)?;
    Ok(StatusCode::NO_CONTENT)
}
