// Knot-style cross-device synchronization and account management endpoints.
// Used identically by Web and future Mobile clients (cookie or Bearer session).
use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};

use crate::accounts::UserProfileDto;
use crate::routes::catalog::proxied_poster;
use crate::state::{ApiError, AppState, Library};
use crate::sync_store::{
    HistoryDoc, LikesDoc, ListsDoc, PrefsDoc, SyncedHistoryItem, SyncedLikeItem, TombstoneEntry,
    UserPrefs, UserWatchlist, WatchlistItem, list_item_key, merge_history, merge_likes,
    merge_lists, merge_prefs, now_ms, prune_tombstones, tombstones_to_vec,
};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/account/me", get(get_me).patch(update_me))
        .route("/api/account/migrate-guest", post(migrate_guest))
        .route("/api/sync/status", get(sync_status))
        .route("/api/sync/history", post(sync_history))
        .route("/api/sync/likes", post(sync_likes))
        .route("/api/sync/lists", post(sync_lists))
        .route("/api/sync/prefs", post(sync_prefs))
        .route(
            "/api/sync/resume/{provider}/{subject_id}",
            get(get_resume_for_title),
        )
        .route("/api/lists", get(get_lists).post(create_list))
        .route("/api/lists/{id}", put_list_route().delete(delete_list))
        .route("/api/lists/{id}/items", post(add_list_item))
        .route(
            "/api/lists/{id}/items/{provider}/{subject_id}",
            delete(remove_list_item),
        )
}

fn put_list_route() -> axum::routing::MethodRouter<Arc<AppState>> {
    axum::routing::put(update_list)
}

async fn get_me(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
) -> Result<Json<UserProfileDto>, ApiError> {
    let Some(ref uid) = library.user_id else {
        let sync = library
            .sync
            .lock()
            .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
        return Ok(Json(UserProfileDto {
            user_id: "admin".to_string(),
            is_guest: false,
            display_name: "Administrator".to_string(),
            avatar_url: None,
            email: None,
            phone_number: None,
            linked_providers: vec!["token".to_string()],
            history_revision: sync.history_revision,
            likes_revision: sync.likes_revision,
            lists_revision: sync.lists_revision,
            prefs_revision: sync.prefs_revision,
        }));
    };
    let user = state
        .accounts
        .load_user(&state, uid)
        .await?
        .ok_or_else(|| ApiError::not_found("Account not found"))?;
    Ok(Json(user.to_profile_dto()))
}

#[derive(Deserialize)]
struct UpdateMeRequest {
    display_name: Option<String>,
    avatar_url: Option<String>,
}

async fn update_me(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<UpdateMeRequest>,
) -> Result<Json<UserProfileDto>, ApiError> {
    let uid = library
        .user_id
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("Administrator profile is managed via token"))?;
    let dto = state
        .accounts
        .update_profile(&state, uid, req.display_name, req.avatar_url)
        .await?;
    Ok(Json(dto))
}

#[derive(Deserialize)]
struct MigrateGuestRequest {
    guest_user_id: String,
}

async fn migrate_guest(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<MigrateGuestRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let uid = library
        .user_id
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("Sign in with an account first"))?;
    let (h, l, li) = state
        .accounts
        .migrate_guest_into(&state, req.guest_user_id.trim(), uid)
        .await?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "history_migrated": h,
        "likes_migrated": l,
        "lists_migrated": li
    })))
}

#[derive(Serialize)]
struct SyncStatusResponse {
    history_revision: i64,
    likes_revision: i64,
    lists_revision: i64,
    prefs_revision: i64,
    server_time_ms: i64,
    cloud_sync_enabled: bool,
}

async fn sync_status(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
) -> Result<Json<SyncStatusResponse>, ApiError> {
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(user)) = state.accounts.load_user(&state, uid).await
    {
        state
            .accounts
            .pull_remote_into_library(fs, &user, &library)
            .await;
        return Ok(Json(SyncStatusResponse {
            history_revision: user.history_revision,
            likes_revision: user.likes_revision,
            lists_revision: user.lists_revision,
            prefs_revision: user.prefs_revision,
            server_time_ms: now_ms(),
            cloud_sync_enabled: true,
        }));
    }
    let sync = library
        .sync
        .lock()
        .map_err(|_| ApiError::internal("Sync lock poisoned"))?;
    Ok(Json(SyncStatusResponse {
        history_revision: sync.history_revision,
        likes_revision: sync.likes_revision,
        lists_revision: sync.lists_revision,
        prefs_revision: sync.prefs_revision,
        server_time_ms: now_ms(),
        cloud_sync_enabled: state.firestore.is_some(),
    }))
}

#[derive(Deserialize)]
struct SyncHistoryRequest {
    #[serde(default)]
    items: Vec<SyncedHistoryItem>,
    #[serde(default)]
    deleted_keys: Vec<TombstoneEntry>,
}

#[derive(Serialize)]
struct SyncHistoryResponse {
    revision: i64,
    items: Vec<SyncedHistoryItem>,
    deleted_keys: Vec<TombstoneEntry>,
}

async fn sync_history(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<SyncHistoryRequest>,
) -> Result<Json<SyncHistoryResponse>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let local = library.export_history_doc()?;
    let mut base_items = local.items.clone();
    let mut base_deleted = local.deleted.clone();
    let mut base_rev = local.revision;
    let mut merged_with_remote = false;
    let mut local_ahead_of_remote = false;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(remote)) = fs.get_json::<HistoryDoc>(&format!("users/{uid}/sync/history")).await
    {
        let (items_lr, del_lr, ch_lr) = merge_history(
            &remote.items,
            &remote.deleted,
            &local.items,
            &tombstones_to_vec(&local.deleted),
            now,
        );
        base_items = items_lr;
        base_deleted = del_lr;
        base_rev = remote.revision.max(local.revision);
        merged_with_remote = true;
        local_ahead_of_remote = ch_lr;
    }

    let (merged, tomb, changed) = merge_history(
        &base_items,
        &base_deleted,
        &req.items,
        &req.deleted_keys,
        now,
    );
    let needs_cloud_write = changed || local_ahead_of_remote || (!merged_with_remote && !merged.is_empty());
    let rev = if changed || local_ahead_of_remote || base_rev == 0 {
        now.max(base_rev + 1)
    } else {
        base_rev
    };
    let doc = HistoryDoc {
        items: merged,
        deleted: tomb,
        revision: rev,
    };
    library.apply_history_doc(doc.clone())?;
    if needs_cloud_write
        && let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
    {
        fs.set_json(&format!("users/{uid}/sync/history"), &doc)
            .await?;
        state
            .accounts
            .bump_revision_and_persist_user(&state, Some(uid), Some(rev), None, None, None)
            .await;
    }
    Ok(Json(SyncHistoryResponse {
        revision: doc.revision,
        deleted_keys: tombstones_to_vec(&doc.deleted),
        items: doc.items,
    }))
}

#[derive(Deserialize)]
struct SyncLikesRequest {
    #[serde(default)]
    items: Vec<SyncedLikeItem>,
    #[serde(default)]
    deleted_keys: Vec<TombstoneEntry>,
}

#[derive(Serialize)]
struct SyncLikesResponse {
    revision: i64,
    items: Vec<SyncedLikeItem>,
    deleted_keys: Vec<TombstoneEntry>,
}

async fn sync_likes(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<SyncLikesRequest>,
) -> Result<Json<SyncLikesResponse>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let local = library.export_likes_doc()?;
    let mut base_items = local.items.clone();
    let mut base_deleted = local.deleted.clone();
    let mut base_rev = local.revision;
    let mut local_ahead_of_remote = false;
    let mut has_remote = false;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(remote)) = fs.get_json::<LikesDoc>(&format!("users/{uid}/sync/likes")).await
    {
        let (items_lr, del_lr, ch_lr) = merge_likes(
            &remote.items,
            &remote.deleted,
            &local.items,
            &tombstones_to_vec(&local.deleted),
            now,
        );
        base_items = items_lr;
        base_deleted = del_lr;
        base_rev = remote.revision.max(local.revision);
        local_ahead_of_remote = ch_lr;
        has_remote = true;
    }

    let (merged, tomb, changed) = merge_likes(
        &base_items,
        &base_deleted,
        &req.items,
        &req.deleted_keys,
        now,
    );
    let needs_cloud_write = changed || local_ahead_of_remote || (!has_remote && !merged.is_empty());
    let rev = if changed || local_ahead_of_remote || base_rev == 0 {
        now.max(base_rev + 1)
    } else {
        base_rev
    };
    let doc = LikesDoc {
        items: merged,
        deleted: tomb,
        revision: rev,
    };
    library.apply_likes_doc(doc.clone())?;
    if needs_cloud_write
        && let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
    {
        fs.set_json(&format!("users/{uid}/sync/likes"), &doc).await?;
        state
            .accounts
            .bump_revision_and_persist_user(&state, Some(uid), None, Some(rev), None, None)
            .await;
    }
    Ok(Json(SyncLikesResponse {
        revision: doc.revision,
        deleted_keys: tombstones_to_vec(&doc.deleted),
        items: doc.items,
    }))
}

#[derive(Deserialize)]
struct SyncListsRequest {
    #[serde(default)]
    lists: Vec<UserWatchlist>,
    #[serde(default)]
    deleted_keys: Vec<TombstoneEntry>,
}

#[derive(Serialize)]
struct SyncListsResponse {
    revision: i64,
    lists: Vec<UserWatchlist>,
    deleted_keys: Vec<TombstoneEntry>,
}

async fn sync_lists(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<SyncListsRequest>,
) -> Result<Json<SyncListsResponse>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let local = library.export_lists_doc()?;
    let mut base_lists = local.lists.clone();
    let mut base_deleted = local.deleted.clone();
    let mut base_rev = local.revision;
    let mut local_ahead_of_remote = false;
    let mut has_remote = false;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(remote)) = fs.get_json::<ListsDoc>(&format!("users/{uid}/sync/lists")).await
    {
        let (lists_lr, del_lr, ch_lr) = merge_lists(
            &remote.lists,
            &remote.deleted,
            &local.lists,
            &tombstones_to_vec(&local.deleted),
            now,
        );
        base_lists = lists_lr;
        base_deleted = del_lr;
        base_rev = remote.revision.max(local.revision);
        local_ahead_of_remote = ch_lr;
        has_remote = true;
    }

    let (merged, tomb, changed) = merge_lists(
        &base_lists,
        &base_deleted,
        &req.lists,
        &req.deleted_keys,
        now,
    );
    let needs_cloud_write = changed || local_ahead_of_remote || (!has_remote && !merged.is_empty());
    let rev = if changed || local_ahead_of_remote || base_rev == 0 {
        now.max(base_rev + 1)
    } else {
        base_rev
    };
    let doc = ListsDoc {
        lists: merged,
        deleted: tomb,
        revision: rev,
    };
    library.apply_lists_doc(doc.clone())?;
    if needs_cloud_write
        && let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
    {
        fs.set_json(&format!("users/{uid}/sync/lists"), &doc).await?;
        state
            .accounts
            .bump_revision_and_persist_user(&state, Some(uid), None, None, Some(rev), None)
            .await;
    }
    Ok(Json(SyncListsResponse {
        revision: doc.revision,
        deleted_keys: tombstones_to_vec(&doc.deleted),
        lists: doc.lists,
    }))
}

#[derive(Deserialize)]
struct SyncPrefsRequest {
    prefs: UserPrefs,
}

#[derive(Serialize)]
struct SyncPrefsResponse {
    revision: i64,
    prefs: UserPrefs,
}

async fn sync_prefs(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<SyncPrefsRequest>,
) -> Result<Json<SyncPrefsResponse>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let local = library.export_prefs_doc()?;
    let mut base_prefs = local.prefs.clone();
    let mut base_rev = local.revision;
    let mut local_ahead_of_remote = false;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(remote)) = fs.get_json::<PrefsDoc>(&format!("users/{uid}/sync/prefs")).await
    {
        let (merged_lr, ch_lr) = merge_prefs(&remote.prefs, &local.prefs);
        base_prefs = merged_lr;
        base_rev = remote.revision.max(local.revision);
        local_ahead_of_remote = ch_lr;
    }
    let (merged, changed) = merge_prefs(&base_prefs, &req.prefs);
    let rev = if changed || local_ahead_of_remote {
        now.max(base_rev + 1)
    } else {
        base_rev
    };
    let doc = PrefsDoc {
        prefs: merged,
        revision: rev,
    };
    library.apply_prefs_doc(doc.clone())?;
    if (changed || local_ahead_of_remote)
        && let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
    {
        fs.set_json(&format!("users/{uid}/sync/prefs"), &doc).await?;
        state
            .accounts
            .bump_revision_and_persist_user(&state, Some(uid), None, None, None, Some(rev))
            .await;
    }
    Ok(Json(SyncPrefsResponse {
        revision: doc.revision,
        prefs: doc.prefs,
    }))
}

#[derive(Serialize)]
struct ResumeLookupResponse {
    item: Option<SyncedHistoryItem>,
}

async fn get_resume_for_title(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Path((provider, subject_id)): Path<(String, String)>,
) -> Result<Json<ResumeLookupResponse>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let mut doc = library.export_history_doc()?;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(remote)) = fs.get_json::<HistoryDoc>(&format!("users/{uid}/sync/history")).await
    {
        let now = now_ms();
        let (merged, tomb, changed_vs_remote) = merge_history(
            &remote.items,
            &remote.deleted,
            &doc.items,
            &tombstones_to_vec(&doc.deleted),
            now,
        );
        let rev = if changed_vs_remote {
            now.max(remote.revision + 1).max(doc.revision + 1)
        } else {
            remote.revision.max(doc.revision)
        };
        doc = HistoryDoc {
            items: merged,
            deleted: tomb,
            revision: rev,
        };
        let _ = library.apply_history_doc(doc.clone());
    }
    let prov = provider.trim().to_ascii_lowercase();
    let sid = subject_id.trim();
    let latest = doc
        .items
        .into_iter()
        .filter(|i| i.provider.eq_ignore_ascii_case(&prov) && i.subject_id == sid)
        .max_by_key(|i| i.updated_at_ms);
    Ok(Json(ResumeLookupResponse { item: latest }))
}

#[derive(Serialize)]
struct WatchlistDto {
    #[serde(flatten)]
    list: UserWatchlist,
    poster_proxy_url: Option<String>,
}

fn to_watchlist_dto(list: UserWatchlist) -> WatchlistDto {
    let poster_proxy_url = proxied_poster(list.cover_url.as_deref());
    WatchlistDto {
        list,
        poster_proxy_url,
    }
}

async fn load_merged_lists_doc(
    state: &Arc<AppState>,
    library: &Library,
) -> Result<ListsDoc, ApiError> {
    let mut doc = library.export_lists_doc()?;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id)
        && let Ok(Some(remote)) = fs.get_json::<ListsDoc>(&format!("users/{uid}/sync/lists")).await
    {
        let now = now_ms();
        let (merged, tomb, changed_vs_remote) = merge_lists(
            &remote.lists,
            &remote.deleted,
            &doc.lists,
            &tombstones_to_vec(&doc.deleted),
            now,
        );
        let rev = if changed_vs_remote {
            now.max(remote.revision + 1).max(doc.revision + 1)
        } else {
            remote.revision.max(doc.revision)
        };
        doc = ListsDoc {
            lists: merged,
            deleted: tomb,
            revision: rev,
        };
        let _ = library.apply_lists_doc(doc.clone());
    }
    Ok(doc)
}

async fn persist_lists(
    state: &Arc<AppState>,
    library: &Arc<Library>,
    doc: &ListsDoc,
) -> Result<(), ApiError> {
    library.apply_lists_doc(doc.clone())?;
    if let (Some(fs), Some(uid)) = (&state.firestore, &library.user_id) {
        fs.set_json(&format!("users/{uid}/sync/lists"), doc).await?;
        state
            .accounts
            .bump_revision_and_persist_user(state, Some(uid), None, None, Some(doc.revision), None)
            .await;
    }
    Ok(())
}

async fn get_lists(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let doc = load_merged_lists_doc(&state, &library).await?;
    let lists: Vec<WatchlistDto> = doc.lists.into_iter().map(to_watchlist_dto).collect();
    Ok(Json(serde_json::json!({
        "revision": doc.revision,
        "lists": lists
    })))
}

#[derive(Deserialize)]
struct CreateListRequest {
    id: Option<String>,
    title: String,
    description: Option<String>,
    #[serde(default)]
    items: Vec<WatchlistItem>,
}

async fn create_list(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Json(req): Json<CreateListRequest>,
) -> Result<(StatusCode, Json<WatchlistDto>), ApiError> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err(ApiError::bad_request("List title is required"));
    }
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let id = req
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 80)
        .map(str::to_string)
        .unwrap_or_else(|| format!("wl_{}", uuid::Uuid::new_v4().simple()));
    let mut doc = load_merged_lists_doc(&state, &library).await?;
    let mut items = req.items;
    for item in &mut items {
        if item.added_at_ms == 0 {
            item.added_at_ms = now;
        }
    }
    let mut list = UserWatchlist {
        id: id.clone(),
        title: title.chars().take(80).collect(),
        description: req
            .description
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect(),
        cover_url: None,
        items,
        deleted_items: HashMap::new(),
        created_at_ms: now,
        updated_at_ms: now,
    };
    list.refresh_cover();
    doc.deleted.remove(&id);
    doc.lists.retain(|l| l.id != id);
    doc.lists.insert(0, list.clone());
    doc.revision = now.max(doc.revision + 1);
    persist_lists(&state, &library, &doc).await?;
    Ok((StatusCode::CREATED, Json(to_watchlist_dto(list))))
}

#[derive(Deserialize)]
struct UpdateListRequest {
    title: Option<String>,
    description: Option<String>,
}

async fn update_list(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateListRequest>,
) -> Result<Json<WatchlistDto>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let mut doc = load_merged_lists_doc(&state, &library).await?;
    let list = doc
        .lists
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or_else(|| ApiError::not_found("List not found"))?;
    if let Some(t) = req.title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            list.title = trimmed.chars().take(80).collect();
        }
    }
    if let Some(d) = req.description {
        list.description = d.chars().take(300).collect();
    }
    list.updated_at_ms = now;
    let updated = list.clone();
    doc.revision = now.max(doc.revision + 1);
    persist_lists(&state, &library, &doc).await?;
    Ok(Json(to_watchlist_dto(updated)))
}

async fn delete_list(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let mut doc = load_merged_lists_doc(&state, &library).await?;
    doc.lists.retain(|l| l.id != id);
    doc.deleted.insert(id, now);
    prune_tombstones(&mut doc.deleted, now);
    doc.revision = now.max(doc.revision + 1);
    persist_lists(&state, &library, &doc).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_list_item(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Path(id): Path<String>,
    Json(mut item): Json<WatchlistItem>,
) -> Result<Json<WatchlistDto>, ApiError> {
    if item.provider.trim().is_empty()
        || item.subject_id.trim().is_empty()
        || item.title.trim().is_empty()
    {
        return Err(ApiError::bad_request("provider, subject_id, and title are required"));
    }
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    item.added_at_ms = now;
    let ik = item.key();
    let mut doc = load_merged_lists_doc(&state, &library).await?;
    let list = doc
        .lists
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or_else(|| ApiError::not_found("List not found"))?;
    list.deleted_items.remove(&ik);
    list.items.retain(|existing| existing.key() != ik);
    list.items.push(item);
    list.refresh_cover();
    list.updated_at_ms = now;
    let updated = list.clone();
    doc.revision = now.max(doc.revision + 1);
    persist_lists(&state, &library, &doc).await?;
    Ok(Json(to_watchlist_dto(updated)))
}

async fn remove_list_item(
    State(state): State<Arc<AppState>>,
    Extension(library): Extension<Arc<Library>>,
    Path((id, provider, subject_id)): Path<(String, String, String)>,
) -> Result<Json<WatchlistDto>, ApiError> {
    let lock_handle = match library.user_id.as_deref() {
        Some(uid) => Some(state.accounts.sync_lock(uid).await),
        None => None,
    };
    let _guard = match lock_handle.as_ref() {
        Some(m) => Some(m.lock().await),
        None => None,
    };
    let now = now_ms();
    let ik = list_item_key(&provider, &subject_id);
    let mut doc = load_merged_lists_doc(&state, &library).await?;
    let list = doc
        .lists
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or_else(|| ApiError::not_found("List not found"))?;
    list.items.retain(|existing| existing.key() != ik);
    list.deleted_items.insert(ik, now);
    prune_tombstones(&mut list.deleted_items, now);
    list.refresh_cover();
    list.updated_at_ms = now;
    let updated = list.clone();
    doc.revision = now.max(doc.revision + 1);
    persist_lists(&state, &library, &doc).await?;
    Ok(Json(to_watchlist_dto(updated)))
}
