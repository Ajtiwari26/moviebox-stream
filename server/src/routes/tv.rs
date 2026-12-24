use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::routing::{get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::providers::tv::M3UParser;

use crate::relay::make_relay_key;
use crate::routes::catalog::proxied_poster;
use crate::state::{ApiError, AppState, TvChannelEntry};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/tv/playlists", get(list_playlists).post(add_playlist).delete(remove_playlist))
        .route("/api/tv/channels", get(list_channels))
        .route("/api/tv/epg", post(fetch_channel_stream))
}

pub(crate) async fn validate_playlist_source(
    raw: &str,
    allow_private_net: bool,
) -> Result<(), ApiError> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        crate::security::validate_outbound_url(raw, allow_private_net)
            .await
            .map(|_| ())
            .map_err(|e| ApiError::bad_request(format!("Blocked playlist URL: {e}")))
    } else if raw.contains("://") {
        Err(ApiError::bad_request(
            "Only http:// and https:// playlist URLs are allowed",
        ))
    } else if allow_private_net {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "Local playlist file paths are disabled; set MOVIEBOX_ALLOW_PRIVATE_NET=1 to enable",
        ))
    }
}

#[derive(Serialize)]
struct TvChannelDto {
    id: String,
    name: String,
    logo: Option<String>,
    group: String,
    tv_relay_key: String,
    playlist: String,
}

async fn list_playlists(State(state): State<Arc<AppState>>) -> Json<Vec<String>> {
    Json(state.load_tv_playlists())
}

#[derive(Deserialize)]
struct PlaylistPayload {
    url: String,
}

async fn add_playlist(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PlaylistPayload>,
) -> Result<Json<Vec<String>>, ApiError> {
    let trimmed = req.url.trim().to_string();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("Playlist URL or file path cannot be empty"));
    }
    validate_playlist_source(&trimmed, state.allow_private_net).await?;

    let parser = M3UParser::new();
    let parsed = parser
        .fetch_playlist(&trimmed)
        .await
        .map_err(|e| ApiError::upstream(format!("Failed parsing playlist: {e}")))?;
    if parsed.is_empty() {
        return Err(ApiError::bad_request("Playlist contained zero playable channels"));
    }

    let mut list = state.load_tv_playlists();
    if !list.iter().any(|p| p == &trimmed) {
        list.push(trimmed);
        state.try_save_tv_playlists(&list)?;
    }
    Ok(Json(list))
}

async fn remove_playlist(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PlaylistPayload>,
) -> Result<Json<Vec<String>>, ApiError> {
    let trimmed = req.url.trim();
    let mut list = state.load_tv_playlists();
    list.retain(|p| p != trimmed);
    state.try_save_tv_playlists(&list)?;
    Ok(Json(list))
}

#[derive(Serialize)]
struct ChannelsResponse {
    playlists: Vec<String>,
    groups: Vec<String>,
    channels: Vec<TvChannelDto>,
    warnings: Vec<String>,
}

async fn list_channels(
    State(state): State<Arc<AppState>>,
    axum::Extension(library): axum::Extension<Arc<crate::state::Library>>,
) -> Json<ChannelsResponse> {
    let playlists = state.load_tv_playlists();
    let parser = M3UParser::new();
    let mut all_channels = Vec::new();
    let mut groups_set = HashSet::new();
    let mut warnings = Vec::new();
    let mut registered_entries = Vec::new();

    for pl in &playlists {
        if let Err(err) = validate_playlist_source(pl, state.allow_private_net).await {
            warnings.push(format!("{pl}: {}", err.message));
            continue;
        }
        match parser.fetch_playlist(pl).await {
            Ok(list) => {
                for ch in list {
                    let group = if ch.group.trim().is_empty() {
                        "General".to_string()
                    } else {
                        ch.group.clone()
                    };
                    groups_set.insert(group.clone());

                    let tv_relay_key = make_relay_key(&format!("tv::{}", ch.stream_url));
                    registered_entries.push((
                        tv_relay_key.clone(),
                        TvChannelEntry {
                            url: ch.stream_url.clone(),
                            headers: vec![(
                                "User-Agent".to_string(),
                                moviebox_tui::net::DEFAULT_BROWSER_USER_AGENT.to_string(),
                            )],
                            max_height: None,
                        },
                    ));

                    all_channels.push(TvChannelDto {
                        id: ch.id,
                        name: ch.name,
                        logo: proxied_poster((!ch.logo.is_empty()).then_some(ch.logo.as_str())),
                        group,
                        tv_relay_key,
                        playlist: if library.viewer { String::new() } else { pl.clone() },
                    });
                }
            }
            Err(err) => warnings.push(format!("{pl}: {err}")),
        }
    }

    if !registered_entries.is_empty() {
        let mut map = state.tv_channels.write().await;
        for (key, entry) in registered_entries {
            map.insert(key, entry);
        }
    }

    let mut groups: Vec<String> = groups_set.into_iter().collect();
    groups.sort();

    Json(ChannelsResponse {
        playlists: if library.viewer { Vec::new() } else { playlists },
        groups,
        channels: all_channels,
        warnings: if library.viewer { Vec::new() } else { warnings },
    })
}

#[derive(Deserialize)]
struct TvRelayQuery {
    tv_relay_key: String,
}

async fn fetch_channel_stream(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TvRelayQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if state.tv_channels.read().await.contains_key(&req.tv_relay_key)
        || state.relay_registry.get(&req.tv_relay_key).await.is_some()
    {
        return Ok(Json(serde_json::json!({
            "tv_relay_key": req.tv_relay_key,
        })));
    }
    Err(ApiError::not_found("Channel key not registered"))
}
