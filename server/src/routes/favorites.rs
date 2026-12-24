use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::favorites::FavoriteItem;

use crate::routes::catalog::proxied_poster;
use crate::state::{ApiError, AppState, Library};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/favorites", get(list_favorites))
        .route("/api/favorites/toggle", post(toggle_favorite))
}

#[derive(Serialize)]
struct FavoriteDto {
    #[serde(flatten)]
    item: FavoriteItem,
    poster_proxy_url: Option<String>,
    media_type: &'static str,
}

async fn list_favorites(
    axum::Extension(state): axum::Extension<Arc<Library>>,
) -> Result<Json<Vec<FavoriteDto>>, ApiError> {
    let items = state
        .favorites
        .lock()
        .map_err(|_| ApiError::internal("Favorites lock poisoned"))?
        .items
        .clone();

    let mut out: Vec<FavoriteDto> = items
        .into_iter()
        .map(|item| {
            let poster_proxy_url = proxied_poster(item.cover_url.as_deref());
            let media_type = if item.stype == 2 { "series" } else { "movie" };
            FavoriteDto {
                item,
                poster_proxy_url,
                media_type,
            }
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.item.added_at));
    Ok(Json(out))
}

#[derive(Deserialize)]
struct ToggleFavoriteRequest {
    provider: String,
    subject_id: String,
    title: String,
    cover_url: Option<String>,
    is_series: Option<bool>,
    release_year: Option<String>,
}

#[derive(Serialize)]
struct ToggleFavoriteResponse {
    is_favorite: bool,
}

async fn toggle_favorite(
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Json(req): Json<ToggleFavoriteRequest>,
) -> Result<Json<ToggleFavoriteResponse>, ApiError> {
    let item = FavoriteItem {
        provider: req.provider,
        subject_id: req.subject_id,
        title: req.title,
        cover_url: req.cover_url,
        stype: if req.is_series.unwrap_or(false) { 2 } else { 1 },
        release_year: req.release_year.unwrap_or_default(),
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };

    let now_favorited = {
        let mut guard = state
            .favorites
            .lock()
            .map_err(|_| ApiError::internal("Favorites lock poisoned"))?;
        let res = guard.toggle(item);
        state.try_save_favorites(&guard)?;
        res
    };

    Ok(Json(ToggleFavoriteResponse {
        is_favorite: now_favorited,
    }))
}
