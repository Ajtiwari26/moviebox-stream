use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::providers::addons::{AddonClient, InstalledAddon};

use crate::routes::catalog::{CatalogCardDto, proxied_poster};
use crate::state::{ApiError, AppState};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/addons", get(list_addons).delete(remove_addon))
        .route("/api/addons/install", post(install_addon))
        .route("/api/addons/toggle", post(toggle_addon))
        .route("/api/addons/catalog", get(addon_catalog))
}

#[derive(Serialize)]
struct InstalledAddonDto {
    #[serde(flatten)]
    addon: InstalledAddon,
    is_core: bool,
}

impl From<InstalledAddon> for InstalledAddonDto {
    fn from(addon: InstalledAddon) -> Self {
        let is_core = addon.is_core();
        Self { addon, is_core }
    }
}

#[derive(Serialize)]
struct AddonsResponse {
    addons: Vec<InstalledAddonDto>,
}

async fn list_addons(State(state): State<Arc<AppState>>) -> Json<AddonsResponse> {
    let mut addons = state.load_addons();
    if !addons.iter().any(|a| a.is_core()) {
        addons.insert(0, InstalledAddon::cinemeta_default());
        state.save_addons(&addons);
    }
    Json(AddonsResponse {
        addons: addons.into_iter().map(InstalledAddonDto::from).collect(),
    })
}

#[derive(Deserialize)]
struct InstallAddonRequest {
    manifest_url: String,
}

async fn install_addon(
    State(state): State<Arc<AppState>>,
    Json(req): Json<InstallAddonRequest>,
) -> Result<Json<Vec<InstalledAddonDto>>, ApiError> {
    let normalized = AddonClient::normalize_manifest_url(&req.manifest_url);
    crate::security::validate_outbound_url(&normalized, state.allow_private_net)
        .await
        .map_err(|e| ApiError::bad_request(format!("Invalid addon manifest URL: {e}")))?;
    let manifest = state
        .service
        .addon_client
        .fetch_manifest(&normalized)
        .await
        .map_err(ApiError::upstream)?;

    let installed = InstalledAddon::from_manifest(normalized.clone(), &manifest);
    let mut list = state.load_addons();
    list.retain(|a| a.manifest_url != normalized);
    list.push(installed);
    state.try_save_addons(&list)?;
    Ok(Json(list.into_iter().map(InstalledAddonDto::from).collect()))
}

#[derive(Deserialize)]
struct ToggleAddonRequest {
    manifest_url: String,
}

async fn toggle_addon(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ToggleAddonRequest>,
) -> Result<Json<Vec<InstalledAddonDto>>, ApiError> {
    let mut list = state.load_addons();
    let Some(item) = list.iter_mut().find(|a| a.manifest_url == req.manifest_url) else {
        return Err(ApiError::not_found("Addon not installed"));
    };
    if !item.is_core() {
        item.enabled = !item.enabled;
    }
    state.try_save_addons(&list)?;
    Ok(Json(list.into_iter().map(InstalledAddonDto::from).collect()))
}

async fn remove_addon(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ToggleAddonRequest>,
) -> Result<Json<Vec<InstalledAddonDto>>, ApiError> {
    let mut list = state.load_addons();
    list.retain(|a| a.is_core() || a.manifest_url != req.manifest_url);
    state.try_save_addons(&list)?;
    Ok(Json(list.into_iter().map(InstalledAddonDto::from).collect()))
}

#[derive(Deserialize)]
struct AddonCatalogQuery {
    manifest_url: Option<String>,
    r#type: Option<String>,
    catalog_id: Option<String>,
}

async fn addon_catalog(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AddonCatalogQuery>,
) -> Result<Json<Vec<CatalogCardDto>>, ApiError> {
    let manifest = q
        .manifest_url
        .unwrap_or_else(|| InstalledAddon::CINEMETA_MANIFEST.to_string());
    crate::security::validate_outbound_url(&manifest, state.allow_private_net)
        .await
        .map_err(|e| ApiError::bad_request(format!("Invalid addon manifest URL: {e}")))?;
    let media_type = q.r#type.unwrap_or_else(|| "movie".to_string());
    let cat_id = q.catalog_id.unwrap_or_else(|| "top".to_string());

    let items = state
        .service
        .fetch_addon_catalog(&manifest, &media_type, &cat_id)
        .await
        .map_err(ApiError::upstream)?;

    let cards = items
        .into_iter()
        .map(|i| CatalogCardDto {
            id: i.id.value,
            provider: "addons".to_string(),
            title: i.title,
            media_type: match i.media_type {
                moviebox_tui::models::MediaType::Series => "series".to_string(),
                moviebox_tui::models::MediaType::Movie => "movie".to_string(),
            },
            year: i.year,
            poster_url: proxied_poster(i.poster_url.as_deref()),
            raw_poster_url: i.poster_url,
            rating: None,
            quality: None,
            progress_pct: None,
            progress_seconds: None,
            duration_seconds: None,
            stream_filename: None,
            season: None,
            episode: None,
        })
        .collect();

    Ok(Json(cards))
}
