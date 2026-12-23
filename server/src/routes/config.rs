use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::routing::get;
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::config::Config;
use moviebox_tui::providers::models::ProviderKind;

use crate::state::{ApiError, AppState};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/config", get(get_config).post(update_config))
}

#[derive(Serialize)]
struct ConfigResponse {
    config: Config,
    resolved_download_dir: String,
    active_provider_key: String,
}

async fn get_config(State(state): State<Arc<AppState>>) -> Json<ConfigResponse> {
    let config = state.load_config();
    let dl = moviebox_tui::service::resolve_download_dir(
        config.download_dir.as_deref().map(std::path::Path::new),
    );
    let active_provider_key = config.active_provider.cache_key().to_string();
    Json(ConfigResponse {
        config,
        resolved_download_dir: dl.display().to_string(),
        active_provider_key,
    })
}

#[derive(Deserialize)]
struct ConfigPatch {
    active_provider: Option<String>,
    download_dir: Option<String>,
    default_player: Option<String>,
    vlc_path: Option<String>,
    mpv_path: Option<String>,
    iina_path: Option<String>,
    moviebox_enabled: Option<bool>,
    fourkhdhub_enabled: Option<bool>,
    dramachi_enabled: Option<bool>,
    bdix_circleftp_enabled: Option<bool>,
    bdix_dhakaflix_enabled: Option<bool>,
    addons_enabled: Option<bool>,
    tv_enabled: Option<bool>,
}

async fn update_config(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<ConfigPatch>,
) -> Result<Json<ConfigResponse>, ApiError> {
    let mut cfg = state.load_config();
    if let Some(p) = patch.active_provider.and_then(|s| ProviderKind::parse(&s)) {
        cfg.active_provider = p;
    }
    if let Some(d) = patch.download_dir {
        cfg.download_dir = (!d.trim().is_empty()).then_some(d);
    }
    if let Some(dp) = patch.default_player {
        cfg.default_player = (!dp.trim().is_empty()).then_some(dp);
    }
    if let Some(v) = patch.vlc_path {
        cfg.vlc_path = (!v.trim().is_empty()).then_some(v);
    }
    if let Some(v) = patch.mpv_path {
        cfg.mpv_path = (!v.trim().is_empty()).then_some(v);
    }
    if let Some(v) = patch.iina_path {
        cfg.iina_path = (!v.trim().is_empty()).then_some(v);
    }
    if let Some(b) = patch.moviebox_enabled {
        cfg.moviebox_enabled = b;
    }
    if let Some(b) = patch.fourkhdhub_enabled {
        cfg.fourkhdhub_enabled = b;
    }
    if let Some(b) = patch.dramachi_enabled {
        cfg.dramachi_enabled = b;
    }
    if let Some(b) = patch.bdix_circleftp_enabled {
        cfg.bdix_circleftp_enabled = b;
    }
    if let Some(b) = patch.bdix_dhakaflix_enabled {
        cfg.bdix_dhakaflix_enabled = b;
    }
    if let Some(b) = patch.addons_enabled {
        cfg.addons_enabled = b;
    }
    if let Some(b) = patch.tv_enabled {
        cfg.tv_enabled = b;
    }

    state.try_save_config(&cfg)?;
    let dl = moviebox_tui::service::resolve_download_dir(
        cfg.download_dir.as_deref().map(std::path::Path::new),
    );
    {
        let mut dirs = state.media_dirs.write().await;
        if !dirs.contains(&dl) {
            dirs.push(dl.clone());
        }
    }
    let active_provider_key = cfg.active_provider.cache_key().to_string();
    Ok(Json(ConfigResponse {
        config: cfg,
        resolved_download_dir: dl.display().to_string(),
        active_provider_key,
    }))
}
