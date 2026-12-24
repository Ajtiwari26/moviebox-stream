pub mod addons;
pub mod catalog;
pub mod config;
pub mod downloads;
pub mod favorites;
pub mod history;
pub mod playback;
pub mod sync;
pub mod tv;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tower::ServiceExt;
use tower_http::services::ServeDir;

use crate::state::AppState;

pub fn build_router(state: Arc<AppState>, static_dist: Option<PathBuf>) -> Router {
    let mut app = Router::new()
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .merge(crate::security::auth_routes())
        .merge(catalog::routes())
        .merge(playback::routes())
        .merge(history::routes())
        .merge(favorites::routes())
        .merge(sync::routes())
        .merge(tv::routes())
        .merge(addons::routes())
        .merge(config::routes())
        .merge(downloads::routes())
        .merge(crate::relay::routes())
        .merge(crate::subtitles::routes())
        .merge(crate::thumbs::routes());

    if let Some(dist_dir) = static_dist
        && dist_dir.exists()
    {
        let index_html = dist_dir.join("index.html");
        app = app.fallback(move |req: Request<Body>| {
            let dist = dist_dir.clone();
            let index = index_html.clone();
            async move { serve_static_or_spa(req, dist, index).await }
        });
    }

    app.layer(axum::middleware::from_fn_with_state(
        Arc::clone(&state),
        crate::security::api_auth_middleware,
    ))
    .layer(crate::security::allowed_cors_layer())
    .with_state(state)
}

async fn serve_static_or_spa(
    req: Request<Body>,
    dist_dir: PathBuf,
    index_html: PathBuf,
) -> Response {
    let path = req.uri().path().to_string();
    if path.starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    let rel = path.trim_start_matches('/');
    let has_traversal = rel.contains("..")
        || rel.contains('\\')
        || std::path::Path::new(rel).components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
    let candidate = dist_dir.join(rel);
    if !rel.is_empty() && !has_traversal && candidate.is_file() {
        let Ok(res) = ServeDir::new(&dist_dir).oneshot(req).await;
        return res.into_response();
    }

    match tokio::fs::read(&index_html).await {
        Ok(bytes) => {
            let mut resp = Response::new(Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            resp
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}
