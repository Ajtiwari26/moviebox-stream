pub mod accounts;
pub mod cache;
pub mod ffmpeg;
pub mod firestore;
pub mod host_broker;
pub mod mkv_cues;
pub mod ranking;
pub mod relay;
pub mod reservoir;
pub mod routes;
pub mod security;
pub mod state;
pub mod subtitles;
pub mod sync_store;
pub mod thumbs;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;

pub fn build_app(state: Arc<state::AppState>, static_dist: Option<PathBuf>) -> Router {
    routes::build_router(state, static_dist)
}
