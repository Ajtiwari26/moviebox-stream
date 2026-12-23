use std::path::{Path as StdPath, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response, sse::{Event, Sse}};
use axum::routing::{get, post};
use axum::Json;
use serde::Deserialize;
use tokio::process::Command;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use moviebox_tui::download::{download, resolve_media_target, safe_file_stem};
use moviebox_tui::providers::models::{ProviderKind, ResolutionIntent};

use crate::ffmpeg::apply_input_headers;
use crate::relay::should_forward_header;
use crate::state::{ApiError, AppState, DownloadJobHandle, DownloadJobSnapshot, DownloadStatus};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/downloads", get(list_downloads).post(start_download))
        .route("/api/downloads/events", get(downloads_sse))
        .route("/api/downloads/{id}", axum::routing::delete(remove_download))
        .route("/api/downloads/{id}/pause", post(pause_download))
        .route("/api/downloads/{id}/file", get(serve_downloaded_file))
}

async fn list_downloads(State(state): State<Arc<AppState>>) -> Json<Vec<DownloadJobSnapshot>> {
    sync_existing_local_files(&state).await;
    Json(state.downloads.list().await)
}

async fn sync_existing_local_files(state: &AppState) {
    let cfg = state.load_config();
    let base_dir = moviebox_tui::service::resolve_download_dir(
        cfg.download_dir.as_deref().map(std::path::Path::new),
    );
    if !base_dir.exists() {
        return;
    }

    let mut stack = vec![base_dir];
    let mut discovered = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
                && matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mkv" | "webm")
                && let Ok(meta) = entry.metadata().await
                && meta.len() > 0
            {
                discovered.push((path, meta.len()));
            }
        }
    }

    let dismissed = state.downloads.dismissed_paths.read().await.clone();
    let mut jobs = state.downloads.jobs.write().await;
    for (path, size) in discovered {
        let name_lower = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name_lower.ends_with(".part")
            || name_lower.ends_with(".part.mp4")
            || name_lower.ends_with(".part.mkv")
            || name_lower.ends_with(".part.webm")
        {
            continue;
        }
        let path_str = path.display().to_string();
        if dismissed.contains(&path_str) {
            continue;
        }
        let already_tracked = jobs.values().any(|h| {
            h.snapshot
                .lock()
                .map(|s| s.destination_path == path_str)
                .unwrap_or(false)
        });
        if already_tracked {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Offline Video")
            .to_string();
        let id = format!("local_{}", crate::relay::make_relay_key(&path_str));
        let snap = DownloadJobSnapshot {
            id: id.clone(),
            title: stem,
            provider: "local".to_string(),
            subject_id: String::new(),
            season: 0,
            episode: 0,
            quality: "Local".to_string(),
            status: DownloadStatus::Completed,
            downloaded_bytes: size,
            total_bytes: Some(size),
            bytes_per_second: 0.0,
            progress_pct: 100.0,
            destination_path: path_str,
            error: None,
            created_at: 0,
        };
        jobs.insert(
            id,
            Arc::new(DownloadJobHandle {
                snapshot: Mutex::new(snap),
                cancel_flag: Arc::new(AtomicBool::new(false)),
                removed: AtomicBool::new(false),
            }),
        );
    }
}

async fn downloads_sse(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let rx = state.downloads.events_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(snap) => Some(Ok::<Event, std::convert::Infallible>(
            Event::default().json_data(snap).unwrap_or_else(|_| Event::default().data("{}")),
        )),
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(axum::response::sse::KeepAlive::default())
}

#[derive(Deserialize)]
struct StartDownloadRequest {
    release_key: String,
    title: String,
    is_series: Option<bool>,
    season: Option<usize>,
    episode: Option<usize>,
}

async fn start_download(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartDownloadRequest>,
) -> Result<Json<DownloadJobSnapshot>, ApiError> {
    let registered = state
        .release_registry
        .get(&req.release_key)
        .await
        .ok_or_else(|| ApiError::not_found("Release expired or not found; reload streams"))?;

    let rel = registered.release.clone();
    let (source_url, headers) = if rel.provider == ProviderKind::FourKHdHub {
        let client = state
            .service
            .fourk_client
            .as_ref()
            .ok_or_else(|| ApiError::upstream("4KHDHub unavailable"))?;
        let src = client
            .resolve_release(&rel, ResolutionIntent::Download)
            .await
            .map_err(|e| ApiError::upstream(e.user_message()))?;
        (src.url, src.headers)
    } else {
        let m = rel
            .mirrors
            .first()
            .ok_or_else(|| ApiError::upstream("No downloadable mirror available"))?;
        (m.resolver_url.clone(), m.headers.clone())
    };

    let source_lower = source_url.to_ascii_lowercase();
    if source_lower.starts_with("http://") || source_lower.starts_with("https://") {
        crate::security::validate_outbound_url(&source_url, state.allow_private_net)
            .await
            .map_err(|e| ApiError::bad_request(format!("Blocked download URL: {e}")))?;
    } else if !state.allow_private_net {
        return Err(ApiError::bad_request(
            "Non-HTTP download sources are disabled; set MOVIEBOX_ALLOW_PRIVATE_NET=1 to enable",
        ));
    }

    let cfg = state.load_config();
    let base_dir = moviebox_tui::service::resolve_download_dir(
        cfg.download_dir.as_deref().map(std::path::Path::new),
    );
    {
        let mut dirs = state.media_dirs.write().await;
        if !dirs.contains(&base_dir) {
            dirs.push(base_dir.clone());
        }
    }
    let safe_title = safe_file_stem(&req.title);
    let is_series = req.is_series.unwrap_or(registered.season > 0);
    let season = req.season.unwrap_or(registered.season);
    let episode = req.episode.unwrap_or(registered.episode);
    let (target_dir, file_stem) = resolve_media_target(&base_dir, &safe_title, is_series, season, episode);
    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|e| ApiError::internal(format!("Failed creating download folder: {e}")))?;

    let clean_lower = source_url
        .split(['?', '#'])
        .next()
        .unwrap_or(&source_url)
        .to_ascii_lowercase();
    let is_manifest = clean_lower.ends_with(".mpd") || clean_lower.ends_with(".m3u8");
    let ext = if clean_lower.ends_with(".mkv") {
        "mkv"
    } else if clean_lower.ends_with(".webm") {
        "webm"
    } else {
        "mp4"
    };
    let quality_raw = rel
        .quality
        .clone()
        .unwrap_or_else(|| format!("{}p", rel.resolution_u64()));
    let quality_tag = safe_file_stem(&quality_raw);
    let rel_hash = &crate::cache::md5_hex(&format!("{}::{}", req.release_key, source_url))[..6];
    let unique_stem = format!("{file_stem} [{quality_tag}-{rel_hash}]");
    let dest_path: PathBuf = target_dir.join(format!("{unique_stem}.{ext}"));
    let part_path: PathBuf = target_dir.join(format!("{unique_stem}.part.{ext}"));
    let dest_path_str = dest_path.display().to_string();
    state.downloads.dismissed_paths.write().await.remove(&dest_path_str);

    let id = uuid::Uuid::new_v4().simple().to_string()[..10].to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let snapshot = DownloadJobSnapshot {
        id: id.clone(),
        title: unique_stem.clone(),
        provider: rel.provider.cache_key().to_string(),
        subject_id: registered.subject_id.clone(),
        season,
        episode,
        quality: quality_raw,
        status: DownloadStatus::Queued,
        downloaded_bytes: 0,
        total_bytes: rel.size_bytes,
        bytes_per_second: 0.0,
        progress_pct: 0.0,
        destination_path: dest_path_str,
        error: None,
        created_at: now,
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let handle = Arc::new(DownloadJobHandle {
        snapshot: Mutex::new(snapshot.clone()),
        cancel_flag: Arc::clone(&cancel_flag),
        removed: AtomicBool::new(false),
    });

    state.downloads.jobs.write().await.insert(id.clone(), Arc::clone(&handle));
    let _ = state.downloads.events_tx.send(snapshot.clone());

    let dl_coord = Arc::clone(&state.downloads);
    let dl_sem = Arc::clone(&state.download_semaphore);
    let base_http = state.http.clone();

    tokio::spawn(async move {
        if cancel_flag.load(Ordering::Relaxed) || handle.removed.load(Ordering::Relaxed) {
            if !handle.removed.load(Ordering::Relaxed)
                && let Ok(mut snap) = handle.snapshot.lock()
            {
                snap.status = DownloadStatus::Paused;
                let _ = dl_coord.events_tx.send(snap.clone());
            }
            return;
        }
        let Ok(_permit) = dl_sem.acquire_owned().await else {
            return;
        };
        if cancel_flag.load(Ordering::Relaxed) || handle.removed.load(Ordering::Relaxed) {
            if !handle.removed.load(Ordering::Relaxed)
                && let Ok(mut snap) = handle.snapshot.lock()
            {
                snap.status = DownloadStatus::Paused;
                let _ = dl_coord.events_tx.send(snap.clone());
            }
            return;
        }
        if let Ok(mut snap) = handle.snapshot.lock() {
            snap.status = DownloadStatus::Downloading;
            let _ = dl_coord.events_tx.send(snap.clone());
        }

        if is_manifest {
            // DASH/HLS streams are muxed into a temp .part file and atomically renamed on exit 0.
            let mut cmd = Command::new("ffmpeg");
            cmd.kill_on_drop(true);
            cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
            apply_input_headers(&mut cmd, &source_url, &headers);
            cmd.arg("-i").arg(&source_url);
            if ext == "mp4" {
                cmd.args(["-c", "copy", "-bsf:a", "aac_adtstoasc"]);
            } else {
                cmd.args(["-c", "copy"]);
            }
            cmd.arg(&part_path);
            cmd.stdout(Stdio::null()).stderr(Stdio::piped());

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    if !handle.removed.load(Ordering::Relaxed)
                        && let Ok(mut snap) = handle.snapshot.lock()
                    {
                        snap.status = DownloadStatus::Failed;
                        snap.error = Some(e.to_string());
                        let _ = dl_coord.events_tx.send(snap.clone());
                    }
                    return;
                }
            };

            let stderr_buf = Arc::new(Mutex::new(String::new()));
            if let Some(mut stderr) = child.stderr.take() {
                let buf_ref = Arc::clone(&stderr_buf);
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut tmp = [0u8; 4096];
                    while let Ok(n) = stderr.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        if let Ok(mut s) = buf_ref.lock() {
                            s.push_str(&String::from_utf8_lossy(&tmp[..n]));
                            if s.len() > 8192 {
                                let start = s.len() - 4096;
                                let safe = s
                                    .char_indices()
                                    .find(|(i, _)| *i >= start)
                                    .map(|(i, _)| i)
                                    .unwrap_or(0);
                                *s = s[safe..].to_string();
                            }
                        }
                    }
                });
            }

            let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
            let wait_res = loop {
                tokio::select! {
                    res = child.wait() => break res,
                    _ = interval.tick() => {
                        if cancel_flag.load(Ordering::Relaxed) || handle.removed.load(Ordering::Relaxed) {
                            let _ = child.start_kill();
                            let _ = child.wait().await;
                            let _ = tokio::fs::remove_file(&part_path).await;
                            if !handle.removed.load(Ordering::Relaxed)
                                && let Ok(mut snap) = handle.snapshot.lock()
                            {
                                snap.status = DownloadStatus::Paused;
                                snap.bytes_per_second = 0.0;
                                let _ = dl_coord.events_tx.send(snap.clone());
                            }
                            return;
                        }
                        if let Ok(meta) = tokio::fs::metadata(&part_path).await
                            && !handle.removed.load(Ordering::Relaxed)
                            && let Ok(mut snap) = handle.snapshot.lock()
                        {
                            snap.downloaded_bytes = meta.len();
                            let _ = dl_coord.events_tx.send(snap.clone());
                        }
                    }
                }
            };

            if handle.removed.load(Ordering::Relaxed) {
                let _ = tokio::fs::remove_file(&part_path).await;
                return;
            }

            match wait_res {
                Ok(status) if status.success() => {
                    if let Err(e) = tokio::fs::rename(&part_path, &dest_path).await {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        if let Ok(mut snap) = handle.snapshot.lock() {
                            snap.status = DownloadStatus::Failed;
                            snap.error = Some(format!("Failed finalizing download: {e}"));
                            let _ = dl_coord.events_tx.send(snap.clone());
                        }
                        return;
                    }
                    let size = tokio::fs::metadata(&dest_path).await.map(|m| m.len()).unwrap_or(0);
                    if let Ok(mut snap) = handle.snapshot.lock() {
                        snap.status = DownloadStatus::Completed;
                        snap.downloaded_bytes = size;
                        snap.total_bytes = Some(size);
                        snap.bytes_per_second = 0.0;
                        snap.progress_pct = 100.0;
                        let _ = dl_coord.events_tx.send(snap.clone());
                    }
                }
                Ok(_) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    let msg = stderr_buf
                        .lock()
                        .map(|s| s.trim().to_string())
                        .unwrap_or_default();
                    if let Ok(mut snap) = handle.snapshot.lock() {
                        snap.status = DownloadStatus::Failed;
                        snap.bytes_per_second = 0.0;
                        snap.error = Some(if msg.is_empty() {
                            "ffmpeg exited unsuccessfully".to_string()
                        } else {
                            msg
                        });
                        let _ = dl_coord.events_tx.send(snap.clone());
                    }
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    if let Ok(mut snap) = handle.snapshot.lock() {
                        snap.status = DownloadStatus::Failed;
                        snap.bytes_per_second = 0.0;
                        snap.error = Some(e.to_string());
                        let _ = dl_coord.events_tx.send(snap.clone());
                    }
                }
            }
            return;
        }

        // Build per-job client honoring mirror headers for direct files without leaking globally.
        let mut hdr_map = reqwest::header::HeaderMap::new();
        for (k, v) in &headers {
            if should_forward_header(true, k)
                && let Ok(hn) = reqwest::header::HeaderName::from_bytes(k.as_bytes())
                && let Ok(hv) = reqwest::header::HeaderValue::from_str(v)
            {
                hdr_map.insert(hn, hv);
            }
        }
        let dl_client = moviebox_tui::net::http_client_builder()
            .default_headers(hdr_map)
            .build()
            .unwrap_or(base_http);

        let coord_for_cb = Arc::clone(&dl_coord);
        let handle_for_cb = Arc::clone(&handle);
        let res = download(&dl_client, &source_url, &dest_path, cancel_flag, |prog| {
            if handle_for_cb.removed.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut snap) = handle_for_cb.snapshot.lock() {
                snap.downloaded_bytes = prog.downloaded;
                snap.total_bytes = prog.total.or(snap.total_bytes);
                snap.bytes_per_second = prog.bytes_per_second;
                snap.progress_pct = snap
                    .total_bytes
                    .filter(|&t| t > 0)
                    .map(|t| ((prog.downloaded as f64 / t as f64) * 100.0).clamp(0.0, 100.0))
                    .unwrap_or(0.0);
                let _ = coord_for_cb.events_tx.send(snap.clone());
            }
        })
        .await;

        if handle.removed.load(Ordering::Relaxed) {
            cleanup_part_files(&dest_path).await;
            return;
        }

        if let Ok(mut snap) = handle.snapshot.lock() {
            match res {
                Ok(moviebox_tui::download::DownloadOutcome::Completed { bytes }) => {
                    snap.status = DownloadStatus::Completed;
                    snap.downloaded_bytes = bytes;
                    snap.total_bytes = Some(bytes);
                    snap.bytes_per_second = 0.0;
                    snap.progress_pct = 100.0;
                }
                Ok(moviebox_tui::download::DownloadOutcome::Paused { bytes }) => {
                    snap.status = DownloadStatus::Paused;
                    snap.downloaded_bytes = bytes;
                    snap.bytes_per_second = 0.0;
                }
                Err(err) => {
                    snap.status = DownloadStatus::Failed;
                    snap.bytes_per_second = 0.0;
                    snap.error = Some(err.user_message());
                }
            }
            let _ = dl_coord.events_tx.send(snap.clone());
        }
    });

    Ok(Json(snapshot))
}

async fn cleanup_part_files(dest_path: &StdPath) {
    let ext = dest_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");
    if let (Some(parent), Some(stem)) = (dest_path.parent(), dest_path.file_stem()) {
        let ffmpeg_part = parent.join(format!("{}.part.{ext}", stem.to_string_lossy()));
        let _ = tokio::fs::remove_file(ffmpeg_part).await;
    }
    let sidecar_part = PathBuf::from(format!("{}.part", dest_path.display()));
    let _ = tokio::fs::remove_file(sidecar_part).await;
}

async fn pause_download(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let jobs = state.downloads.jobs.read().await;
    let handle = jobs
        .get(&id)
        .ok_or_else(|| ApiError::not_found("Download job not found"))?;
    handle.cancel_flag.store(true, Ordering::Relaxed);
    if let Ok(mut snap) = handle.snapshot.lock()
        && matches!(snap.status, DownloadStatus::Queued)
    {
        snap.status = DownloadStatus::Paused;
        snap.bytes_per_second = 0.0;
        let _ = state.downloads.events_tx.send(snap.clone());
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_download(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if let Some(handle) = state.downloads.jobs.write().await.remove(&id) {
        handle.removed.store(true, Ordering::Relaxed);
        handle.cancel_flag.store(true, Ordering::Relaxed);
        let dest_str = handle
            .snapshot
            .lock()
            .ok()
            .map(|snap| snap.destination_path.clone());
        if let Some(path_str) = dest_str {
            let dest = PathBuf::from(&path_str);
            state
                .downloads
                .dismissed_paths
                .write()
                .await
                .insert(path_str);
            tokio::spawn(async move {
                cleanup_part_files(&dest).await;
            });
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn is_path_within_allowed_roots(state: &AppState, candidate: &StdPath) -> bool {
    let Ok(canon_candidate) = tokio::fs::canonicalize(candidate).await else {
        return false;
    };
    let mut roots = state.media_dirs.read().await.clone();
    let cfg = state.load_config();
    let configured = moviebox_tui::service::resolve_download_dir(
        cfg.download_dir.as_deref().map(std::path::Path::new),
    );
    roots.push(configured);
    for root in roots {
        if let Ok(canon_root) = tokio::fs::canonicalize(&root).await
            && canon_candidate.starts_with(&canon_root)
        {
            return true;
        }
    }
    false
}

async fn serve_downloaded_file(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Result<Response, ApiError> {
    let file_path = {
        let jobs = state.downloads.jobs.read().await;
        let handle = jobs
            .get(&id)
            .ok_or_else(|| ApiError::not_found("Downloaded file not found"))?;
        let snap = handle
            .snapshot
            .lock()
            .map_err(|_| ApiError::internal("Download state lock failed"))?;
        PathBuf::from(&snap.destination_path)
    };

    if !file_path.exists() {
        return Err(ApiError::not_found("Local media file does not exist yet"));
    }
    if !is_path_within_allowed_roots(&state, &file_path).await {
        return Err(ApiError::forbidden(
            "Download file path is outside allowed media directories",
        ));
    }

    let svc = ServeFile::new(file_path);
    svc.oneshot(req)
        .await
        .map(IntoResponse::into_response)
        .map_err(|e| ApiError::internal(format!("File serve failed: {e}")))
}
