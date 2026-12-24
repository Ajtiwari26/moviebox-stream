use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::routing::{get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::favorites::FavoriteItem;

use crate::routes::catalog::proxied_poster;
use crate::state::{ApiError, AppState, Library};
use crate::sync_store::{like_key, now_ms, prune_tombstones};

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
    State(app): State<Arc<AppState>>,
    axum::Extension(state): axum::Extension<Arc<Library>>,
    Json(req): Json<ToggleFavoriteRequest>,
) -> Result<Json<ToggleFavoriteResponse>, ApiError> {
    let key = like_key(&req.provider, &req.subject_id);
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

    let rev = {
        let now = now_ms();
        let mut sync = state
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        if now_favorited {
            sync.likes_deleted.remove(&key);
            sync.likes_updated_at.insert(key, now);
        } else {
            sync.likes_updated_at.remove(&key);
            sync.likes_deleted.insert(key, now);
        }
        prune_tombstones(&mut sync.likes_deleted, now);
        let r = now.max(sync.likes_revision + 1);
        sync.likes_revision = r;
        let _ = state.try_save_sync(&sync);
        r
    };

    if let (Some(fs), Some(uid)) = (&app.firestore, &state.user_id) {
        let user_lock = app.accounts.sync_lock(uid).await;
        let _guard = user_lock.lock().await;
        let now = now_ms();
        if let Ok(mut local_doc) = state.export_likes_doc() {
            let mut merged_rev = rev.max(local_doc.revision);
            if let Ok(Some(remote)) = fs
                .get_json::<crate::sync_store::LikesDoc>(&format!("users/{uid}/sync/likes"))
                .await
            {
                let (merged_items, merged_del, changed) = crate::sync_store::merge_likes(
                    &remote.items,
                    &remote.deleted,
                    &local_doc.items,
                    &crate::sync_store::tombstones_to_vec(&local_doc.deleted),
                    now,
                );
                merged_rev = if changed {
                    now.max(remote.revision + 1).max(local_doc.revision + 1)
                } else {
                    remote.revision.max(local_doc.revision)
                };
                local_doc = crate::sync_store::LikesDoc {
                    items: merged_items,
                    deleted: merged_del,
                    revision: merged_rev,
                };
                let _ = state.apply_likes_doc(local_doc.clone());
            } else {
                local_doc.revision = merged_rev;
            }
            if let Err(e) = fs
                .set_json(&format!("users/{uid}/sync/likes"), &local_doc)
                .await
            {
                log::warn!("Cloud likes write failed for {uid}: {}", e.message);
            } else {
                app.accounts
                    .bump_revision_and_persist_user(&app, Some(uid), None, Some(merged_rev), None, None)
                    .await;
            }
        }
    }

    Ok(Json(ToggleFavoriteResponse {
        is_favorite: now_favorited,
    }))
}
