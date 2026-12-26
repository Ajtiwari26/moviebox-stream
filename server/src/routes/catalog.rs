use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::Json;
use axum::routing::get;
use serde::{Deserialize, Serialize};

use moviebox_tui::history::WatchHistoryItem;
use moviebox_tui::models::{BrowseMetrics, BrowsePreset, Release};
use moviebox_tui::providers::addons::aggregate_streams;
use moviebox_tui::providers::models::{CatalogItem, MediaDetails, ProviderKind};
use moviebox_tui::providers::{ReleaseProvider, tv::M3UParser};

use crate::relay::{extract_host_authority, make_relay_key, to_relay_url};
use crate::state::{ApiError, AppState, Library, RegisteredRelease, RelayEntry, SubtitleEntry, TvChannelEntry};

static MEDIA_TOOLS_AVAILABLE: tokio::sync::OnceCell<(bool, bool)> =
    tokio::sync::OnceCell::const_new();

fn is_provider_enabled(cfg: &moviebox_tui::config::Config, provider: ProviderKind) -> bool {
    match provider {
        ProviderKind::MovieBox => cfg.moviebox_enabled,
        ProviderKind::FourKHdHub => cfg.fourkhdhub_enabled,
        ProviderKind::Dramachi => cfg.dramachi_enabled,
        ProviderKind::Addons => cfg.addons_enabled,
        ProviderKind::BdixCircleFtp => cfg.bdix_circleftp_enabled,
        ProviderKind::BdixDhakaFlix => cfg.bdix_dhakaflix_enabled,
    }
}

fn has_signed_mirror_or_headers(releases: &[Release]) -> bool {
    releases.iter().any(|rel| {
        rel.mirrors.iter().any(|m| {
            let has_auth_hdr = m.headers.iter().any(|(k, _)| {
                k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("cookie")
            });
            if has_auth_hdr {
                return true;
            }
            let query = m
                .resolver_url
                .split_once('?')
                .map(|(_, q)| q.split('#').next().unwrap_or(q))
                .unwrap_or("");
            let lower_q = query.to_ascii_lowercase();
            lower_q.split('&').any(|pair| {
                let key = pair.split('=').next().unwrap_or("");
                matches!(
                    key,
                    "token"
                        | "sig"
                        | "sign"
                        | "signature"
                        | "exp"
                        | "expires"
                        | "x-amz-signature"
                        | "x-amz-expires"
                        | "hdnts"
                        | "st"
                )
            })
        })
    })
}

async fn probe_media_tools() -> (bool, bool) {
    *MEDIA_TOOLS_AVAILABLE
        .get_or_init(|| async {
            let ffmpeg_ok = tokio::process::Command::new("ffmpeg")
                .arg("-version")
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            let ffprobe_ok = tokio::process::Command::new("ffprobe")
                .arg("-version")
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            (ffmpeg_ok, ffprobe_ok)
        })
        .await
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/home", get(home))
        .route("/api/browse", get(browse))
        .route("/api/search", get(search))
        .route("/api/suggest", get(suggest))
        .route("/api/title/{provider}/{id}", get(title_details))
        .route("/api/streams/{provider}/{id}", get(title_streams))
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    uptime_secs: u64,
    ffmpeg_available: bool,
    ffprobe_available: bool,
    config_path: String,
    history_path: String,
}

async fn health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let (ffmpeg_ok, ffprobe_ok) = probe_media_tools().await;

    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        uptime_secs: state.started_at.elapsed().as_secs(),
        ffmpeg_available: ffmpeg_ok,
        ffprobe_available: ffprobe_ok,
        config_path: state.paths.config_path.display().to_string(),
        history_path: state.paths.history_path.display().to_string(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogCardDto {
    pub id: String,
    pub provider: String,
    pub title: String,
    pub media_type: String,
    pub year: Option<String>,
    pub poster_url: Option<String>,
    pub raw_poster_url: Option<String>,
    pub rating: Option<String>,
    pub quality: Option<String>,
    pub progress_pct: Option<f32>,
    pub season: Option<usize>,
    pub episode: Option<usize>,
    #[serde(default)]
    pub progress_seconds: Option<u64>,
    #[serde(default)]
    pub duration_seconds: Option<u64>,
    #[serde(default)]
    pub stream_filename: Option<String>,
}

impl CatalogCardDto {
    pub fn from_history_item(item: &WatchHistoryItem) -> Self {
        Self {
            id: item.subject_id.clone(),
            provider: item.provider.clone(),
            title: item.title.clone(),
            media_type: if item.stype == 2 {
                "series".to_string()
            } else {
                "movie".to_string()
            },
            year: (!item.release_year.is_empty()).then_some(item.release_year.clone()),
            poster_url: proxied_poster(item.cover_url.as_deref()),
            raw_poster_url: item.cover_url.clone(),
            rating: None,
            quality: None,
            progress_pct: item.progress_percentage(),
            season: (item.season > 0).then_some(item.season),
            episode: (item.episode > 0).then_some(item.episode),
            progress_seconds: Some(item.progress_seconds),
            duration_seconds: item.duration_seconds,
            stream_filename: item.stream_filename.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TvChannelPreviewDto {
    pub id: String,
    pub name: String,
    pub logo: Option<String>,
    pub group: String,
    pub relay_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HomeResponse {
    pub hero: Option<CatalogCardDto>,
    pub continue_watching: Vec<CatalogCardDto>,
    pub trending: Vec<CatalogCardDto>,
    pub top_rated: Vec<CatalogCardDto>,
    pub popular: Vec<CatalogCardDto>,
    pub live_channels: Vec<TvChannelPreviewDto>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedHomeCatalog {
    hero: Option<CatalogCardDto>,
    trending: Vec<CatalogCardDto>,
    top_rated: Vec<CatalogCardDto>,
    popular: Vec<CatalogCardDto>,
    warning: Option<String>,
}

pub fn proxied_poster(url: Option<&str>) -> Option<String> {
    let raw = url?.trim();
    if raw.is_empty() {
        return None;
    }
    let enc = percent_encoding::utf8_percent_encode(raw, percent_encoding::NON_ALPHANUMERIC);
    Some(format!("/api/poster-proxy?url={enc}"))
}

fn catalog_to_card(item: CatalogItem, metrics: Option<&BrowseMetrics>) -> CatalogCardDto {
    let rating = metrics
        .and_then(|m| m.rating)
        .filter(|r| *r > 0.0)
        .map(|r| format!("{r:.1}"));
    CatalogCardDto {
        id: item.id.value,
        provider: item.id.provider.cache_key().to_string(),
        title: moviebox_tui::providers::moviebox::clean_moviebox_title(&item.title).to_string(),
        media_type: match item.media_type {
            moviebox_tui::models::MediaType::Series => "series".to_string(),
            moviebox_tui::models::MediaType::Movie => "movie".to_string(),
        },
        year: item.year,
        poster_url: proxied_poster(item.poster_url.as_deref()),
        raw_poster_url: item.poster_url,
        rating,
        quality: None,
        progress_pct: None,
        season: None,
        episode: None,
        progress_seconds: None,
        duration_seconds: None,
        stream_filename: None,
    }
}

fn rank_by_preset(
    items: &[CatalogItem],
    metrics: &std::collections::HashMap<String, BrowseMetrics>,
    preset: BrowsePreset,
) -> Vec<CatalogCardDto> {
    let metric = preset.metric();
    let mut cloned = items.to_vec();
    cloned.sort_by(|a, b| {
        let va = metrics.get(&a.id.value).and_then(|m| m.value(metric));
        let vb = metrics.get(&b.id.value).and_then(|m| m.value(metric));
        match (va, vb) {
            (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });

    let mut seen = HashSet::new();
    cloned
        .into_iter()
        .filter(|i| seen.insert(i.id.value.clone()))
        .take(24)
        .map(|i| {
            let m = metrics.get(&i.id.value);
            catalog_to_card(i, m)
        })
        .collect()
}

async fn home(
    State(state): State<Arc<AppState>>,
    axum::Extension(library): axum::Extension<Arc<Library>>,
) -> Json<HomeResponse> {
    let continue_watching: Vec<CatalogCardDto> = {
        let guard = library.history.lock().ok();
        guard
            .map(|h| {
                let mut rows: Vec<_> = h
                    .recent
                    .iter()
                    .filter(|item| item.is_in_progress())
                    .cloned()
                    .collect();
                rows.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
                rows.into_iter()
                    .take(16)
                    .map(|item| CatalogCardDto::from_history_item(&item))
                    .collect()
            })
            .unwrap_or_default()
    };

    let cfg = state.load_config();
    let active_provider_key = cfg.active_provider.cache_key().to_string();
    let home_cache_key = format!("home:{active_provider_key}");
    let cached_catalog = if cfg.moviebox_enabled {
        state
            .cache
            .get_json::<CachedHomeCatalog>(&home_cache_key)
            .await
    } else {
        None
    };

    let (trending, top_rated, popular, hero, warning) = if !cfg.moviebox_enabled {
        (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            Some("Flix provider is disabled in settings.".to_string()),
        )
    } else if let Some(cached) = cached_catalog {
        (
            cached.trending,
            cached.top_rated,
            cached.popular,
            cached.hero,
            cached.warning,
        )
    } else {
        match state.service.homepage("2", 1).await {
            Ok((items, metrics)) => {
                let trending_cards = rank_by_preset(&items, &metrics, BrowsePreset::Trending);
                let top_rated_cards =
                    rank_by_preset(&items, &metrics, BrowsePreset::TopRatedAllTime);
                let popular_cards = rank_by_preset(&items, &metrics, BrowsePreset::MostWatched);
                let hero_card = trending_cards
                    .first()
                    .cloned()
                    .or_else(|| popular_cards.first().cloned());
                if !trending_cards.is_empty()
                    || !top_rated_cards.is_empty()
                    || !popular_cards.is_empty()
                {
                    let to_cache = CachedHomeCatalog {
                        hero: hero_card.clone(),
                        trending: trending_cards.clone(),
                        top_rated: top_rated_cards.clone(),
                        popular: popular_cards.clone(),
                        warning: None,
                    };
                    state.cache.set_json(&home_cache_key, &to_cache, 300).await;
                }
                (
                    trending_cards,
                    top_rated_cards,
                    popular_cards,
                    hero_card,
                    None,
                )
            }
            Err(err) => (Vec::new(), Vec::new(), Vec::new(), None, Some(err)),
        }
    };

    let playlists = if cfg.tv_enabled {
        state.load_tv_playlists()
    } else {
        Vec::new()
    };
    let mut live_channels = Vec::new();
    if let Some(first_playlist) = playlists.first()
        && crate::routes::tv::validate_playlist_source(first_playlist, state.allow_private_net)
            .await
            .is_ok()
    {
        let parser = M3UParser::new();
        if let Ok(Ok(channels)) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            parser.fetch_playlist(first_playlist),
        )
        .await
        {
            let mut tv_map = state.tv_channels.write().await;
            for ch in channels.into_iter().take(12) {
                let relay_key = make_relay_key(&format!("tv::{}", ch.stream_url));
                tv_map.insert(
                    relay_key.clone(),
                    TvChannelEntry {
                        url: ch.stream_url.clone(),
                        headers: vec![(
                            "User-Agent".to_string(),
                            moviebox_tui::net::DEFAULT_BROWSER_USER_AGENT.to_string(),
                        )],
                        max_height: None,
                    },
                );
                live_channels.push(TvChannelPreviewDto {
                    id: ch.id,
                    name: ch.name,
                    logo: proxied_poster((!ch.logo.is_empty()).then_some(ch.logo.as_str())),
                    group: ch.group,
                    relay_key,
                });
            }
        }
    }

    Json(HomeResponse {
        hero,
        continue_watching,
        trending,
        top_rated,
        popular,
        live_channels,
        warning,
    })
}

#[derive(Deserialize)]
struct BrowseQuery {
    preset: Option<String>,
    page: Option<usize>,
}

async fn browse(
    State(state): State<Arc<AppState>>,
    Query(q): Query<BrowseQuery>,
) -> Result<Json<Vec<CatalogCardDto>>, ApiError> {
    let page = q.page.unwrap_or(1).max(1);
    let preset = match q.preset.as_deref().unwrap_or("trending") {
        "top_rated" => BrowsePreset::TopRatedAllTime,
        "recent" => BrowsePreset::TopRatedRecent,
        "popular" => BrowsePreset::MostWatched,
        _ => BrowsePreset::Trending,
    };

    let (items, metrics) = state
        .service
        .homepage("2", page)
        .await
        .map_err(ApiError::upstream)?;
    Ok(Json(rank_by_preset(&items, &metrics, preset)))
}

#[derive(Deserialize)]
struct SearchQuery {
    provider: Option<String>,
    q: String,
    page: Option<usize>,
}

#[derive(Serialize)]
struct SearchResponse {
    provider: String,
    query: String,
    page: usize,
    items: Vec<CatalogCardDto>,
}

pub fn parse_provider(raw: &str) -> ProviderKind {
    ProviderKind::parse(raw).unwrap_or(ProviderKind::MovieBox)
}

async fn search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, ApiError> {
    let keyword = q.q.trim();
    if keyword.is_empty() {
        return Ok(Json(SearchResponse {
            provider: q.provider.unwrap_or_else(|| "moviebox".to_string()),
            query: String::new(),
            page: 1,
            items: Vec::new(),
        }));
    }

    let provider = parse_provider(q.provider.as_deref().unwrap_or("moviebox"));
    let cfg = state.load_config();
    if !is_provider_enabled(&cfg, provider) {
        return Err(ApiError::forbidden(format!(
            "Provider {} is disabled in settings",
            provider.cache_key()
        )));
    }
    let page = q.page.unwrap_or(1).max(1);
    let results = state
        .service
        .search_typed(provider, keyword, page)
        .await
        .map_err(|e| ApiError::upstream(e.user_message(provider)))?;

    let items = results
        .into_iter()
        .map(|i| catalog_to_card(i, None))
        .collect();

    Ok(Json(SearchResponse {
        provider: provider.cache_key().to_string(),
        query: keyword.to_string(),
        page,
        items,
    }))
}

#[derive(Deserialize)]
struct SuggestQuery {
    q: String,
}

async fn suggest(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SuggestQuery>,
) -> Json<Vec<String>> {
    let trimmed = q.q.trim();
    if trimmed.is_empty() {
        return Json(Vec::new());
    }
    let suggestions = state.service.suggest(trimmed).await.unwrap_or_default();
    Json(suggestions)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleDetailsResponse {
    pub details: MediaDetails,
    pub poster_proxy_url: Option<String>,
    pub is_favorite: bool,
    pub resume: Option<ResumeHint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeHint {
    pub season: usize,
    pub episode: usize,
    pub progress_seconds: u64,
    pub duration_seconds: Option<u64>,
    pub progress_pct: Option<f32>,
    #[serde(default)]
    pub completed: bool,
}

async fn title_details(
    axum::Extension(library): axum::Extension<Arc<Library>>,
    State(state): State<Arc<AppState>>,
    Path((provider_str, id)): Path<(String, String)>,
) -> Result<Json<TitleDetailsResponse>, ApiError> {
    let provider = parse_provider(&provider_str);
    let cache_key = format!("title:{}:{id}", provider.cache_key());
    let details = if let Some(cached) = state.cache.get_json::<MediaDetails>(&cache_key).await {
        cached
    } else {
        let fetched = state
            .service
            .details_typed(provider, &id)
            .await
            .map_err(|e| ApiError::upstream(e.user_message(provider)))?;
        state.cache.set_json(&cache_key, &fetched, 1800).await;
        fetched
    };

    let poster_proxy_url = proxied_poster(details.poster_url.as_deref());
    let stype = if details.is_series() { 2 } else { 1 };
    let year = details.year.as_deref().unwrap_or("");
    let ident = moviebox_tui::models::SubjectIdentity {
        provider: provider.cache_key(),
        subject_id: &details.id.value,
        title: &details.title,
        stype,
        release_year: year,
    };

    let is_favorite = library
        .favorites
        .lock()
        .map(|f| f.is_favorite(&ident))
        .unwrap_or(false);

    let resume = library.history.lock().ok().and_then(|h| {
        h.recent
            .iter()
            .filter(|item| item.identity().matches(&ident))
            .max_by_key(|item| item.timestamp)
            .map(|item| ResumeHint {
                season: item.season,
                episode: item.episode,
                progress_seconds: item.progress_seconds,
                duration_seconds: item.duration_seconds,
                progress_pct: item.progress_percentage(),
                completed: item.completed,
            })
    });

    Ok(Json(TitleDetailsResponse {
        details,
        poster_proxy_url,
        is_favorite,
        resume,
    }))
}

#[derive(Deserialize)]
struct StreamsQuery {
    season: Option<usize>,
    episode: Option<usize>,
    sibling_ids: Option<String>,
    is_series: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamOptionDto {
    pub release_key: String,
    pub provider: String,
    pub filename: String,
    pub quality: String,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub size_bytes: Option<u64>,
    pub source_label: String,
    pub is_preview_sample: bool,
    pub requires_resolve: bool,
    pub relay_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleOptionDto {
    pub id: String,
    pub name: String,
    pub format: String,
    pub vtt_url: String,
    pub ass_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamsResponse {
    pub streams: Vec<StreamOptionDto>,
    pub subtitles: Vec<SubtitleOptionDto>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedSubtitleEntry {
    id: String,
    name: String,
    url: String,
    format: String,
    headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedStreamsPayload {
    releases: Vec<Release>,
    #[serde(default)]
    subtitles: Vec<CachedSubtitleEntry>,
    warning: Option<String>,
}

pub async fn load_streams_cached(
    state: &AppState,
    provider: ProviderKind,
    id: &str,
    season: usize,
    episode: usize,
    sibling_ids: &[String],
    is_series: Option<bool>,
) -> Result<StreamsResponse, ApiError> {
    let cfg = state.load_config();
    if !is_provider_enabled(&cfg, provider) {
        return Err(ApiError::forbidden(format!(
            "Provider {} is disabled in settings",
            provider.cache_key()
        )));
    }

    let mut norm_sibs: Vec<&str> = sibling_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    norm_sibs.sort_unstable();
    norm_sibs.dedup();
    let sib_hash = if norm_sibs.is_empty() {
        "none".to_string()
    } else {
        crate::cache::md5_hex(&norm_sibs.join(","))[..8].to_string()
    };
    let resolved_is_series = is_series.unwrap_or(season > 0);
    let addons_hash = if provider == ProviderKind::Addons {
        let addons = state.load_addons();
        let sig: Vec<String> = addons
            .iter()
            .filter(|a| a.enabled)
            .map(|a| a.manifest_url.clone())
            .collect();
        format!(":a={}", &crate::cache::md5_hex(&sig.join("|"))[..8])
    } else {
        String::new()
    };
    let cache_key = format!(
        "streams:{}:{id}:{season}:{episode}:s={}:b={sib_hash}{addons_hash}",
        provider.cache_key(),
        u8::from(resolved_is_series),
    );
    let payload = if let Some(cached) = state
        .cache
        .get_json::<CachedStreamsPayload>(&cache_key)
        .await
    {
        cached
    } else {
        let (releases, warning) = match provider {
            ProviderKind::MovieBox => {
                let list =
                    ReleaseProvider::episode_streams(&state.service.client, id, season, episode)
                        .await
                        .map_err(|e| ApiError::upstream(e.user_message(provider)))?;
                (list, None)
            }
            ProviderKind::FourKHdHub => {
                let client = state
                    .service
                    .fourk_client
                    .as_ref()
                    .ok_or_else(|| ApiError::upstream("4KHDHub unavailable"))?;
                let list = ReleaseProvider::episode_streams(client, id, season, episode)
                    .await
                    .map_err(|e| ApiError::upstream(e.user_message(provider)))?;
                (list, None)
            }
            ProviderKind::Dramachi => {
                let list = ReleaseProvider::episode_streams(
                    &state.service.dramachi_client,
                    id,
                    season,
                    episode,
                )
                .await
                .map_err(|e| ApiError::upstream(e.user_message(provider)))?;
                (list, None)
            }
            ProviderKind::BdixCircleFtp => {
                let list = ReleaseProvider::episode_streams(
                    &state.service.circleftp_client,
                    id,
                    season,
                    episode,
                )
                .await
                .map_err(|e| ApiError::upstream(e.user_message(provider)))?;
                (list, None)
            }
            ProviderKind::Addons => {
                let addons = state.load_addons();
                let (list, blocked) = aggregate_streams(
                    &state.service.addon_client,
                    &addons,
                    id,
                    season,
                    episode,
                    resolved_is_series,
                )
                .await;
                let warn = if !blocked.is_empty() {
                    Some(format!(
                        "Some addons returned filtered streams: {}",
                        blocked.join(", ")
                    ))
                } else {
                    None
                };
                (list, warn)
            }
            ProviderKind::BdixDhakaFlix => {
                let list = ReleaseProvider::episode_streams(
                    &state.service.dhakaflix_client,
                    id,
                    season,
                    episode,
                )
                .await
                .map_err(|e| ApiError::upstream(e.user_message(provider)))?;
                (list, None)
            }
        };

        let mut resource_id_for_subs = String::new();
        let mut mirror_headers: Vec<(String, String)> = Vec::new();
        for rel in &releases {
            if resource_id_for_subs.is_empty()
                && let Some(rid) = &rel.resource_id
            {
                resource_id_for_subs = rid.clone();
            }
            if mirror_headers.is_empty()
                && let Some(m) = rel.mirrors.first()
            {
                mirror_headers = m.headers.clone();
            }
        }

        let mut subtitles = Vec::new();
        if provider == ProviderKind::MovieBox
            && !resource_id_for_subs.is_empty()
            && let Ok(caps) = state
                .service
                .get_ext_captions(id, &resource_id_for_subs, sibling_ids, season, episode)
                .await
        {
            for cap in caps {
                let ext = moviebox_tui::service::subtitle_extension_from_url(&cap.url).to_string();
                let sub_id = make_relay_key(&format!("sub::{}", cap.url));
                subtitles.push(CachedSubtitleEntry {
                    id: sub_id,
                    name: cap.name,
                    url: cap.url,
                    format: ext,
                    headers: mirror_headers.clone(),
                });
            }
        }

        let fresh = CachedStreamsPayload {
            releases,
            subtitles,
            warning,
        };
        if !fresh.releases.is_empty() {
            let ttl = if has_signed_mirror_or_headers(&fresh.releases) {
                120
            } else {
                600
            };
            state.cache.set_json(&cache_key, &fresh, ttl).await;
        }
        fresh
    };

    let mut stream_dtos = Vec::with_capacity(payload.releases.len());
    let mut skipped_preview_samples = 0usize;
    for (idx, rel) in payload.releases.iter().enumerate() {
        let first_mirror = rel.mirrors.first();
        let direct_url = first_mirror.map(|m| m.resolver_url.as_str()).unwrap_or("");
        if direct_url.to_ascii_lowercase().contains("/preview/") {
            skipped_preview_samples += 1;
            continue;
        }

        let release_key = make_relay_key(&format!(
            "{}::{}::{}::{}::{}::{}",
            provider.cache_key(),
            id,
            season,
            episode,
            idx,
            direct_url
        ));

        state
            .release_registry
            .register(RegisteredRelease {
                key: release_key.clone(),
                subject_id: id.to_string(),
                title: rel.filename.clone(),
                season,
                episode,
                release: rel.clone(),
            })
            .await;

        let requires_resolve = provider == ProviderKind::FourKHdHub;
        let relay_url = if !requires_resolve && !direct_url.is_empty() {
            let target_host = extract_host_authority(direct_url);
            let mut allowed_hosts = HashSet::new();
            if let Some(h) = target_host.clone() {
                allowed_hosts.insert(h);
            }
            let r_key = make_relay_key(&format!("stream::{direct_url}"));
            let raw_headers = first_mirror.map(|m| m.headers.clone()).unwrap_or_default();
            let headers = crate::relay::normalize_stream_headers(
                provider == ProviderKind::MovieBox,
                direct_url,
                &raw_headers,
            );
            state
                .relay_registry
                .register(RelayEntry {
                    key: r_key.clone(),
                    initial_url: direct_url.to_string(),
                    target_host,
                    headers,
                    max_height: Some(rel.resolution_u64()).filter(|&h| h > 0),
                    allowed_hosts,
                })
                .await;
            to_relay_url(&r_key, direct_url)
        } else {
            None
        };

        let is_preview_sample = false;
        stream_dtos.push(StreamOptionDto {
            release_key,
            provider: provider.cache_key().to_string(),
            filename: rel.filename.clone(),
            quality: rel
                .quality
                .clone()
                .unwrap_or_else(|| format!("{}p", rel.resolution_u64())),
            codec: rel.codec.clone(),
            language: rel.language.clone(),
            size_bytes: rel.size_bytes,
            source_label: rel.source_label().to_string(),
            is_preview_sample,
            requires_resolve,
            relay_url,
        });
    }

    let mut subtitle_dtos = Vec::with_capacity(payload.subtitles.len());
    for sub in payload.subtitles {
        state
            .subtitle_registry
            .register(SubtitleEntry {
                id: sub.id.clone(),
                name: sub.name.clone(),
                url: sub.url,
                format: sub.format.clone(),
                headers: sub.headers,
                embedded_sub_index: None,
                raw_content: None,
                vtt_content: None,
            })
            .await;
        let ass_url = matches!(sub.format.as_str(), "ass" | "ssa")
            .then(|| format!("/api/subtitles/{}.{}", sub.id, sub.format));
        subtitle_dtos.push(SubtitleOptionDto {
            vtt_url: format!("/api/subtitles/{}.vtt", sub.id),
            id: sub.id,
            name: sub.name,
            format: sub.format,
            ass_url,
        });
    }

    let warning = if stream_dtos.is_empty() && skipped_preview_samples > 0 {
        Some(
            "Full stream is not available from this source yet (only a short preview exists). Try switching to 4KHDHub."
                .to_string(),
        )
    } else {
        payload.warning
    };

    Ok(StreamsResponse {
        streams: stream_dtos,
        subtitles: subtitle_dtos,
        warning,
    })
}

async fn title_streams(
    State(state): State<Arc<AppState>>,
    Path((provider_str, id)): Path<(String, String)>,
    Query(q): Query<StreamsQuery>,
) -> Result<Json<StreamsResponse>, ApiError> {
    let provider = parse_provider(&provider_str);
    let season = q.season.unwrap_or(0);
    let episode = q.episode.unwrap_or(if season > 0 { 1 } else { 0 });
    let sibs: Vec<String> = q
        .sibling_ids
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let resp = load_streams_cached(&state, provider, &id, season, episode, &sibs, q.is_series).await?;
    Ok(Json(resp))
}
