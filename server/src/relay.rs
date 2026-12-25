use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::StreamExt;
use tokio::sync::Notify;

use crate::security::{read_body_limited, sanitize_header_value, validate_outbound_url};
use crate::state::{ApiError, AppState, RelayEntry, SegmentCache};

const DASH_RANGE_CHUNK_BYTES: usize = 95 * 1024;
const MAX_SEGMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_POSTER_BYTES: usize = 8 * 1024 * 1024;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/poster-proxy", get(poster_proxy))
        .route("/api/relay/{key}/{*tail}", get(relay_stream))
}

pub fn extract_host_authority(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    match parsed.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host.to_string()),
    }
}

pub const PLAYER_USER_AGENT: &str = "VLC/3.0.23 LibVLC/3.0.23";
pub const MOBILE_APP_USER_AGENT: &str = "okhttp/4.12.0";

pub fn is_manifest_stream_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".mpd") || lower.ends_with(".m3u8")
}

pub fn is_hakunaymatata_host(url: &str) -> bool {
    extract_host_authority(url)
        .map(|auth| {
            let host = auth.split(':').next().unwrap_or("").to_ascii_lowercase();
            host == "hakunaymatata.com" || host.ends_with(".hakunaymatata.com")
        })
        .unwrap_or(false)
}

/// Strip Referer and Desktop Chrome UA on direct non-manifest MovieBox CDN URLs
/// (`bcdn*.hakunaymatata.com` rejects Chrome UA with HTTP 428 and Referer with HTTP 429).
pub fn normalize_stream_headers(
    is_moviebox: bool,
    url: &str,
    headers: &[(String, String)],
) -> Vec<(String, String)> {
    let direct_moviebox =
        (is_moviebox || is_hakunaymatata_host(url)) && !is_manifest_stream_url(url);

    let mut out: Vec<(String, String)> = Vec::with_capacity(headers.len() + 1);
    for (k, v) in headers {
        if direct_moviebox && k.eq_ignore_ascii_case("referer") {
            continue;
        }
        if direct_moviebox
            && k.eq_ignore_ascii_case("user-agent")
            && (v.contains("Chrome/") || v.starts_with("Mozilla/"))
        {
            continue;
        }
        out.push((sanitize_header_value(k), sanitize_header_value(v)));
    }

    if !out.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        let default_ua = if direct_moviebox {
            PLAYER_USER_AGENT
        } else {
            moviebox_tui::net::DEFAULT_BROWSER_USER_AGENT
        };
        out.push(("User-Agent".to_string(), default_ua.to_string()));
    }
    out
}

pub fn should_forward_header(forward_all: bool, name: &str) -> bool {
    forward_all
        || name.eq_ignore_ascii_case("user-agent")
        || name.eq_ignore_ascii_case("referer")
}

pub fn is_valid_http_url(raw: &str) -> bool {
    url::Url::parse(raw.trim())
        .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
        .unwrap_or(false)
}

pub fn make_relay_key(seed: &str) -> String {
    let digest = md5::Md5::digest_str_hex(seed);
    digest[..12].to_string()
}

trait Md5HexExt {
    fn digest_str_hex(input: &str) -> String;
}

impl Md5HexExt for md5::Md5 {
    fn digest_str_hex(input: &str) -> String {
        use md5::Digest;
        let mut h = md5::Md5::new();
        h.update(input.as_bytes());
        let res = h.finalize();
        res.iter().map(|b| format!("{b:02x}")).collect()
    }
}

pub fn to_relay_url(key: &str, upstream_url: &str) -> Option<String> {
    let parsed = url::Url::parse(upstream_url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let scheme = parsed.scheme();
    let authority = extract_host_authority(upstream_url)?;
    let path = parsed.path().trim_start_matches('/');
    let mut base = format!("/api/relay/{key}/{scheme}/{authority}/{path}");
    if let Some(q) = parsed.query() {
        base.push('?');
        base.push_str(q);
    }
    Some(base)
}

#[derive(serde::Deserialize)]
struct PosterQuery {
    url: String,
}

async fn poster_proxy(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PosterQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let raw_url = query.url.trim();
    validate_outbound_url(raw_url, state.allow_private_net)
        .await
        .map_err(ApiError::bad_request)?;

    if let Some((ct, bytes)) = state.poster_cache.read().await.get(raw_url) {
        let mut resp = Response::new(Body::from(bytes));
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&ct).unwrap_or_else(|_| HeaderValue::from_static("image/jpeg")),
        );
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=86400"),
        );
        return Ok(resp);
    }

    let resp = state
        .http
        .get(raw_url)
        .header(
            header::USER_AGENT,
            moviebox_tui::net::DEFAULT_BROWSER_USER_AGENT,
        )
        .send()
        .await
        .map_err(|e| ApiError::upstream(format!("Poster fetch failed: {e}")))?;

    validate_outbound_url(resp.url().as_str(), state.allow_private_net)
        .await
        .map_err(ApiError::bad_request)?;

    if !resp.status().is_success() {
        return Err(ApiError::upstream(format!(
            "Poster server returned {}",
            resp.status()
        )));
    }

    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.starts_with("image/"))
        .unwrap_or("image/jpeg")
        .to_string();

    let data = read_body_limited(resp, MAX_POSTER_BYTES)
        .await
        .map_err(ApiError::bad_request)?;

    state
        .poster_cache
        .write()
        .await
        .insert(raw_url.to_string(), ct.clone(), data.clone());

    let mut out = Response::new(Body::from(data));
    out.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ct).unwrap_or_else(|_| HeaderValue::from_static("image/jpeg")),
    );
    out.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    Ok(out)
}

async fn relay_stream(
    State(state): State<Arc<AppState>>,
    Path((key, _tail)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
    req_headers: HeaderMap,
) -> Result<Response, ApiError> {
    let entry = state
        .relay_registry
        .get(&key)
        .await
        .ok_or_else(|| ApiError::not_found("Unknown or expired stream relay key"))?;

    let prefix = format!("/api/relay/{key}/");
    let raw_pq = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("");
    let target_url = parse_relay_target_url(raw_pq, &prefix)
        .ok_or_else(|| ApiError::bad_request("Malformed relay target path"))?;

    validate_outbound_url(&target_url, state.allow_private_net)
        .await
        .map_err(ApiError::bad_request)?;

    let upstream_host = extract_host_authority(&target_url);
    if !entry.allowed_hosts.is_empty() {
        let allowed = upstream_host.as_deref().is_some_and(|h| {
            entry.allowed_hosts.iter().any(|a| a.eq_ignore_ascii_case(h))
                || entry
                    .target_host
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(h))
        });
        if !allowed {
            return Err(ApiError::bad_request(
                "Relay target host is not allowed for this stream",
            ));
        }
    }

    let range_header = req_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let forward_all = entry.target_host.as_deref().is_some()
        && entry
            .target_host
            .as_deref()
            .zip(upstream_host.as_deref())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));

    let path_lower = target_url
        .split(['?', '#'])
        .next()
        .unwrap_or(&target_url)
        .to_ascii_lowercase();

    if path_lower.ends_with(".mpd") || path_lower.ends_with(".m3u8") {
        return serve_manifest(&state, &entry, &target_url, forward_all).await;
    }

    if path_lower.ends_with(".m4s") {
        return serve_m4s_segment(
            &state,
            &entry,
            &target_url,
            range_header.as_deref(),
            forward_all,
        )
        .await;
    }

    stream_direct_upstream(
        &state,
        &entry,
        &target_url,
        range_header.as_deref(),
        forward_all,
    )
    .await
}

fn parse_relay_target_url(path_and_query: &str, prefix: &str) -> Option<String> {
    let rest = path_and_query.strip_prefix(prefix)?;
    if let Some(after) = rest.strip_prefix("https/") {
        Some(format!("https://{after}"))
    } else {
        rest.strip_prefix("http/")
            .map(|after| format!("http://{after}"))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedManifest {
    ct: String,
    final_url: String,
    raw_text: String,
}

fn is_vod_manifest(url_lower: &str, raw_text: &str) -> bool {
    if url_lower.ends_with(".mpd") || raw_text.contains("<MPD") {
        let lower_body = raw_text.to_ascii_lowercase();
        !lower_body.contains("type=\"dynamic\"") && !lower_body.contains("type='dynamic'")
    } else {
        raw_text.contains("#EXT-X-ENDLIST")
    }
}

async fn serve_manifest(
    state: &AppState,
    entry: &Arc<RelayEntry>,
    target_url: &str,
    forward_all: bool,
) -> Result<Response, ApiError> {
    let manifest_key = format!("manifest:{}", crate::cache::md5_hex(target_url));
    let (ct, final_url, raw_text) = if let Some(cached) = state
        .cache
        .get_json::<CachedManifest>(&manifest_key)
        .await
    {
        (cached.ct, cached.final_url, cached.raw_text)
    } else {
        let mut req = state.http.get(target_url);
        for (name, val) in &entry.headers {
            if should_forward_header(forward_all, name) {
                req = req.header(name.as_str(), val.as_str());
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| ApiError::upstream(format!("Manifest request failed: {e}")))?;

        let final_url = resp.url().to_string();
        validate_outbound_url(&final_url, state.allow_private_net)
            .await
            .map_err(ApiError::bad_request)?;

        let status = resp.status();
        if !status.is_success() {
            return Err(ApiError::upstream(format!(
                "Upstream manifest returned HTTP {status}"
            )));
        }

        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(if final_url.contains(".mpd") {
                "application/dash+xml"
            } else {
                "application/vnd.apple.mpegurl"
            })
            .to_string();

        let raw_bytes = read_body_limited(resp, MAX_MANIFEST_BYTES)
            .await
            .map_err(|e| ApiError::upstream(format!("Manifest body error: {e}")))?;
        let raw_text = String::from_utf8_lossy(&raw_bytes).into_owned();

        let fetched_lower = final_url
            .split(['?', '#'])
            .next()
            .unwrap_or(&final_url)
            .to_ascii_lowercase();
        if is_vod_manifest(&fetched_lower, &raw_text) {
            state
                .cache
                .set_json(
                    &manifest_key,
                    &CachedManifest {
                        ct: ct.clone(),
                        final_url: final_url.clone(),
                        raw_text: raw_text.clone(),
                    },
                    600,
                )
                .await;
        }
        (ct, final_url, raw_text)
    };

    let lower = final_url
        .split(['?', '#'])
        .next()
        .unwrap_or(&final_url)
        .to_ascii_lowercase();

    // Emit origin-relative relay URLs so playback works behind reverse proxies and any host/port.
    let rewritten = if lower.ends_with(".mpd") || raw_text.contains("<MPD") {
        rewrite_dash_manifest(&raw_text, entry, "")
    } else {
        rewrite_hls_manifest(&raw_text, &final_url, entry, "")
    };

    let mut out = Response::new(Body::from(rewritten));
    *out.status_mut() = StatusCode::OK;
    out.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ct)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    out.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    Ok(out)
}

pub fn rewrite_dash_manifest(manifest: &str, entry: &RelayEntry, relay_origin: &str) -> String {
    let mut hosts: HashSet<String> = entry.allowed_hosts.clone();
    if let Some(h) = entry.target_host.as_ref() {
        hosts.insert(h.clone());
    }
    let mut out = manifest.to_string();
    for host in hosts {
        let https_prefix = format!("https://{host}/");
        let http_prefix = format!("http://{host}/");
        let proxy_https = format!("{relay_origin}/api/relay/{}/https/{host}/", entry.key);
        let proxy_http = format!("{relay_origin}/api/relay/{}/http/{host}/", entry.key);
        out = out
            .replace(&https_prefix, &proxy_https)
            .replace(&http_prefix, &proxy_http);
    }
    out
}

pub fn rewrite_hls_manifest(
    manifest: &str,
    base_url: &str,
    entry: &RelayEntry,
    relay_origin: &str,
) -> String {
    let base_parsed = url::Url::parse(base_url).ok();
    let mut lines_out = Vec::new();
    for raw_line in manifest.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            lines_out.push(String::new());
            continue;
        }
        if trimmed.starts_with('#') {
            let rewritten_tag =
                rewrite_m3u8_uri_attributes(trimmed, base_parsed.as_ref(), &entry.key, relay_origin);
            lines_out.push(rewritten_tag);
            continue;
        }
        let resolved = base_parsed
            .as_ref()
            .and_then(|b| b.join(trimmed).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| trimmed.to_string());
        if let Some(relayed) = to_relay_url(&entry.key, &resolved) {
            lines_out.push(format!("{relay_origin}{relayed}"));
        } else {
            lines_out.push(trimmed.to_string());
        }
    }
    let mut result = lines_out.join("\n");
    if manifest.ends_with('\n') {
        result.push('\n');
    }
    result
}

fn rewrite_m3u8_uri_attributes(
    line: &str,
    base_url: Option<&url::Url>,
    key: &str,
    relay_origin: &str,
) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(pos) = rest.find("URI=\"") {
        out.push_str(&rest[..pos + 5]);
        let after_quote = &rest[pos + 5..];
        if let Some(end_quote) = after_quote.find('"') {
            let raw_uri = &after_quote[..end_quote];
            let resolved = base_url
                .and_then(|b| b.join(raw_uri).ok())
                .map(|u| u.to_string())
                .unwrap_or_else(|| raw_uri.to_string());
            if let Some(relayed) = to_relay_url(key, &resolved) {
                out.push_str(&format!("{relay_origin}{relayed}"));
            } else {
                out.push_str(raw_uri);
            }
            out.push('"');
            rest = &after_quote[end_quote + 1..];
        } else {
            out.push_str(after_quote);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

enum SegmentFetchResult {
    Complete(reqwest::StatusCode, String, bytes::Bytes),
    TooLargePassThrough,
}

async fn serve_m4s_segment(
    state: &AppState,
    entry: &Arc<RelayEntry>,
    target_url: &str,
    range_header: Option<&str>,
    forward_all: bool,
) -> Result<Response, ApiError> {
    let outcome = fetch_or_get_segment(
        &state.relay_registry.segment_cache,
        &state.http,
        target_url,
        &entry.headers,
        forward_all,
        state.allow_private_net,
    )
    .await
    .map_err(|e| ApiError::upstream(format!("Segment fetch failed: {e}")))?;

    let (status, ct, data) = match outcome {
        SegmentFetchResult::TooLargePassThrough => {
            return stream_direct_upstream(state, entry, target_url, range_header, forward_all)
                .await;
        }
        SegmentFetchResult::Complete(s, ct, d) => (s, ct, d),
    };

    if let Some(range_str) = range_header
        && status.is_success()
    {
        match parse_byte_range_request(range_str, data.len()) {
            RangeRequest::Satisfiable(start, end) => {
                let slice = data.slice(start..=end);
                let mut resp = Response::new(Body::from(slice));
                *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(&ct)
                        .unwrap_or_else(|_| HeaderValue::from_static("video/iso.segment")),
                );
                resp.headers_mut()
                    .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                let cr = format!("bytes {start}-{end}/{}", data.len());
                if let Ok(val) = HeaderValue::from_str(&cr) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                return Ok(resp);
            }
            RangeRequest::Unsatisfiable => {
                let mut resp = Response::new(Body::empty());
                *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                let cr = format!("bytes */{}", data.len());
                if let Ok(val) = HeaderValue::from_str(&cr) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, val);
                }
                return Ok(resp);
            }
            RangeRequest::Ignore => {}
        }
    }

    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK);
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&ct)
            .unwrap_or_else(|_| HeaderValue::from_static("video/iso.segment")),
    );
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    Ok(resp)
}

async fn stream_direct_upstream(
    state: &AppState,
    entry: &Arc<RelayEntry>,
    target_url: &str,
    range_header: Option<&str>,
    forward_all: bool,
) -> Result<Response, ApiError> {
    let mut req = state.stream_http.get(target_url);
    if let Some(r) = range_header {
        req = req.header(header::RANGE.as_str(), sanitize_header_value(r));
    }
    let mut has_ua = false;
    for (k, v) in &entry.headers {
        if should_forward_header(forward_all, k) {
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            req = req.header(k.as_str(), v.as_str());
        }
    }
    if !has_ua {
        let fallback_ua =
            if is_hakunaymatata_host(target_url) && !is_manifest_stream_url(target_url) {
                PLAYER_USER_AGENT
            } else {
                moviebox_tui::net::DEFAULT_BROWSER_USER_AGENT
            };
        req = req.header(header::USER_AGENT.as_str(), fallback_ua);
    }

    let upstream_resp = req
        .send()
        .await
        .map_err(|e| ApiError::upstream(format!("Stream upstream failed: {e}")))?;

    validate_outbound_url(upstream_resp.url().as_str(), state.allow_private_net)
        .await
        .map_err(ApiError::bad_request)?;

    let status = StatusCode::from_u16(upstream_resp.status().as_u16())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    if status.is_client_error() || status.is_server_error() {
        log::warn!(
            "relay upstream error HTTP {} for {}",
            status.as_u16(),
            moviebox_tui::logging::sanitize_url(target_url)
        );
    }

    let mut out_headers = HeaderMap::new();
    for hdr_name in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(val) = upstream_resp.headers().get(&hdr_name)
            && let Ok(hn) = HeaderName::from_bytes(hdr_name.as_str().as_bytes())
            && let Ok(hv) = HeaderValue::from_bytes(val.as_bytes())
        {
            out_headers.insert(hn, hv);
        }
    }

    let byte_stream = upstream_resp
        .bytes_stream()
        .map(|res| res.map_err(std::io::Error::other));
    let mut resp = Response::new(Body::from_stream(byte_stream));
    *resp.status_mut() = status;
    *resp.headers_mut() = out_headers;
    Ok(resp)
}

struct InFlightGuard {
    cache: Arc<SegmentCache>,
    url: String,
    notify: Arc<Notify>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut lock) = self.cache.in_flight.lock() {
            lock.remove(&self.url);
        }
        self.notify.notify_waiters();
    }
}

async fn fetch_or_get_segment(
    cache: &Arc<SegmentCache>,
    client: &reqwest::Client,
    url: &str,
    auth_headers: &[(String, String)],
    forward_all: bool,
    allow_private_net: bool,
) -> Result<SegmentFetchResult, String> {
    if let Some((ct, data)) = cache.get(url) {
        return Ok(SegmentFetchResult::Complete(reqwest::StatusCode::OK, ct, data));
    }

    let (is_owner, notify, notified_fut) = match cache.in_flight.lock() {
        Ok(mut lock) => {
            if let Some(existing) = lock.get(url) {
                let n = Arc::clone(existing);
                (false, Arc::clone(&n), Some(n.notified_owned()))
            } else {
                let n = Arc::new(Notify::new());
                lock.insert(url.to_string(), Arc::clone(&n));
                (true, n, None)
            }
        }
        Err(_) => (true, Arc::new(Notify::new()), None),
    };

    if let Some(fut) = notified_fut {
        let _ = tokio::time::timeout(Duration::from_secs(15), fut).await;
        if let Some((ct, data)) = cache.get(url) {
            return Ok(SegmentFetchResult::Complete(reqwest::StatusCode::OK, ct, data));
        }
    }

    let _guard = if is_owner {
        Some(InFlightGuard {
            cache: Arc::clone(cache),
            url: url.to_string(),
            notify,
        })
    } else {
        None
    };

    let outcome = fetch_m4s_chunked(client, url, auth_headers, forward_all, allow_private_net)
        .await?;
    if let SegmentFetchResult::Complete(status, ref ct, ref data) = outcome
        && status.is_success()
        && !data.is_empty()
        && data.len() <= MAX_SEGMENT_BYTES
    {
        cache.insert(url.to_string(), ct.clone(), data.clone());
    }
    Ok(outcome)
}

async fn fetch_m4s_chunked(
    client: &reqwest::Client,
    url: &str,
    auth_headers: &[(String, String)],
    forward_all: bool,
    allow_private_net: bool,
) -> Result<SegmentFetchResult, String> {
    let first_end = DASH_RANGE_CHUNK_BYTES - 1;
    let mut req = client
        .get(url)
        .header("Range", format!("bytes=0-{first_end}"));
    for (k, v) in auth_headers {
        if should_forward_header(forward_all, k) {
            req = req.header(k.as_str(), v.as_str());
        }
    }

    let res = req.send().await.map_err(|e| format!("HTTP error: {e}"))?;
    validate_outbound_url(res.url().as_str(), allow_private_net).await?;
    let status = res.status();
    let content_type = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("video/iso.segment")
        .to_string();

    if status == reqwest::StatusCode::OK {
        if res
            .content_length()
            .is_some_and(|cl| cl > MAX_SEGMENT_BYTES as u64)
        {
            return Ok(SegmentFetchResult::TooLargePassThrough);
        }
        return match read_body_limited(res, MAX_SEGMENT_BYTES).await {
            Ok(body) => Ok(SegmentFetchResult::Complete(
                reqwest::StatusCode::OK,
                content_type,
                body,
            )),
            Err(err) if err.contains("exceeds limit") => {
                Ok(SegmentFetchResult::TooLargePassThrough)
            }
            Err(err) => Err(err),
        };
    }

    if status != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("Upstream segment returned HTTP {status}"));
    }

    let first_etag = res
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let content_range = res
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "Missing Content-Range on 206 segment response".to_string())?;
    let (cr_start, cr_end, total_len) = parse_content_range(content_range)
        .ok_or_else(|| format!("Malformed Content-Range header: {content_range}"))?;
    if cr_start != 0 {
        return Err(format!(
            "Unexpected Content-Range start {cr_start} on initial segment chunk"
        ));
    }
    if total_len > MAX_SEGMENT_BYTES {
        return Ok(SegmentFetchResult::TooLargePassThrough);
    }
    let expected_first_len = cr_end - cr_start + 1;

    let first_bytes = read_body_limited(res, expected_first_len).await?;
    if first_bytes.len() != expected_first_len {
        return Err(format!(
            "Initial chunk length mismatch (got {}, expected {expected_first_len})",
            first_bytes.len()
        ));
    }
    if first_bytes.len() == total_len {
        return Ok(SegmentFetchResult::Complete(
            reqwest::StatusCode::OK,
            content_type,
            first_bytes,
        ));
    }

    let mut combined = Vec::with_capacity(total_len);
    combined.extend_from_slice(&first_bytes);

    let mut ranges = Vec::new();
    let mut offset = first_bytes.len();
    while offset < total_len {
        let end = (offset + DASH_RANGE_CHUNK_BYTES - 1).min(total_len - 1);
        ranges.push((offset, end));
        offset = end + 1;
    }

    let mut chunk_stream = futures::stream::iter(ranges)
        .map(|(start, end)| {
            let etag_ref = first_etag.clone();
            async move {
                let mut r = client
                    .get(url)
                    .header("Range", format!("bytes={start}-{end}"));
                for (k, v) in auth_headers {
                    if should_forward_header(forward_all, k) {
                        r = r.header(k.as_str(), v.as_str());
                    }
                }
                let part_res = r.send().await.map_err(|e| format!("Chunk HTTP error: {e}"))?;
                validate_outbound_url(part_res.url().as_str(), allow_private_net).await?;
                if part_res.status() != reqwest::StatusCode::PARTIAL_CONTENT {
                    return Err(format!(
                        "Chunk range bytes={start}-{end} returned HTTP {}",
                        part_res.status()
                    ));
                }
                let part_etag = part_res
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string());
                if part_etag != etag_ref {
                    return Err("ETag changed across ranged segment chunks".to_string());
                }
                let part_cr = part_res
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| "Missing Content-Range on chunk 206 response".to_string())?;
                let (p_start, p_end, p_total) = parse_content_range(part_cr)
                    .ok_or_else(|| format!("Malformed chunk Content-Range: {part_cr}"))?;
                if p_start != start || p_end != end || p_total != total_len {
                    return Err(format!(
                        "Chunk Content-Range mismatch: got {p_start}-{p_end}/{p_total}, expected {start}-{end}/{total_len}"
                    ));
                }
                let expected_len = end - start + 1;
                let chunk = read_body_limited(part_res, expected_len).await?;
                if chunk.len() != expected_len {
                    return Err(format!(
                        "Chunk length mismatch: got {}, expected {expected_len}",
                        chunk.len()
                    ));
                }
                Ok::<bytes::Bytes, String>(chunk)
            }
        })
        .buffered(4);

    while let Some(res) = chunk_stream.next().await {
        let chunk = res?;
        combined.extend_from_slice(&chunk);
    }

    if combined.len() != total_len {
        return Err(format!(
            "Assembled segment length mismatch: got {}, expected {total_len}",
            combined.len()
        ));
    }

    Ok(SegmentFetchResult::Complete(
        reqwest::StatusCode::OK,
        content_type,
        bytes::Bytes::from(combined),
    ))
}

fn parse_content_range(header_val: &str) -> Option<(usize, usize, usize)> {
    let rest = header_val.trim().strip_prefix("bytes ")?;
    let (range_part, total_str) = rest.split_once('/')?;
    let (start_str, end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<usize>().ok()?;
    let end = end_str.trim().parse::<usize>().ok()?;
    let total = total_str.trim().parse::<usize>().ok()?;
    if start <= end && end < total {
        Some((start, end, total))
    } else {
        None
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RangeRequest {
    Ignore,
    Satisfiable(usize, usize),
    Unsatisfiable,
}

fn parse_byte_range_request(header_val: &str, total: usize) -> RangeRequest {
    let Some(spec) = header_val.trim().strip_prefix("bytes=") else {
        return RangeRequest::Ignore;
    };
    if spec.contains(',') {
        return RangeRequest::Ignore;
    }
    let Some((start_str, end_str)) = spec.split_once('-') else {
        return RangeRequest::Unsatisfiable;
    };
    let s_trim = start_str.trim();
    let e_trim = end_str.trim();

    if s_trim.is_empty() {
        // Suffix byte range: bytes=-N
        let Ok(suffix) = e_trim.parse::<usize>() else {
            return RangeRequest::Unsatisfiable;
        };
        if suffix == 0 || total == 0 {
            return RangeRequest::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeRequest::Satisfiable(start, total - 1);
    }

    let Ok(start) = s_trim.parse::<usize>() else {
        return RangeRequest::Unsatisfiable;
    };
    if total == 0 || start >= total {
        return RangeRequest::Unsatisfiable;
    }
    let end = if e_trim.is_empty() {
        total - 1
    } else {
        let Ok(parsed_end) = e_trim.parse::<usize>() else {
            return RangeRequest::Unsatisfiable;
        };
        if parsed_end < start {
            return RangeRequest::Unsatisfiable;
        }
        parsed_end.min(total - 1)
    };
    RangeRequest::Satisfiable(start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_dash_and_hls_urls_cleanly() {
        let entry = RelayEntry {
            key: "abc123".to_string(),
            initial_url: "https://cdn.example.com/v1/index.mpd".to_string(),
            target_host: Some("cdn.example.com".to_string()),
            headers: vec![],
            max_height: None,
            allowed_hosts: ["cdn.example.com".to_string()].into_iter().collect(),
        };

        let mpd = r#"<MPD><BaseURL>https://cdn.example.com/v1/</BaseURL></MPD>"#;
        let rewritten = rewrite_dash_manifest(mpd, &entry, "");
        assert!(rewritten.contains("/api/relay/abc123/https/cdn.example.com/v1/"));

        let hls = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.example.com/key.bin\"\nseg01.ts\n";
        let rew_hls = rewrite_hls_manifest(
            hls,
            "https://redirected.example.com/v2/index.m3u8",
            &entry,
            "",
        );
        assert!(rew_hls.contains("URI=\"/api/relay/abc123/https/cdn.example.com/key.bin\""));
        assert!(rew_hls.contains("/api/relay/abc123/https/redirected.example.com/v2/seg01.ts"));
    }

    #[test]
    fn parses_content_range_and_byte_ranges_including_suffix_and_416() {
        assert_eq!(parse_content_range("bytes 0-99/1000"), Some((0, 99, 1000)));
        assert_eq!(parse_content_range("bytes 100-50/1000"), None);
        assert_eq!(parse_content_range("bytes 0-1000/1000"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);

        assert_eq!(
            parse_byte_range_request("bytes=0-9", 100),
            RangeRequest::Satisfiable(0, 9)
        );
        assert_eq!(
            parse_byte_range_request("bytes=90-", 100),
            RangeRequest::Satisfiable(90, 99)
        );
        assert_eq!(
            parse_byte_range_request("bytes=-10", 100),
            RangeRequest::Satisfiable(90, 99)
        );
        assert_eq!(
            parse_byte_range_request("bytes=-500", 100),
            RangeRequest::Satisfiable(0, 99)
        );
        assert_eq!(
            parse_byte_range_request("bytes=-0", 100),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range_request("bytes=100-120", 100),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range_request("bytes=20-10", 100),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range_request("bytes=0-1,2-3", 100),
            RangeRequest::Ignore
        );
    }
}
