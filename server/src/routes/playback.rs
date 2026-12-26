use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::Json;
use serde::{Deserialize, Serialize};

use moviebox_tui::history::WatchHistoryItem;
use moviebox_tui::providers::models::{ProviderKind, ResolutionIntent};

use crate::ffmpeg::{
    active_generation, active_hls_dir, create_or_restart_session, effective_source_tier_opt,
    hls_gen_dir, is_transcode_container, kill_session, master_url_for, needs_ffmpeg_hls,
    probe_media, seek_session, session_generated_until_secs,
};
use crate::relay::{extract_host_authority, make_relay_key, to_relay_url};
use crate::routes::catalog::{StreamOptionDto, SubtitleOptionDto, load_streams_cached, parse_provider};
use crate::state::{ApiError, AppState, Library, SubtitleEntry};
use crate::thumbs::{ThumbJobSpec, register_thumb_source, start_progressive_thumb_job};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/play/prepare", post(prepare_play))
        .route("/api/play/prewarm", post(prewarm_play))
        .route("/api/internal/metrics", get(internal_metrics))
        .route("/api/skip-segments", get(get_skip_segments))
        .route("/api/player/{sid}/status", get(player_status))
        .route("/api/player/{sid}/seek", post(seek_player))
        .route("/api/player/{sid}", delete(stop_player))
        .route("/api/player/{sid}/{gen_seg}/{file}", get(serve_hls_file_gen))
        .route("/api/player/{sid}/{file}", get(serve_hls_file))
}

#[derive(Debug, Deserialize)]
struct PrewarmItem {
    provider: String,
    subject_id: String,
    season: Option<usize>,
    episode: Option<usize>,
    is_series: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct PrewarmRequest {
    items: Vec<PrewarmItem>,
}

static PREWARM_SEM: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();

fn prewarm_semaphore() -> Arc<tokio::sync::Semaphore> {
    Arc::clone(PREWARM_SEM.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))))
}

async fn prewarm_play(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PrewarmRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let items: Vec<PrewarmItem> = req.items.into_iter().take(2).collect();
    let queued = items.len();
    for item in items {
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let Ok(_permit) = prewarm_semaphore().try_acquire_owned() else {
                return;
            };
            let provider = parse_provider(&item.provider);
            let season = item.season.unwrap_or(0);
            let episode = item.episode.unwrap_or(0);
            let is_series = item.is_series.or_else(|| (season > 0 || episode > 0).then_some(true));
            let Ok(loaded) = load_streams_cached(
                &st,
                provider,
                &item.subject_id,
                season,
                episode,
                &[],
                is_series,
            )
            .await
            else {
                return;
            };
            if provider == ProviderKind::FourKHdHub {
                let Some(client) = st.service.fourk_client.as_ref() else {
                    return;
                };
                let broker = crate::host_broker::HostBroker::global();
                let mut best: Option<(i32, crate::state::RegisteredRelease)> = None;
                for s in loaded.streams.iter().take(8) {
                    if let Some(reg) = st.release_registry.get(&s.release_key).await {
                        let sc = crate::ranking::score_release(
                            &reg.release,
                            None,
                            None,
                            None,
                            crate::ranking::QualityPref::Auto,
                            broker,
                        );
                        if best.as_ref().is_none_or(|(b, _)| sc > *b) {
                            best = Some((sc, reg));
                        }
                    }
                }
                if let Some((_, reg)) = best {
                    let ck = fourk_resolve_cache_key(&reg.release);
                    if st.cache.get_json::<CachedFourKResolve>(&ck).await.is_some() {
                        return;
                    }
                    // Skip pre-resolving PixelDrain releases that compete with active playback.
                    let hk = crate::ranking::host_key_for_release(&reg.release, None);
                    if hk.is_pixeldrain() && broker.stats(&hk).active_count > 0 {
                        return;
                    }
                    if let Ok(resolved) = client
                        .resolve_release(&reg.release, ResolutionIntent::Playback)
                        .await
                    {
                        st.cache
                            .set_json(
                                &ck,
                                &CachedFourKResolve {
                                    ok: true,
                                    url: Some(resolved.url),
                                    headers: resolved.headers,
                                    source_label: resolved.source_label,
                                    max_height: resolved.max_height,
                                    error: None,
                                    failure_kind: None,
                                },
                                FOURK_POSITIVE_CACHE_TTL_SECS,
                            )
                            .await;
                    }
                }
            } else if let Some(first) = loaded.streams.first()
                && let Some(reg) = st.release_registry.get(&first.release_key).await
                && let Some(mirror) = reg.release.mirrors.first()
            {
                let url = mirror.resolver_url.as_str();
                if crate::relay::is_manifest_stream_url(url)
                    && crate::security::validate_outbound_url(url, st.allow_private_net)
                        .await
                        .is_ok()
                {
                    let mk = format!("manifest:{}", crate::cache::md5_hex(url));
                    if st.cache.get_json::<serde_json::Value>(&mk).await.is_none() {
                        let hk = crate::host_broker::HostKey::from_url(url);
                        let norm_hdrs = crate::relay::normalize_stream_headers(
                            reg.release.provider == ProviderKind::MovieBox,
                            url,
                            &mirror.headers,
                        );
                        if let Ok(_lease) = crate::host_broker::HostBroker::global()
                            .acquire(
                                &hk,
                                crate::host_broker::FetchPriority::Prewarm,
                                std::time::Duration::from_secs(3),
                            )
                            .await
                        {
                            let mut req = st.http.get(url);
                            for (k, v) in &norm_hdrs {
                                req = req.header(k.as_str(), v.as_str());
                            }
                            if let Ok(resp) = req.send().await
                                && resp.status().is_success()
                            {
                                let final_url = resp.url().to_string();
                                let ct = resp
                                    .headers()
                                    .get(header::CONTENT_TYPE)
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("application/dash+xml")
                                    .to_string();
                                if let Ok(text) = resp.text().await
                                    && text.len() <= 2 * 1024 * 1024
                                    && !text.to_ascii_lowercase().contains("type=\"dynamic\"")
                                {
                                    st.cache
                                        .set_json(
                                            &mk,
                                            &serde_json::json!({
                                                "ct": ct,
                                                "final_url": final_url,
                                                "raw_text": text,
                                            }),
                                            600,
                                        )
                                        .await;
                                }
                            }
                        }
                    }
                }
            }
        });
    }
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "queued": queued })),
    )
}

async fn internal_metrics(
    axum::Extension(library): axum::Extension<Arc<Library>>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if library.viewer {
        return Err(ApiError::forbidden("Administrator access required"));
    }
    let active_transcodes = state.transcodes.read().await.len();
    Ok(Json(serde_json::json!({
        "uptime_secs": state.started_at.elapsed().as_secs(),
        "active_transcodes": active_transcodes,
        "hosts": crate::host_broker::HostBroker::global().all_stats(),
        "reservoir": crate::reservoir::runtime_stats(),
    })))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkipSegmentDto {
    pub kind: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub source: String,
}

#[derive(Deserialize)]
struct SkipSegmentsQuery {
    title: Option<String>,
    subject_id: Option<String>,
    imdb_id: Option<String>,
    season: Option<usize>,
    episode: Option<usize>,
    is_movie: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SkipSegmentsResponse {
    imdb_id: Option<String>,
    segments: Vec<SkipSegmentDto>,
}

fn chapters_to_skip_segments(probe: Option<&crate::ffmpeg::ProbeInfo>) -> Vec<SkipSegmentDto> {
    let Some(info) = probe else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ch in &info.chapters {
        let lower = ch.title.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        let kind = if lower.contains("post-credit")
            || lower.contains("post credit")
            || lower.contains("after credit")
        {
            Some("post_credits")
        } else if lower.contains("recap") || lower.contains("previously") {
            Some("recap")
        } else if lower.contains("intro")
            || lower.contains("opening")
            || lower == "op"
            || lower.starts_with("op ")
        {
            Some("intro")
        } else if lower.contains("outro")
            || lower.contains("end credit")
            || lower.contains("credits")
            || lower.contains("ending")
            || lower == "ed"
            || lower.starts_with("ed ")
        {
            Some("outro")
        } else {
            None
        };
        if let Some(kind) = kind {
            out.push(SkipSegmentDto {
                kind: kind.to_string(),
                start_secs: ch.start_secs,
                end_secs: ch.end_secs,
                source: "chapters".to_string(),
            });
        }
    }
    out
}

async fn resolve_imdb_id(
    state: &AppState,
    title: &str,
    is_movie: bool,
) -> Option<String> {
    let clean = title.trim();
    if clean.is_empty() {
        return None;
    }
    let kind = if is_movie { "movie" } else { "series" };
    let ck = format!(
        "imdb_lookup:{kind}:{}",
        crate::cache::md5_hex(&clean.to_ascii_lowercase())
    );
    if let Some(cached) = state.cache.get_json::<Option<String>>(&ck).await {
        return cached;
    }
    let encoded: String = percent_encoding::utf8_percent_encode(
        clean,
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    let url = format!("https://v3-cinemeta.strem.io/catalog/{kind}/top/search={encoded}.json");
    let resp = tokio::time::timeout(
        std::time::Duration::from_millis(2500),
        state.http.get(&url).send(),
    )
    .await
    .ok()?
    .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    let target_norm = clean.to_ascii_lowercase();
    let metas = body.get("metas")?.as_array()?;
    let picked = metas
        .iter()
        .find(|m| {
            m.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(&target_norm))
        })
        .or_else(|| metas.first())?;
    let id = picked
        .get("imdb_id")
        .or_else(|| picked.get("id"))
        .and_then(|v| v.as_str())
        .filter(|s| s.starts_with("tt") && s.len() >= 6)
        .map(str::to_string);
    let ttl = if id.is_some() { 604_800 } else { 86_400 };
    state.cache.set_json(&ck, &id, ttl).await;
    id
}

async fn get_skip_segments(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SkipSegmentsQuery>,
) -> Json<SkipSegmentsResponse> {
    let is_movie = q
        .is_movie
        .unwrap_or_else(|| q.season.unwrap_or(0) == 0 && q.episode.unwrap_or(0) == 0);
    let season = q.season.unwrap_or(0);
    let episode = q.episode.unwrap_or(0);

    let imdb_id = if let Some(raw) = q
        .imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("tt"))
    {
        Some(raw.to_string())
    } else if let Some(sub) = q
        .subject_id
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("tt") && s.chars().skip(2).all(|c| c.is_ascii_digit()))
    {
        Some(sub.to_string())
    } else if let Some(title) = q.title.as_deref() {
        resolve_imdb_id(&state, title, is_movie).await
    } else {
        None
    };

    let Some(imdb_id) = imdb_id else {
        return Json(SkipSegmentsResponse {
            imdb_id: None,
            segments: Vec::new(),
        });
    };

    let ck = if is_movie {
        format!("introdb:movie:{imdb_id}")
    } else {
        format!("introdb:tv:{imdb_id}:{season}:{episode}")
    };
    if let Some(cached) = state.cache.get_json::<SkipSegmentsResponse>(&ck).await {
        return Json(cached);
    }

    let url = if is_movie {
        format!("https://api.introdb.app/segments?imdb_id={imdb_id}&is_movie=true")
    } else {
        format!("https://api.introdb.app/segments?imdb_id={imdb_id}&season={season}&episode={episode}")
    };

    let mut segments = Vec::new();
    let fetch = tokio::time::timeout(
        std::time::Duration::from_millis(2500),
        state.http.get(&url).send(),
    )
    .await;

    if let Ok(Ok(resp)) = fetch
        && resp.status().is_success()
        && let Ok(json) = resp.json::<serde_json::Value>().await
    {
        for kind in ["recap", "intro", "outro", "post_credits"] {
            let Some(seg) = json.get(kind).filter(|v| v.is_object()) else {
                continue;
            };
            let start = seg.get("start_sec").and_then(|v| v.as_f64());
            let end = seg.get("end_sec").and_then(|v| v.as_f64());
            if let (Some(s), Some(e)) = (start, end)
                && s.is_finite()
                && e.is_finite()
                && e > s + 3.0
            {
                segments.push(SkipSegmentDto {
                    kind: kind.to_string(),
                    start_secs: s,
                    end_secs: e,
                    source: "introdb".to_string(),
                });
            }
        }
    }

    let result = SkipSegmentsResponse {
        imdb_id: Some(imdb_id),
        segments,
    };
    let ttl = if result.segments.is_empty() { 86_400 } else { 604_800 };
    state.cache.set_json(&ck, &result, ttl).await;
    Json(result)
}

#[derive(Deserialize)]
pub struct PreparePlayRequest {
    pub release_key: Option<String>,
    pub fallback_release_keys: Option<Vec<String>>,
    pub tv_relay_key: Option<String>,
    pub download_id: Option<String>,
    pub provider: Option<String>,
    pub subject_id: Option<String>,
    pub title: Option<String>,
    pub cover_url: Option<String>,
    pub is_series: Option<bool>,
    pub release_year: Option<String>,
    pub season: Option<usize>,
    pub episode: Option<usize>,
    pub duration_hint_secs: Option<f64>,
    #[serde(alias = "resume_seconds")]
    pub start_secs: Option<f64>,
    pub preferred_stream_filename: Option<String>,
    #[serde(default)]
    pub quality_mode: Option<String>,
}

#[derive(Serialize)]
pub struct AudioTrackDto {
    pub index: usize,
    pub language: String,
    pub title: String,
    pub codec: String,
}

#[derive(Serialize)]
pub struct PreparePlayResponse {
    pub session_id: String,
    pub mode: &'static str,
    pub play_url: String,
    pub duration_secs: Option<f64>,
    pub is_preview_sample: bool,
    pub start_offset_secs: f64,
    pub resume_position_secs: Option<f64>,
    pub generation: Option<u64>,
    pub processing_mode: Option<&'static str>,
    pub source_height: Option<u32>,
    pub hls_heights: Vec<u32>,
    pub quality_mode: &'static str,
    pub audio_tracks: Vec<AudioTrackDto>,
    pub embedded_subtitles: Vec<SubtitleOptionDto>,
    pub skip_segments: Vec<SkipSegmentDto>,
    pub thumb_job_id: Option<String>,
    pub thumbnails_vtt_url: Option<String>,
    pub source_label: String,
    pub active_release_key: Option<String>,
    pub fallback_notice: Option<String>,
}

struct ResolvedPlayTarget {
    source_url: String,
    headers: Vec<(String, String)>,
    max_height: Option<u64>,
    stream_filename: Option<String>,
    seed_meta: Option<(String, String, String)>,
    source_label: String,
    active_release_key: Option<String>,
    fallback_notice: Option<String>,
    is_local_file: bool,
    init_timeout: std::time::Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum CacheFailureKind {
    Terminal,
    TransientHost,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedFourKResolve {
    ok: bool,
    url: Option<String>,
    headers: Vec<(String, String)>,
    source_label: String,
    max_height: Option<u64>,
    error: Option<String>,
    #[serde(default)]
    failure_kind: Option<CacheFailureKind>,
}

const FOURK_POSITIVE_CACHE_TTL_SECS: u64 = 1800;
const FOURK_TERMINAL_NEGATIVE_TTL_SECS: u64 = 1800;
const FOURK_TRANSIENT_NEGATIVE_TTL_SECS: u64 = 20;
const FOURK_HEDGE_DELAY_MS: u64 = 250;
const FOURK_HEDGE_WIDTH: usize = 4;

fn fourk_resolve_cache_key(rel: &moviebox_tui::models::Release) -> String {
    let first_mirror = rel
        .mirrors
        .first()
        .map(|m| m.resolver_url.as_str())
        .unwrap_or("");
    format!(
        "4k_resolve:{}",
        crate::cache::md5_hex(&format!("{}|{first_mirror}", rel.filename))
    )
}

// Use a source close to the top output rendition. Decoding a 4K remux to
// produce 720p is expensive on both the origin connection and the encoder.
fn source_rank(s: &StreamOptionDto) -> (bool, u8, u64, bool, u64) {
    let label = s.quality.to_ascii_lowercase();
    let height = if label.contains("4k") || label.contains("uhd") {
        2160
    } else {
        label.split(|c: char| !c.is_ascii_digit())
            .filter_map(|n| n.parse::<u64>().ok()).find(|n| *n >= 144).unwrap_or(0)
    };
    let tier = match height {
        720..=1080 => 0,
        1..720 => 1,
        0 => 2,
        _ => 3,
    };
    let codec = format!("{} {}", s.codec.as_deref().unwrap_or(""), s.filename).to_ascii_lowercase();
    let avc = ["h.264", "h264", "x264", "avc"].iter().any(|c| codec.contains(c));
    (s.is_preview_sample, tier, height.abs_diff(720), !avc, s.size_bytes.unwrap_or(u64::MAX))
}

async fn prepare_play(
    axum::Extension(library): axum::Extension<Arc<Library>>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<PreparePlayRequest>,
) -> Result<Json<PreparePlayResponse>, ApiError> {
    let prepare_started = std::time::Instant::now();
    if library.viewer && req.download_id.is_some() {
        return Err(ApiError::forbidden("Downloads require administrator access"));
    }
    if let Some(target) = resolve_direct_non_release_target(&state, &req).await? {
        return prepare_from_target(&state, &library, &req, target).await.map(Json);
    }

    let (primary_key, discovered_keys) = if let Some(key) = req
        .release_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(reg) = state.release_registry.get(key).await {
            let caller_sent_ep = req.season.is_some() || req.episode.is_some();
            let req_season = req.season.unwrap_or(reg.season);
            let req_ep = req.episode.unwrap_or(reg.episode);
            let is_movie = reg.season == 0 && req_season == 0;
            if caller_sent_ep && !is_movie && (reg.season != req_season || reg.episode != req_ep) {
                return Err(ApiError::bad_request(format!(
                    "Release key does not match requested S{req_season:02}E{req_ep:02}"
                )));
            }
        }
        (key.to_string(), Vec::new())
    } else if let (Some(provider_str), Some(subject_id)) = (
        req.provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        req.subject_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        let provider = parse_provider(provider_str);
        let season = req.season.unwrap_or(0);
        let episode = req.episode.unwrap_or(0);
        let is_series = req
            .is_series
            .or_else(|| (season > 0 || episode > 0).then_some(true));
        let preferred_filename = req.preferred_stream_filename.clone().or_else(|| {
            library.history.lock().ok().and_then(|h| {
                h.get_item(
                    provider.cache_key(),
                    subject_id,
                    season,
                    episode,
                    req.title.as_deref(),
                )
                .and_then(|item| item.stream_filename.clone())
            })
        });

        let loaded = load_streams_cached(
            &state,
            provider,
            subject_id,
            season,
            episode,
            &[],
            is_series,
        )
        .await?;
        if loaded.streams.is_empty() {
            return Err(ApiError::not_found(
                "No playable streams found for requested title",
            ));
        }

        let mut loaded = loaded;
        loaded.streams.retain(|s| !s.is_preview_sample);
        if loaded.streams.is_empty() {
            return Err(ApiError::not_found(
                loaded
                    .warning
                    .unwrap_or_else(|| "Full stream is not available from this source yet. Try switching to 4KHDHub.".to_string()),
            ));
        }
        loaded.streams.sort_by_key(source_rank);
        let chosen_idx = preferred_filename.as_deref()
            .filter(|name| !name.is_empty())
            .and_then(|name| loaded.streams.iter().position(|s| {
                !s.is_preview_sample && s.filename.eq_ignore_ascii_case(name)
            }))
            .unwrap_or(0);
        let primary = loaded.streams[chosen_idx].release_key.clone();
        let extras = loaded
            .streams
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != chosen_idx)
            .map(|(_, s)| s.release_key.clone())
            .collect();
        (primary, extras)
    } else {
        return Err(ApiError::bad_request(
            "Missing release_key, tv_relay_key, download_id, or provider/subject_id",
        ));
    };

    let mut candidate_keys = vec![primary_key.clone()];
    if let Some(extras) = &req.fallback_release_keys {
        for k in extras {
            if !candidate_keys.contains(k) {
                candidate_keys.push(k.clone());
            }
        }
    }
    for k in discovered_keys {
        if !candidate_keys.contains(&k) {
            candidate_keys.push(k);
        }
    }

    // Also include sibling registered releases for the same episode and provider,
    // ordered by closest resolution <= primary (preferring H.264 copy mode over 4K transcode).
    if let Some(primary_entry) = state.release_registry.get(&primary_key).await {
        let target_h = {
            let h = primary_entry.release.resolution_u64();
            if h > 0 { h } else { 1080 }
        };
        let mut siblings = state
            .release_registry
            .list_for_episode(
                &primary_entry.subject_id,
                primary_entry.season,
                primary_entry.episode,
                Some(primary_entry.release.provider),
            )
            .await;
        siblings.sort_by_key(|sib| {
            let h = {
                let rh = sib.release.resolution_u64();
                if rh > 0 { rh } else { 1080 }
            };
            let above = u8::from(h > target_h);
            let dist = h.abs_diff(target_h);
            let codec_lower = format!(
                "{} {}",
                sib.release.codec.as_deref().unwrap_or(""),
                sib.release.filename
            )
            .to_ascii_lowercase();
            let not_h264 = u8::from(
                !(codec_lower.contains("h.264")
                    || codec_lower.contains("h264")
                    || codec_lower.contains("x264")
                    || codec_lower.contains("avc")),
            );
            (above, dist, not_h264, sib.release.size_bytes.unwrap_or(u64::MAX))
        });
        for sib in siblings {
            if !candidate_keys.contains(&sib.key) {
                candidate_keys.push(sib.key);
            }
        }
    }

    let mut primary_found = false;
    let mut last_err_msg = String::new();
    let mut last_playback_init_err: Option<String> = None;
    let mut timeout_fallback: Option<ResolvedPlayTarget> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(55);

    let mut registered_candidates = Vec::new();
    for (cand_idx, rel_key) in candidate_keys.iter().take(10).enumerate() {
        if let Some(registered) = state.release_registry.get(rel_key).await {
            if cand_idx == 0 {
                primary_found = true;
            }
            registered_candidates.push((cand_idx, rel_key.clone(), registered));
        }
    }

    let has_backup_candidates = registered_candidates.len() > 1;
    let fallback_init_timeout = if has_backup_candidates {
        std::time::Duration::from_secs(20)
    } else {
        std::time::Duration::from_secs(45)
    };

    // Fast hedged parallel path when candidates are 4KHDHub releases.
    let all_fourk = !registered_candidates.is_empty()
        && registered_candidates
            .iter()
            .all(|(_, _, r)| r.release.provider == ProviderKind::FourKHdHub);
    if all_fourk {
        let client = state
            .service
            .fourk_client
            .as_ref()
            .ok_or_else(|| ApiError::upstream("4KHDHub unavailable"))?
            .clone();
        let broker = crate::host_broker::HostBroker::global();
        let quality_pref = crate::ranking::QualityPref::from_mode(req.quality_mode.as_deref());
        let explicit_pin = req
            .release_key
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let dur_hint = req.duration_hint_secs.map(|d| d.max(60.0) as u64);

        // Check L1/L2 cache first: serve cached healthy targets immediately and skip dead tombstones.
        let mut cached_healthy = Vec::new();
        let mut to_resolve = Vec::new();
        let mut tombstoned = Vec::new();
        let mut saturated_hosts: std::collections::HashSet<crate::host_broker::HostKey> =
            std::collections::HashSet::new();

        for (cand_idx, rel_key, reg) in registered_candidates.iter() {
            let ck = fourk_resolve_cache_key(&reg.release);
            match state.cache.get_json::<CachedFourKResolve>(&ck).await {
                Some(entry) if entry.ok => {
                    if let Some(url) = entry.url {
                        let score = crate::ranking::score_release(
                            &reg.release,
                            Some(&url),
                            Some(&entry.source_label),
                            dur_hint,
                            quality_pref,
                            broker,
                        );
                        cached_healthy.push((
                            *cand_idx,
                            score,
                            rel_key.clone(),
                            reg.clone(),
                            ck,
                            url,
                            entry.headers,
                            entry.source_label,
                            entry.max_height,
                        ));
                    } else {
                        let score = crate::ranking::score_release(
                            &reg.release,
                            None,
                            None,
                            dur_hint,
                            quality_pref,
                            broker,
                        );
                        to_resolve.push((*cand_idx, score, rel_key.clone(), reg.clone(), ck));
                    }
                }
                Some(entry) => {
                    if let Some(err) = entry.error {
                        last_err_msg = err;
                    }
                    let score = crate::ranking::score_release(
                        &reg.release,
                        None,
                        None,
                        dur_hint,
                        quality_pref,
                        broker,
                    );
                    tombstoned.push((*cand_idx, score, rel_key.clone(), reg.clone(), ck));
                }
                None => {
                    let score = crate::ranking::score_release(
                        &reg.release,
                        None,
                        None,
                        dur_hint,
                        quality_pref,
                        broker,
                    );
                    to_resolve.push((*cand_idx, score, rel_key.clone(), reg.clone(), ck));
                }
            }
        }

        // In Auto mode without an explicit release_key pin, rank healthy candidates by
        // host tier + bitrate feasibility so an 8.7 GiB PixelDrain REMUX never blocks startup.
        if !explicit_pin && quality_pref == crate::ranking::QualityPref::Auto {
            cached_healthy.sort_by_key(|(cand_idx, score, ..)| (std::cmp::Reverse(*score), *cand_idx));
            to_resolve.sort_by_key(|(cand_idx, score, ..)| (std::cmp::Reverse(*score), *cand_idx));
        }

        // Try cached healthy releases first.
        for (cand_idx, _score, rel_key, reg, ck, url, headers, source_label, max_height) in
            cached_healthy
        {
            if std::time::Instant::now() >= deadline {
                last_err_msg = "Timed out trying playback mirrors (55s budget exceeded)".to_string();
                break;
            }
            let hk = crate::host_broker::HostKey::from_url(&url);
            if saturated_hosts.contains(&hk) {
                continue;
            }
            let rel = &reg.release;
            let seed = (
                req.provider
                    .clone()
                    .unwrap_or_else(|| rel.provider.cache_key().to_string()),
                req.subject_id
                    .clone()
                    .unwrap_or_else(|| reg.subject_id.clone()),
                req.title.clone().unwrap_or_else(|| reg.title.clone()),
            );
            let target = ResolvedPlayTarget {
                source_url: url,
                headers,
                max_height,
                stream_filename: Some(rel.filename.clone()),
                seed_meta: Some(seed),
                source_label,
                active_release_key: Some(rel_key.clone()),
                fallback_notice: (cand_idx > 0).then(|| {
                    format!(
                        "Switched to playable {} mirror ({})",
                        rel.quality.as_deref().unwrap_or("backup"),
                        rel.source_label()
                    )
                }),
                is_local_file: false,
                init_timeout: fallback_init_timeout,
            };
            match prepare_from_target(&state, &library, &req, target).await {
                Ok(resp) => {
                    log::info!(
                        "prepare_play ready in {}ms (4KHDHub cache hit, mode={}, src={})",
                        prepare_started.elapsed().as_millis(),
                        resp.mode,
                        resp.source_label
                    );
                    return Ok(Json(resp));
                }
                Err(e) => {
                    let is_transient = e.code == "HOST_SATURATED"
                        || e.message.to_ascii_lowercase().contains("timed out")
                        || e.message.contains("max_concurrent_downloads");
                    let (fkind, ttl) = if is_transient {
                        saturated_hosts.insert(hk);
                        (CacheFailureKind::TransientHost, FOURK_TRANSIENT_NEGATIVE_TTL_SECS)
                    } else {
                        (CacheFailureKind::Terminal, FOURK_TERMINAL_NEGATIVE_TTL_SECS)
                    };
                    log::warn!(
                        "Cached 4KHDHub candidate {} failed playback init ({fkind:?}): {}",
                        rel.filename,
                        e.message
                    );
                    state
                        .cache
                        .set_json(
                            &ck,
                            &CachedFourKResolve {
                                ok: false,
                                url: None,
                                headers: Vec::new(),
                                source_label: String::new(),
                                max_height: None,
                                error: Some(e.message.clone()),
                                failure_kind: Some(fkind),
                            },
                            ttl,
                        )
                        .await;
                    last_playback_init_err = Some(e.message.clone());
                    last_err_msg = e.message;
                }
            }
        }

        // If every single release was tombstoned, retry them once in case the outage cleared.
        if to_resolve.is_empty() && !tombstoned.is_empty() {
            to_resolve = tombstoned;
        }

        // Host-aware hedged resolution: run parallel across distinct hosts, strictly
        // sequential on PixelDrain (max_hedges = 1) to prevent self-inflicted 403 storms.
        let mut remaining_resolve: Vec<_> = to_resolve;
        let mut inflight = tokio::task::JoinSet::new();
        let mut inflight_hosts: std::collections::HashMap<crate::host_broker::HostKey, usize> =
            std::collections::HashMap::new();

        while !remaining_resolve.is_empty() || !inflight.is_empty() {
            if std::time::Instant::now() >= deadline {
                inflight.abort_all();
                last_err_msg = "Timed out trying playback mirrors (55s budget exceeded)".to_string();
                break;
            }
            let mut spawned_any = false;
            while inflight.len() < FOURK_HEDGE_WIDTH {
                let Some(pos) = remaining_resolve.iter().position(|(_, _, _, reg, _)| {
                    let hk = crate::ranking::host_key_for_release(&reg.release, None);
                    if saturated_hosts.contains(&hk) {
                        return false;
                    }
                    let cap = broker.policy_for_host(&hk).max_hedges;
                    inflight_hosts.get(&hk).copied().unwrap_or(0) < cap
                }) else {
                    // If all remaining candidates target saturated hosts, let any existing work finish first.
                    break;
                };
                let (cand_idx, _score, rel_key, reg, ck) = remaining_resolve.remove(pos);
                let hk = crate::ranking::host_key_for_release(&reg.release, None);
                *inflight_hosts.entry(hk.clone()).or_insert(0) += 1;
                let is_hedge = !inflight.is_empty();
                let c = client.clone();
                spawned_any = true;
                inflight.spawn(async move {
                    if is_hedge {
                        tokio::time::sleep(std::time::Duration::from_millis(FOURK_HEDGE_DELAY_MS)).await;
                    }
                    let res = c.resolve_release(&reg.release, ResolutionIntent::Playback).await;
                    (cand_idx, rel_key, reg, ck, hk, res)
                });
            }

            if !spawned_any && inflight.is_empty() {
                break;
            }

            let Some(joined) = inflight.join_next().await else {
                break;
            };
            let Ok((cand_idx, rel_key, reg, ck, planned_hk, resolve_res)) = joined else {
                continue;
            };
            if let Some(cnt) = inflight_hosts.get_mut(&planned_hk) {
                *cnt = cnt.saturating_sub(1);
            }
            match resolve_res {
                Ok(resolved) => {
                    let resolved_hk = crate::host_broker::HostKey::from_url(&resolved.url);
                    state
                        .cache
                        .set_json(
                            &ck,
                            &CachedFourKResolve {
                                ok: true,
                                url: Some(resolved.url.clone()),
                                headers: resolved.headers.clone(),
                                source_label: resolved.source_label.clone(),
                                max_height: resolved.max_height,
                                error: None,
                                failure_kind: None,
                            },
                            FOURK_POSITIVE_CACHE_TTL_SECS,
                        )
                        .await;
                    if saturated_hosts.contains(&resolved_hk) {
                        continue;
                    }
                    // Stop any sibling in-flight hedges on the same host before reservoir init.
                    if inflight_hosts.get(&resolved_hk).copied().unwrap_or(0) > 0 {
                        inflight.abort_all();
                        inflight_hosts.clear();
                    }
                    let rel = &reg.release;
                    let seed = (
                        req.provider
                            .clone()
                            .unwrap_or_else(|| rel.provider.cache_key().to_string()),
                        req.subject_id
                            .clone()
                            .unwrap_or_else(|| reg.subject_id.clone()),
                        req.title.clone().unwrap_or_else(|| reg.title.clone()),
                    );
                    let remaining_candidates = !remaining_resolve.is_empty() || !inflight.is_empty();
                    let target = ResolvedPlayTarget {
                        source_url: resolved.url,
                        headers: resolved.headers,
                        max_height: resolved.max_height,
                        stream_filename: Some(rel.filename.clone()),
                        seed_meta: Some(seed),
                        source_label: resolved.source_label,
                        active_release_key: Some(rel_key.clone()),
                        fallback_notice: (cand_idx > 0).then(|| {
                            format!(
                                "Switched to playable {} mirror ({})",
                                rel.quality.as_deref().unwrap_or("backup"),
                                rel.source_label()
                            )
                        }),
                        is_local_file: false,
                        init_timeout: if remaining_candidates {
                            std::time::Duration::from_secs(20)
                        } else {
                            std::time::Duration::from_secs(45)
                        },
                    };
                    match prepare_from_target(&state, &library, &req, target).await {
                        Ok(resp) => {
                            inflight.abort_all();
                            log::info!(
                                "prepare_play ready in {}ms (4KHDHub hedged, cand_idx={cand_idx}, mode={}, src={})",
                                prepare_started.elapsed().as_millis(),
                                resp.mode,
                                resp.source_label
                            );
                            return Ok(Json(resp));
                        }
                        Err(e) => {
                            let is_transient = e.code == "HOST_SATURATED"
                                || e.message.to_ascii_lowercase().contains("timed out")
                                || e.message.contains("max_concurrent_downloads");
                            let (fkind, ttl) = if is_transient {
                                saturated_hosts.insert(resolved_hk);
                                (CacheFailureKind::TransientHost, FOURK_TRANSIENT_NEGATIVE_TTL_SECS)
                            } else {
                                (CacheFailureKind::Terminal, FOURK_TERMINAL_NEGATIVE_TTL_SECS)
                            };
                            log::warn!(
                                "4KHDHub candidate {} failed playback init ({fkind:?}): {}",
                                rel.filename,
                                e.message
                            );
                            state
                                .cache
                                .set_json(
                                    &ck,
                                    &CachedFourKResolve {
                                        ok: false,
                                        url: None,
                                        headers: Vec::new(),
                                        source_label: String::new(),
                                        max_height: None,
                                        error: Some(e.message.clone()),
                                        failure_kind: Some(fkind),
                                    },
                                    ttl,
                                )
                                .await;
                            last_playback_init_err = Some(e.message.clone());
                            last_err_msg = e.message;
                        }
                    }
                }
                Err(e) => {
                    let msg = e.user_message().to_string();
                    state
                        .cache
                        .set_json(
                            &ck,
                            &CachedFourKResolve {
                                ok: false,
                                url: None,
                                headers: Vec::new(),
                                source_label: String::new(),
                                max_height: None,
                                error: Some(msg.clone()),
                                failure_kind: Some(CacheFailureKind::Terminal),
                            },
                            FOURK_TERMINAL_NEGATIVE_TTL_SECS,
                        )
                        .await;
                    last_err_msg = msg;
                }
            }
        }
        if !primary_found && candidate_keys.len() == 1 {
            return Err(ApiError::not_found(
                "Release expired or not found; reload streams",
            ));
        }
        return Err(ApiError::upstream(if let Some(init_err) = last_playback_init_err {
            init_err
        } else if last_err_msg.is_empty() {
            "All mirrors failed upstream health check".to_string()
        } else {
            last_err_msg
        }));
    }

    'candidates: for (cand_idx, rel_key, registered) in registered_candidates {
        if std::time::Instant::now() >= deadline {
            last_err_msg = "Timed out trying playback mirrors (55s budget exceeded)".to_string();
            break;
        }
        let rel = &registered.release;
        let seed = (
            req.provider
                .clone()
                .unwrap_or_else(|| rel.provider.cache_key().to_string()),
            req.subject_id
                .clone()
                .unwrap_or_else(|| registered.subject_id.clone()),
            req.title
                .clone()
                .unwrap_or_else(|| registered.title.clone()),
        );

        let max_h = Some(rel.resolution_u64()).filter(|&h| h > 0);
        for mirror in &rel.mirrors {
            let now = std::time::Instant::now();
            if now >= deadline {
                last_err_msg = "Timed out trying playback mirrors (55s budget exceeded)".to_string();
                break 'candidates;
            }
            let remaining = deadline.saturating_duration_since(now);
            let base_headers = crate::relay::normalize_stream_headers(
                rel.provider == ProviderKind::MovieBox,
                &mirror.resolver_url,
                &mirror.headers,
            );

            if !mirror.resolver_url.starts_with("http://")
                && !mirror.resolver_url.starts_with("https://")
            {
                let target = ResolvedPlayTarget {
                    source_url: mirror.resolver_url.clone(),
                    headers: base_headers,
                    max_height: max_h,
                    stream_filename: Some(rel.filename.clone()),
                    seed_meta: Some(seed.clone()),
                    source_label: mirror.label.clone(),
                    active_release_key: Some(rel_key.clone()),
                    fallback_notice: None,
                    is_local_file: true,
                    init_timeout: fallback_init_timeout,
                };
                match prepare_from_target(&state, &library, &req, target).await {
                    Ok(resp) => {
                        log::info!(
                            "prepare_play ready in {}ms (local, mode={}, src={})",
                            prepare_started.elapsed().as_millis(),
                            resp.mode,
                            resp.source_label
                        );
                        return Ok(Json(resp));
                    }
                    Err(e) => {
                        last_err_msg = e.message;
                        continue;
                    }
                }
            }

            match preflight_stream_mirror(
                &state.http,
                &mirror.resolver_url,
                &base_headers,
                remaining,
            )
            .await
            {
                PreflightOutcome::Healthy(winning_headers) => {
                    let notice = if cand_idx > 0 {
                        Some(format!(
                            "Primary CDN returned error; switched to mirror {} ({})",
                            mirror.label,
                            rel.quality.as_deref().unwrap_or("stream")
                        ))
                    } else {
                        None
                    };
                    let target = ResolvedPlayTarget {
                        source_url: mirror.resolver_url.clone(),
                        headers: winning_headers,
                        max_height: max_h,
                        stream_filename: Some(rel.filename.clone()),
                        seed_meta: Some(seed.clone()),
                        source_label: mirror.label.clone(),
                        active_release_key: Some(rel_key.clone()),
                        fallback_notice: notice,
                        is_local_file: false,
                        init_timeout: fallback_init_timeout,
                    };
                    match prepare_from_target(&state, &library, &req, target).await {
                        Ok(resp) => {
                            log::info!(
                                "prepare_play ready in {}ms (mode={}, src={})",
                                prepare_started.elapsed().as_millis(),
                                resp.mode,
                                resp.source_label
                            );
                            return Ok(Json(resp));
                        }
                        Err(e) => {
                            last_playback_init_err = Some(e.message.clone());
                            last_err_msg = e.message;
                            continue;
                        }
                    }
                }
                PreflightOutcome::TimedOut => {
                    last_err_msg = format!("Mirror {} timed out", mirror.label);
                    if timeout_fallback.is_none() {
                        timeout_fallback = Some(ResolvedPlayTarget {
                            source_url: mirror.resolver_url.clone(),
                            headers: base_headers,
                            max_height: max_h,
                            stream_filename: Some(rel.filename.clone()),
                            seed_meta: Some(seed.clone()),
                            source_label: mirror.label.clone(),
                            active_release_key: Some(rel_key.clone()),
                            fallback_notice: None,
                            is_local_file: false,
                            init_timeout: fallback_init_timeout,
                        });
                    }
                }
                PreflightOutcome::Rejected(code) => {
                    log::warn!(
                        "preflight rejected {} mirror {} with HTTP {code}",
                        mirror.label,
                        moviebox_tui::logging::sanitize_url(&mirror.resolver_url)
                    );
                    last_err_msg = format!("Upstream mirror {} returned HTTP {code}", mirror.label);
                }
            }
        }
    }

    if let Some(tf) = timeout_fallback {
        return prepare_from_target(&state, &library, &req, tf).await.map(Json);
    }

    if !primary_found && candidate_keys.len() == 1 {
        return Err(ApiError::not_found(
            "Release expired or not found; reload streams",
        ));
    }

    Err(ApiError::upstream(if let Some(init_err) = last_playback_init_err {
        init_err
    } else if last_err_msg.is_empty() {
        "All mirrors failed upstream health check".to_string()
    } else {
        last_err_msg
    }))
}

async fn resolve_direct_non_release_target(
    state: &AppState,
    req: &PreparePlayRequest,
) -> Result<Option<ResolvedPlayTarget>, ApiError> {
    if let Some(dl_id) = &req.download_id {
        let jobs = state.downloads.jobs.read().await;
        let handle = jobs
            .get(dl_id)
            .ok_or_else(|| ApiError::not_found("Download not found"))?;
        let snap = handle
            .snapshot
            .lock()
            .map_err(|_| ApiError::internal("Download state lock failed"))?
            .clone();
        let (hist_provider, hist_subject_id) = if snap.subject_id.trim().is_empty() {
            ("offline".to_string(), format!("dl:{dl_id}"))
        } else {
            (snap.provider, snap.subject_id)
        };
        return Ok(Some(ResolvedPlayTarget {
            source_url: snap.destination_path,
            headers: Vec::new(),
            max_height: None,
            stream_filename: Some(snap.title.clone()),
            seed_meta: Some((hist_provider, hist_subject_id, snap.title)),
            source_label: "Offline File".to_string(),
            active_release_key: None,
            fallback_notice: None,
            is_local_file: true,
            init_timeout: std::time::Duration::from_secs(45),
        }));
    }

    if let Some(tv_key) = &req.tv_relay_key {
        if let Some(entry) = state.tv_channels.read().await.get(tv_key).cloned() {
            return Ok(Some(ResolvedPlayTarget {
                source_url: entry.url,
                headers: entry.headers,
                max_height: entry.max_height,
                stream_filename: None,
                seed_meta: None,
                source_label: "Live TV".to_string(),
                active_release_key: None,
                fallback_notice: None,
                is_local_file: false,
                init_timeout: std::time::Duration::from_secs(45),
            }));
        }
        let entry = state
            .relay_registry
            .get(tv_key)
            .await
            .ok_or_else(|| ApiError::not_found("Unknown Live TV channel key"))?;
        return Ok(Some(ResolvedPlayTarget {
            source_url: entry.initial_url.clone(),
            headers: entry.headers.clone(),
            max_height: entry.max_height,
            stream_filename: None,
            seed_meta: None,
            source_label: "Live TV".to_string(),
            active_release_key: None,
            fallback_notice: None,
            is_local_file: false,
            init_timeout: std::time::Duration::from_secs(45),
        }));
    }

    Ok(None)
}

async fn prepare_from_target(
    state: &Arc<AppState>,
    library: &Library,
    req: &PreparePlayRequest,
    target: ResolvedPlayTarget,
) -> Result<PreparePlayResponse, ApiError> {
    let mut start_secs = req.start_secs.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0);
    if start_secs == 0.0
        && let Some((ref provider, ref subject_id, ref title)) = target.seed_meta
        && !subject_id.is_empty()
        && let Ok(hist) = library.history.lock()
        && let Some(prev) = hist.get_item(
            provider,
            subject_id,
            req.season.unwrap_or(0),
            req.episode.unwrap_or(0),
            Some(title),
        )
        && !prev.completed
        && (prev.is_in_progress() || prev.progress_seconds > 10)
    {
        start_secs = prev.progress_seconds as f64;
    }
    let source_url = target.source_url;
    let headers = target.headers;
    let max_height = target.max_height;
    let stream_filename = target.stream_filename;
    let seed_meta = target.seed_meta;
    let is_local_file = target.is_local_file;
    let init_timeout = target.init_timeout;

    let is_preview_sample = source_url.to_ascii_lowercase().contains("/preview/");
    if is_preview_sample {
        return Err(ApiError::not_found(
            "Full stream is not available from this source yet (only a short preview exists). Try switching to 4KHDHub.",
        ));
    }
    let lower = source_url
        .split(['?', '#'])
        .next()
        .unwrap_or(&source_url)
        .to_ascii_lowercase();
    let is_manifest = lower.ends_with(".mpd") || lower.ends_with(".m3u8");
    let is_live_tv = req.tv_relay_key.is_some();
    let filename_lower = stream_filename
        .as_deref()
        .unwrap_or("");
    let likely_container_needs_probe =
        is_transcode_container(source_url.as_str()) || is_transcode_container(filename_lower);

    let want_original = req
        .quality_mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("original"));
    // Give HD progressive catalog releases fast adaptive startup (360p -> 720p -> 1080p)
    // unless the user explicitly requested original/2160p direct quality.
    let adaptive_file = !want_original && !is_live_tv && !is_manifest && !is_local_file
        && seed_meta.is_some() && max_height.is_some_and(|h| h >= 720);
    let need_probe = is_local_file
        || likely_container_needs_probe
        || adaptive_file
        || (want_original && max_height.is_some_and(|h| h >= 720));
    let probe = if is_manifest || is_live_tv || !need_probe {
        None
    } else {
        let probe_key = format!("probe:{}", crate::cache::md5_hex(&source_url));
        if let Some(cached_probe) = state
            .cache
            .get_json::<crate::ffmpeg::ProbeInfo>(&probe_key)
            .await
        {
            Some(cached_probe)
        } else {
            let probed = probe_media(&source_url, &headers).await;
            if let Some(ref info) = probed {
                state.cache.set_json(&probe_key, info, 604_800).await;
            }
            probed
        }
    };

    let duration_secs = probe
        .as_ref()
        .and_then(|p| p.duration_secs)
        .or(req.duration_hint_secs);

    let session_id = uuid::Uuid::new_v4().simple().to_string();

    if let Some((provider, subject_id, title)) = seed_meta
        && !subject_id.is_empty()
    {
        let season = req.season.unwrap_or(0);
        let episode = req.episode.unwrap_or(0);
        let history_key_str = crate::sync_store::history_key(&provider, &subject_id, season, episode);
        let saved = if let Ok(mut hist) = library.history.lock() {
            let prov_norm = provider.trim().to_ascii_lowercase();
            let prev_show = hist.recent.iter().find(|i| {
                i.provider.trim().eq_ignore_ascii_case(&prov_norm) && i.subject_id == subject_id
            });
            let same_ep = prev_show.is_some_and(|p| p.season == season && p.episode == episode);
            let inferred_is_series = req.is_series.unwrap_or(false)
                || season > 0
                || episode > 0
                || prev_show.is_some_and(|p| p.stype == 2);
            let req_title_clean = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resolved_title = match (req_title_clean, prev_show) {
                (Some(rt), Some(prev))
                    if crate::sync_store::is_likely_filename(rt)
                        && !crate::sync_store::is_likely_filename(&prev.title) =>
                {
                    prev.title.clone()
                }
                (Some(rt), _) => rt.to_string(),
                (None, Some(prev))
                    if !crate::sync_store::is_likely_filename(&prev.title)
                        || crate::sync_store::is_likely_filename(&title) =>
                {
                    prev.title.clone()
                }
                (None, _) => title,
            };
            let resolved_cover = req
                .cover_url
                .clone()
                .or_else(|| prev_show.and_then(|p| p.cover_url.clone()));
            let resolved_year = req
                .release_year
                .clone()
                .filter(|y| !y.trim().is_empty())
                .or_else(|| prev_show.map(|p| p.release_year.clone()).filter(|y| !y.trim().is_empty()))
                .unwrap_or_default();
            let resolved_duration = duration_secs.map(|d| d.round() as u64).or_else(|| {
                if same_ep {
                    prev_show.and_then(|p| p.duration_seconds)
                } else {
                    None
                }
            });
            let item = WatchHistoryItem {
                provider,
                subject_id,
                title: resolved_title,
                cover_url: resolved_cover,
                stype: if inferred_is_series { 2 } else { 1 },
                release_year: resolved_year,
                season,
                episode,
                timestamp: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                duration_seconds: resolved_duration,
                progress_seconds: start_secs.round() as u64,
                completed: false,
                stream_filename: stream_filename.clone(),
            };
            hist.record_start(&item, start_secs.round() as u64);
            library.save_history(&hist);
            true
        } else {
            false
        };
        if saved
            && let Ok(rev) =
                crate::routes::history::record_history_mutation(library, Some(history_key_str), Vec::new())
            && let Some(uid) = library.user_id.clone()
            && state.firestore.is_some()
        {
            let app_bg = Arc::clone(state);
            let lib_bg = state.accounts.library_for(&uid).await;
            if let Some(lib_arc) = lib_bg {
                tokio::spawn(async move {
                    crate::routes::history::persist_history_cloud(&app_bg, &lib_arc, rev).await;
                });
            }
        }
    }

    if (adaptive_file && probe.is_some()) || needs_ffmpeg_hls(&source_url, stream_filename.as_deref(), probe.as_ref()) {
        let req_mode = if want_original { "original" } else { "adaptive" };
        let sess = if !is_live_tv
            && let Some(warm) = crate::ffmpeg::try_reuse_warm_session(
                state,
                library.owner(),
                &source_url,
                req_mode,
                start_secs,
            )
            .await
        {
            log::info!(
                "prepare_play reused warm HLS session sid={} at {:.1}s",
                warm.id,
                start_secs
            );
            warm
        } else {
            create_or_restart_session(
                state,
                library.owner(),
                session_id.clone(),
                source_url.clone(),
                headers.clone(),
                probe.clone(),
                max_height,
                req_mode,
                start_secs,
                is_live_tv,
                init_timeout,
            )
            .await?
        };
        let requested_resume_secs = start_secs;
        let generation = active_generation(&sess);
        let start_secs = sess.start_offset_secs.lock().map(|v| *v).unwrap_or(start_secs);
        let effective_resume_secs = requested_resume_secs.max(start_secs);

        let audio_tracks = sess
            .audio_tracks
            .iter()
            .map(|a| AudioTrackDto {
                index: a.index,
                language: a.language.clone(),
                title: a.title.clone(),
                codec: a.codec.clone(),
            })
            .collect();

        let embedded_subtitles = register_embedded_subtitles(
            state,
            &sess.id,
            generation,
            &source_url,
            &headers,
            &sess.subtitle_tracks,
            is_local_file,
        )
        .await;
        let skip_segments = chapters_to_skip_segments(probe.as_ref());

        let jid = sess
            .reservoir
            .as_ref()
            .map(|r| format!("m_{}", r.media_id))
            .unwrap_or_else(|| make_relay_key(&format!("thumb::{source_url}")));
        let reservoir_weak = sess.reservoir.as_ref().map(Arc::downgrade);
        register_thumb_source(
            state,
            &jid,
            source_url.clone(),
            headers.clone(),
            is_local_file,
            reservoir_weak.clone(),
        )
        .await;
        let thumbnails_vtt_url = if !is_live_tv {
            start_progressive_thumb_job(
                Arc::clone(state),
                ThumbJobSpec {
                    job_id: jid.clone(),
                    source_url: source_url.clone(),
                    headers: headers.clone(),
                    is_local_file,
                    hls_dir: Some(active_hls_dir(&sess)),
                    start_offset_secs: start_secs,
                    duration_secs,
                    reservoir: reservoir_weak,
                },
            )
        } else {
            None
        };
        let thumb_job_id = (!is_live_tv).then_some(jid);

        return Ok(PreparePlayResponse {
            session_id: sess.id.clone(),
            mode: "hls_transcode",
            play_url: master_url_for(&sess.id, generation),
            duration_secs,
            is_preview_sample,
            start_offset_secs: start_secs,
            resume_position_secs: (effective_resume_secs > 0.0).then_some(effective_resume_secs),
            generation: Some(generation),
            processing_mode: Some(sess.processing_mode),
            source_height: Some(sess.source_height),
            hls_heights: sess.output_heights.clone(),
            quality_mode: sess.quality_mode,
            audio_tracks,
            embedded_subtitles,
            skip_segments,
            thumb_job_id,
            thumbnails_vtt_url,
            source_label: target.source_label,
            active_release_key: target.active_release_key,
            fallback_notice: target.fallback_notice,
        });
    }

    // Native browser playback through CORS relay (or offline file endpoint).
    let play_url = if let Some(dl_id) = &req.download_id {
        format!("/api/downloads/{dl_id}/file")
    } else if let Some(tv_key) = &req.tv_relay_key {
        let target_host = extract_host_authority(&source_url);
        let mut allowed_hosts = HashSet::new();
        if let Some(h) = target_host.clone() {
            allowed_hosts.insert(h);
        }
        state
            .relay_registry
            .register(crate::state::RelayEntry {
                key: tv_key.clone(),
                initial_url: source_url.clone(),
                target_host,
                headers: headers.clone(),
                max_height,
                allowed_hosts,
            })
            .await;
        to_relay_url(tv_key, &source_url)
            .ok_or_else(|| ApiError::bad_request("Invalid TV stream URL"))?
    } else {
        let target_host = extract_host_authority(&source_url);
        let mut allowed_hosts = HashSet::new();
        if let Some(h) = target_host.clone() {
            allowed_hosts.insert(h);
        }
        let r_key = make_relay_key(&format!("play::{source_url}"));
        state
            .relay_registry
            .register(crate::state::RelayEntry {
                key: r_key.clone(),
                initial_url: source_url.clone(),
                target_host,
                headers: headers.clone(),
                max_height,
                allowed_hosts,
            })
            .await;
        to_relay_url(&r_key, &source_url)
            .ok_or_else(|| ApiError::bad_request("Invalid upstream stream URL"))?
    };

    // Register on-demand seekbar preview source and start progressive thumbnails
    // for all non-live, non-manifest streams.
    let (thumb_job_id, thumbnails_vtt_url) = if !is_live_tv && !is_manifest {
        let jid = make_relay_key(&format!("thumb::{source_url}"));
        register_thumb_source(
            state,
            &jid,
            source_url.clone(),
            headers.clone(),
            is_local_file,
            None,
        )
        .await;
        let vtt = start_progressive_thumb_job(
            Arc::clone(state),
            ThumbJobSpec {
                job_id: jid.clone(),
                source_url,
                headers,
                is_local_file,
                hls_dir: None,
                start_offset_secs: 0.0,
                duration_secs,
                reservoir: None,
            },
        );
        (Some(jid), vtt)
    } else {
        (None, None)
    };

    Ok(PreparePlayResponse {
        session_id,
        mode: "shaka",
        play_url,
        duration_secs,
        is_preview_sample,
        start_offset_secs: 0.0,
        resume_position_secs: (start_secs > 0.0).then_some(start_secs),
        generation: None,
        processing_mode: Some("direct"),
        source_height: effective_source_tier_opt(probe.as_ref(), max_height),
        hls_heights: Vec::new(),
        quality_mode: "original",
        audio_tracks: probe
            .as_ref()
            .map(|p| {
                p.audio_tracks
                    .iter()
                    .map(|a| AudioTrackDto {
                        index: a.audio_index,
                        language: a.language.clone(),
                        title: a.title.clone(),
                        codec: a.codec.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        embedded_subtitles: Vec::new(),
        skip_segments: chapters_to_skip_segments(probe.as_ref()),
        thumb_job_id,
        thumbnails_vtt_url,
        source_label: target.source_label,
        active_release_key: target.active_release_key,
        fallback_notice: target.fallback_notice,
    })
}

enum PreflightOutcome {
    Healthy(Vec<(String, String)>),
    Rejected(u16),
    TimedOut,
}

struct HeaderAttempt {
    headers: Vec<(String, String)>,
    trigger_on: &'static [u16],
}

fn header_with_user_agent(headers: &[(String, String)], ua: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("user-agent"))
        .cloned()
        .collect();
    out.push(("User-Agent".to_string(), ua.to_string()));
    out
}

fn headers_without_referer(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("referer"))
        .cloned()
        .collect()
}

fn build_preflight_attempts(url: &str, base_headers: &[(String, String)]) -> Vec<HeaderAttempt> {
    let mut attempts = vec![HeaderAttempt {
        headers: base_headers.to_vec(),
        trigger_on: &[],
    }];
    let current_ua = base_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let has_referer = base_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("referer"));

    if has_referer {
        let no_ref = headers_without_referer(base_headers);
        attempts.push(HeaderAttempt {
            headers: header_with_user_agent(&no_ref, crate::relay::MOBILE_APP_USER_AGENT),
            trigger_on: &[403, 428, 429],
        });
        attempts.push(HeaderAttempt {
            headers: no_ref,
            trigger_on: &[403, 428, 429],
        });
    } else {
        let alt_ua = if current_ua == crate::relay::MOBILE_APP_USER_AGENT {
            crate::relay::PLAYER_USER_AGENT
        } else {
            crate::relay::MOBILE_APP_USER_AGENT
        };
        let is_browser_ua = current_ua.contains("Chrome/") || current_ua.starts_with("Mozilla/");
        attempts.push(HeaderAttempt {
            headers: header_with_user_agent(base_headers, alt_ua),
            trigger_on: if is_browser_ua {
                &[403, 428, 429]
            } else {
                &[403, 428]
            },
        });
        if crate::relay::is_manifest_stream_url(url) || !crate::relay::is_hakunaymatata_host(url) {
            let mut with_ref = base_headers.to_vec();
            with_ref.push((
                "Referer".to_string(),
                moviebox_tui::providers::moviebox::STREAM_REFERER.to_string(),
            ));
            attempts.push(HeaderAttempt {
                headers: with_ref,
                trigger_on: &[403, 428],
            });
        }
    }
    attempts
}

async fn preflight_stream_mirror(
    client: &reqwest::Client,
    url: &str,
    base_headers: &[(String, String)],
    budget_remaining: std::time::Duration,
) -> PreflightOutcome {
    let attempts = build_preflight_attempts(url, base_headers);
    let mut last_code: Option<u16> = None;
    let attempt_deadline = std::time::Instant::now() + budget_remaining;

    for idx in 0..attempts.len() {
        let now = std::time::Instant::now();
        if now >= attempt_deadline {
            return PreflightOutcome::TimedOut;
        }
        let per_attempt = attempt_deadline
            .saturating_duration_since(now)
            .min(std::time::Duration::from_secs(4));
        let hdrs = &attempts[idx].headers;
        let next_triggers = attempts.get(idx + 1).map(|next| next.trigger_on);
        let mut req = client.get(url).header("Range", "bytes=0-0");
        let host = extract_host_authority(url);
        let ref_host = hdrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
            .and_then(|(_, v)| extract_host_authority(v));
        let same_host = host.is_some() && host == ref_host;
        for (k, v) in hdrs {
            if crate::relay::should_forward_header(true, k) || same_host {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        match tokio::time::timeout(per_attempt, req.send()).await {
            Ok(Ok(resp)) => {
                let code = resp.status().as_u16();
                let is_html = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));
                if resp.status().is_success() && !is_html {
                    return PreflightOutcome::Healthy(hdrs.clone());
                }
                last_code = Some(code);
                if next_triggers.is_none_or(|triggers| !triggers.contains(&code)) {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => {
                if idx == 0 {
                    continue;
                }
                return PreflightOutcome::TimedOut;
            }
        }
    }

    match last_code {
        Some(c) => PreflightOutcome::Rejected(c),
        None => PreflightOutcome::TimedOut,
    }
}

async fn register_embedded_subtitles(
    state: &AppState,
    sid: &str,
    generation: u64,
    source_url: &str,
    headers: &[(String, String)],
    tracks: &[crate::state::TranscodeSubtitleTrack],
    is_local_file: bool,
) -> Vec<SubtitleOptionDto> {
    let mut out = Vec::new();
    for t in tracks.iter().take(12) {
        let sub_id = make_relay_key(&format!("emb::{sid}::{}", t.index));
        if !is_local_file {
            // Remote MKVs stream WebVTT live from the active HLS FFmpeg pass (zero extra CDN reads).
            out.push(SubtitleOptionDto {
                id: sub_id,
                name: format!("{} (Embedded)", t.title),
                format: "vtt".to_string(),
                vtt_url: format!("/api/player/{sid}/g{generation}/sub_{}.vtt", t.index),
                ass_url: None,
            });
            continue;
        }
        let is_ass = matches!(t.codec.as_str(), "ass" | "ssa");
        let fmt = if is_ass { t.codec.clone() } else { "vtt".to_string() };
        state
            .subtitle_registry
            .register(SubtitleEntry {
                id: sub_id.clone(),
                name: format!("{} ({})", t.title, t.language),
                url: source_url.to_string(),
                format: fmt.clone(),
                headers: headers.to_vec(),
                embedded_sub_index: Some(t.index),
                raw_content: None,
                vtt_content: None,
            })
            .await;
        let ass_url = is_ass.then(|| format!("/api/subtitles/{sub_id}.{fmt}"));
        out.push(SubtitleOptionDto {
            id: sub_id.clone(),
            name: format!("{} (Embedded)", t.title),
            format: fmt,
            vtt_url: format!("/api/subtitles/{sub_id}.vtt"),
            ass_url,
        });
    }
    out
}

#[derive(Deserialize)]
struct SeekRequest {
    seconds: f64,
    #[serde(default)]
    seek_epoch: Option<u64>,
}

#[derive(Serialize)]
struct SeekResponse {
    session_id: String,
    generation: u64,
    master_url: String,
    start_offset_secs: f64,
    generated_until_secs: f64,
    target_relative_secs: f64,
    action: &'static str,
}

#[derive(Serialize)]
struct PlayerStatusResponse {
    session_id: String,
    generation: u64,
    start_offset_secs: f64,
    generated_until_secs: f64,
    finished: bool,
    child_exited: bool,
}

async fn player_status(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> Result<Json<PlayerStatusResponse>, ApiError> {
    if !crate::security::is_safe_filename(&sid) {
        return Err(ApiError::bad_request("Invalid HLS session ID"));
    }
    let sess = state
        .transcodes
        .read()
        .await
        .get(&sid)
        .cloned()
        .ok_or_else(|| ApiError::not_found("HLS session not found"))?;
    sess.touch();
    let (generation, start_offset_secs, generated_until_secs, finished, child_exited) =
        session_generated_until_secs(&sess).await;
    Ok(Json(PlayerStatusResponse {
        session_id: sid,
        generation,
        start_offset_secs,
        generated_until_secs,
        finished,
        child_exited,
    }))
}

async fn seek_player(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
    Json(req): Json<SeekRequest>,
) -> Result<Json<SeekResponse>, ApiError> {
    if !crate::security::is_safe_filename(&sid) {
        return Err(ApiError::bad_request("Invalid HLS session ID"));
    }
    let outcome = seek_session(&state, &sid, req.seconds, req.seek_epoch).await?;
    Ok(Json(SeekResponse {
        session_id: sid.clone(),
        generation: outcome.generation,
        master_url: format!(
            "{}?t={}",
            master_url_for(&sid, outcome.generation),
            outcome.effective_start_secs.round() as u64
        ),
        start_offset_secs: outcome.effective_start_secs,
        generated_until_secs: outcome.generated_until_secs,
        target_relative_secs: outcome.target_relative_secs,
        action: outcome.action,
    }))
}

async fn stop_player(
    State(state): State<Arc<AppState>>,
    Path(sid): Path<String>,
) -> Result<StatusCode, ApiError> {
    if !crate::security::is_safe_filename(&sid) {
        return Err(ApiError::bad_request("Invalid HLS session ID"));
    }
    let removed = state.transcodes.write().await.remove(&sid);
    if let Some(sess) = removed {
        kill_session(&sess);
        let dir = sess.work_dir.clone();
        tokio::spawn(async move {
            let _ = tokio::fs::remove_dir_all(dir).await;
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn serve_hls_file_gen(
    State(state): State<Arc<AppState>>,
    Path((sid, gen_seg, file)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    if !crate::security::is_safe_filename(&sid) || !crate::security::is_safe_filename(&file) {
        return Err(ApiError::bad_request("Invalid HLS file path"));
    }
    let gen_num: u64 = gen_seg
        .strip_prefix('g')
        .and_then(|s| (!s.is_empty()).then(|| s.parse::<u64>().ok()).flatten())
        .ok_or_else(|| ApiError::bad_request("Invalid HLS generation"))?;

    let sess = state
        .transcodes
        .read()
        .await
        .get(&sid)
        .cloned()
        .ok_or_else(|| ApiError::not_found("HLS session not found"))?;
    sess.touch();

    let file_path = hls_gen_dir(&sess.work_dir, gen_num).join(&file);
    let data = match tokio::fs::read(&file_path).await {
        Ok(bytes) => bytes,
        Err(_) if file.ends_with(".vtt") && gen_num == active_generation(&sess) => {
            b"WEBVTT\n\n".to_vec()
        }
        Err(_) => return Err(ApiError::not_found("Segment not ready yet")),
    };

    Ok(build_hls_response(&file, data))
}

async fn serve_hls_file(
    State(state): State<Arc<AppState>>,
    Path((sid, file)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    if !crate::security::is_safe_filename(&sid) || !crate::security::is_safe_filename(&file) {
        return Err(ApiError::bad_request("Invalid HLS file path"));
    }

    let sess = state
        .transcodes
        .read()
        .await
        .get(&sid)
        .cloned()
        .ok_or_else(|| ApiError::not_found("HLS session not found"))?;
    sess.touch();

    let file_path = active_hls_dir(&sess).join(&file);
    let data = match tokio::fs::read(&file_path).await {
        Ok(bytes) => bytes,
        Err(_) if file.ends_with(".vtt") => b"WEBVTT\n\n".to_vec(),
        Err(_) => return Err(ApiError::not_found("Segment not ready yet")),
    };

    Ok(build_hls_response(&file, data))
}

fn build_hls_response(file: &str, data: Vec<u8>) -> Response {
    let ct = if file.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if file.ends_with(".mp4") {
        "video/mp4"
    } else if file.ends_with(".m4s") {
        "video/iso.segment"
    } else if file.ends_with(".vtt") {
        "text/vtt; charset=utf-8"
    } else {
        "application/octet-stream"
    };

    let cache_ctrl = if file.ends_with(".m3u8") || file.ends_with(".vtt") {
        "no-store"
    } else {
        "private, max-age=3600, immutable"
    };
    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(ct),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_ctrl),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_avoids_samples_and_expensive_sources() {
        let stream = |quality: &str, sample: bool| StreamOptionDto {
            quality: quality.into(),
            is_preview_sample: sample,
            filename: "fixture.mkv".into(),
            codec: Some("h264".into()),
            release_key: String::new(),
            provider: String::new(),
            language: None,
            size_bytes: None,
            source_label: String::new(),
            requires_resolve: false,
            relay_url: None,
        };
        let mut sources = [
            stream("4K UHD", false),
            stream("1080p", false),
            stream("720p", true),
            stream("480p", false),
            stream("720p", false),
        ];
        sources.sort_by_key(source_rank);
        assert_eq!(sources.map(|s| s.quality), ["720p", "1080p", "480p", "4K UHD", "720p"]);
    }

    #[test]
    fn chapters_map_to_skip_segments() {
        let probe = crate::ffmpeg::ProbeInfo {
            chapters: vec![
                crate::ffmpeg::ProbeChapter {
                    title: "Previously On".into(),
                    start_secs: 0.0,
                    end_secs: 45.0,
                },
                crate::ffmpeg::ProbeChapter {
                    title: "Opening Credits".into(),
                    start_secs: 120.0,
                    end_secs: 210.0,
                },
                crate::ffmpeg::ProbeChapter {
                    title: "Act One".into(),
                    start_secs: 210.0,
                    end_secs: 1800.0,
                },
                crate::ffmpeg::ProbeChapter {
                    title: "End Credits".into(),
                    start_secs: 2400.0,
                    end_secs: 2520.0,
                },
                crate::ffmpeg::ProbeChapter {
                    title: "Post-Credits Scene".into(),
                    start_secs: 2520.0,
                    end_secs: 2600.0,
                },
            ],
            ..Default::default()
        };
        let segs = chapters_to_skip_segments(Some(&probe));
        assert_eq!(
            segs.iter().map(|s| s.kind.as_str()).collect::<Vec<_>>(),
            vec!["recap", "intro", "outro", "post_credits"]
        );
        assert!(segs.iter().all(|s| s.source == "chapters"));
    }
}
