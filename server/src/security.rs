use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::BytesMut;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::state::AppState;

const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Validates a single path segment / filename against traversal and null-byte injection.
pub fn is_safe_filename(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.trim().is_empty()
        && raw != "."
        && !raw.contains("..")
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.contains('\0')
}

/// Strips CR, LF, and NUL characters to prevent header injection.
pub fn sanitize_header_value(raw: &str) -> String {
    raw.replace(['\r', '\n', '\0'], "")
}

/// Returns true if an IP address targets loopback, private, link-local/metadata,
/// unspecified, multicast, broadcast, or IPv4-mapped equivalents.
pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || octets[0] == 0
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            if !v6.is_loopback()
                && !v6.is_unspecified()
                && let Some(compat) = v6.to_ipv4()
            {
                return is_disallowed_ip(IpAddr::V4(compat));
            }
            let first = v6.segments()[0];
            let is_unique_local = (first & 0xfe00) == 0xfc00;
            let is_link_local = (first & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_unique_local
                || is_link_local
        }
    }
}

/// Validates an outbound HTTP(S) URL, rejecting non-HTTP schemes, empty hosts,
/// and private/loopback/metadata destinations unless `allow_private` is true.
pub async fn validate_outbound_url(raw: &str, allow_private: bool) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|e| format!("Invalid URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Only http and https URLs are allowed".to_string());
    }
    if parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .is_none()
    {
        return Err("URL must contain a non-empty host".to_string());
    }

    if allow_private {
        return Ok(parsed);
    }

    match parsed.host() {
        Some(url::Host::Ipv4(v4)) => {
            if is_disallowed_ip(IpAddr::V4(v4)) {
                return Err("Outbound URL targets a disallowed IP address".to_string());
            }
        }
        Some(url::Host::Ipv6(v6)) => {
            if is_disallowed_ip(IpAddr::V6(v6)) {
                return Err("Outbound URL targets a disallowed IP address".to_string());
            }
        }
        Some(url::Host::Domain(domain)) => {
            let norm = domain.trim_end_matches('.').to_ascii_lowercase();
            if norm.is_empty() || norm == "localhost" || norm.ends_with(".localhost") {
                return Err("Outbound URL targets a disallowed host".to_string());
            }
            let port = parsed.port_or_known_default().unwrap_or(80);
            let addrs = tokio::time::timeout(
                DNS_LOOKUP_TIMEOUT,
                tokio::net::lookup_host((domain, port)),
            )
            .await
            .map_err(|_| "DNS lookup timed out for outbound URL".to_string())?
            .map_err(|e| format!("DNS lookup failed for outbound URL: {e}"))?;

            let mut resolved_any = false;
            for addr in addrs {
                resolved_any = true;
                if is_disallowed_ip(addr.ip()) {
                    return Err("Outbound URL resolves to a disallowed IP address".to_string());
                }
            }
            if !resolved_any {
                return Err("Outbound URL did not resolve to any IP address".to_string());
            }
        }
        None => {
            return Err("URL must contain a valid host".to_string());
        }
    }

    Ok(parsed)
}

fn parse_env_allowed_origins() -> Vec<String> {
    std::env::var("MOVIEBOX_ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn is_origin_allowed(origin: &str, extra_origins: &[String]) -> bool {
    let trimmed = origin.trim().trim_end_matches('/');
    if extra_origins.iter().any(|allowed| allowed == trimmed) {
        return true;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "http" {
        return false;
    }
    matches!(parsed.host_str(), Some("127.0.0.1") | Some("localhost"))
}

const SESSION_COOKIE_NAME: &str = "moviebox_session";
const SESSION_COOKIE_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

/// Builds a restrictive CORS layer permitting loopback origins and `MOVIEBOX_ALLOWED_ORIGINS`.
pub fn allowed_cors_layer() -> CorsLayer {
    let extra = Arc::new(parse_env_allowed_origins());
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .map(|raw| is_origin_allowed(raw, &extra))
                .unwrap_or(false)
        }))
        .allow_credentials(true)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::RANGE,
            HeaderName::from_static("x-api-token"),
            HeaderName::from_static("x-client-type"),
            HeaderName::from_static("last-event-id"),
        ])
        .expose_headers([
            header::CONTENT_LENGTH,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
        ])
        .max_age(std::time::Duration::from_secs(600))
}

#[derive(Serialize)]
struct AuthStatusResponse {
    auth_required: bool,
    authenticated: bool,
    token_enabled: bool,
    firebase_project_id: Option<String>,
    viewer: Option<String>,
    cloud_sync_enabled: bool,
    profile: Option<crate::accounts::UserProfileDto>,
}

#[derive(Deserialize)]
struct AuthLoginRequest {
    token: String,
    #[serde(default)]
    guest_user_id: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    client: Option<String>,
}

#[derive(Deserialize)]
struct GuestLoginRequest {
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    client: Option<String>,
}

fn wants_mobile_token(headers: &HeaderMap, client: Option<&str>) -> bool {
    if client.is_some_and(|c| c.eq_ignore_ascii_case("mobile")) {
        return true;
    }
    headers
        .get("x-client-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("mobile"))
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let mut iter = part.trim().splitn(2, '=');
        let name = iter.next()?.trim();
        let value = iter.next()?.trim();
        if name == SESSION_COOKIE_NAME && !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

fn is_https_request(headers: &HeaderMap) -> bool {
    if let Ok(val) = std::env::var("MOVIEBOX_COOKIE_SECURE") {
        match val.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => return true,
            "0" | "false" | "no" => return false,
            _ => {}
        }
    }
    if headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| {
            p.split(',')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("https")
        })
    {
        return true;
    }
    headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.trim().to_ascii_lowercase().starts_with("https://"))
}

fn configured_api_token(state: &AppState) -> Option<&str> {
    state
        .api_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

fn build_session_cookie(value: &str, max_age_secs: u64, secure: bool) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

async fn auth_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Json<AuthStatusResponse> {
    let expected = configured_api_token(&state);
    let required = expected.is_some() || state.accounts.project.is_some();
    let provided = extract_token_from_headers(&headers);
    let admin = expected
        .zip(provided.as_deref())
        .is_some_and(|(a, b)| constant_time_eq(a.as_bytes(), b.as_bytes()));
    let session = match provided {
        Some(ref id) if !admin => state.accounts.resolve_session(&state, id).await,
        _ => None,
    };
    let viewer = session.as_ref().map(|s| s.label.clone());
    let profile = session.map(|s| s.profile);
    Json(AuthStatusResponse {
        auth_required: required,
        authenticated: !required || admin || viewer.is_some(),
        token_enabled: expected.is_some(),
        firebase_project_id: state.accounts.project.clone(),
        viewer,
        cloud_sync_enabled: state.firestore.is_some(),
        profile,
    })
}

async fn auth_firebase(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<AuthLoginRequest>,
) -> Result<Response, crate::state::ApiError> {
    let existing_token = extract_token_from_headers(&headers);
    let current_guest_uid = match existing_token.as_deref() {
        Some(old) => state
            .accounts
            .resolve_session(&state, old)
            .await
            .filter(|s| s.is_guest)
            .map(|s| s.user_id),
        None => None,
    };
    let (id, profile) = state
        .accounts
        .login_with_options(
            &state,
            &payload.token,
            payload.guest_user_id.as_deref(),
            payload.device_id.as_deref(),
            current_guest_uid.as_deref(),
        )
        .await?;
    if let Some(old) = existing_token {
        state.accounts.revoke(&state, &old).await;
    }
    let cookie = build_session_cookie(&id, crate::accounts::TTL, is_https_request(&headers));
    let mut body = serde_json::json!({
        "ok": true,
        "profile": profile,
        "cloud_sync_enabled": state.firestore.is_some()
    });
    if wants_mobile_token(&headers, payload.client.as_deref()) {
        body["session_token"] = serde_json::Value::String(id);
    }
    Ok(([(header::SET_COOKIE, cookie)], Json(body)).into_response())
}

async fn auth_guest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<GuestLoginRequest>,
) -> Result<Response, crate::state::ApiError> {
    let dev = payload
        .device_id
        .as_deref()
        .unwrap_or("")
        .trim();
    let (id, profile) = state.accounts.login_guest(&state, dev).await?;
    if let Some(old) = extract_token_from_headers(&headers) {
        state.accounts.revoke(&state, &old).await;
    }
    let cookie = build_session_cookie(&id, crate::accounts::TTL, is_https_request(&headers));
    let mut body = serde_json::json!({
        "ok": true,
        "profile": profile,
        "cloud_sync_enabled": state.firestore.is_some()
    });
    if wants_mobile_token(&headers, payload.client.as_deref()) {
        body["session_token"] = serde_json::Value::String(id);
    }
    Ok(([(header::SET_COOKIE, cookie)], Json(body)).into_response())
}

async fn auth_link(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<AuthLoginRequest>,
) -> Result<Json<serde_json::Value>, crate::state::ApiError> {
    let tok = extract_token_from_headers(&headers)
        .ok_or_else(|| crate::state::ApiError::forbidden("Sign in first to link accounts"))?;
    let session = state
        .accounts
        .resolve_session(&state, &tok)
        .await
        .ok_or_else(|| crate::state::ApiError::forbidden("Session expired. Sign in again."))?;
    let profile = state
        .accounts
        .link_firebase(&state, &session.user_id, &payload.token)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true, "profile": profile })))
}

async fn auth_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<AuthLoginRequest>,
) -> Response {
    let Some(expected) = configured_api_token(&state) else {
        if state.accounts.project.is_some() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        return (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "auth_required": false,
                "authenticated": true
            })),
        )
            .into_response();
    };

    let provided = payload.token.trim();
    if provided.is_empty()
        || !provided
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b';' && b != b',')
        || !constant_time_eq(provided.as_bytes(), expected.as_bytes())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "Invalid access token",
                "code": "UNAUTHORIZED"
            })),
        )
            .into_response();
    }

    let secure = is_https_request(&headers);
    let cookie = build_session_cookie(provided, SESSION_COOKIE_MAX_AGE_SECS, secure);
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "auth_required": true,
            "authenticated": true
        })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

async fn auth_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(id) = extract_token_from_headers(&headers) {
        state.accounts.revoke(&state, &id).await;
    }
    let secure = is_https_request(&headers);
    let cookie = build_session_cookie("", 0, secure);
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "authenticated": false })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

async fn auth_logout_all(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(id) = extract_token_from_headers(&headers)
        && let Some(session) = state.accounts.resolve_session(&state, &id).await
    {
        let _ = state
            .accounts
            .revoke_all_for_user(&state, &session.user_id)
            .await;
    }
    let secure = is_https_request(&headers);
    let cookie = build_session_cookie("", 0, secure);
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({ "ok": true, "authenticated": false })),
    )
        .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

/// Public auth routes used by browser and mobile clients.
pub fn auth_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/firebase", post(auth_firebase))
        .route("/api/auth/guest", post(auth_guest))
        .route("/api/auth/link", post(auth_link))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/logout-all", post(auth_logout_all))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

fn extract_token_from_headers(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = auth.trim();
        if let Some(prefix) = trimmed.get(..7)
            && prefix.eq_ignore_ascii_case("bearer ")
        {
            let token = trimmed[7..].trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }

    if let Some(tok) = headers
        .get("x-api-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return Some(tok.to_string());
    }

    extract_cookie_token(headers)
}

fn extract_request_token(req: &Request<Body>) -> Option<String> {
    if let Some(tok) = extract_token_from_headers(req.headers()) {
        return Some(tok);
    }

    if let Some(query) = req.uri().query() {
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            if k == "token" {
                let tok = v.trim();
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
    }

    None
}

/// Optional bearer/header/cookie/query API token guard for `/api/*` routes (excluding health & auth).
pub async fn api_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if !path.starts_with("/api/") || path == "/api/health" || path.starts_with("/api/auth/") {
        return next.run(req).await;
    }

    let expected = configured_api_token(&state);
    let admin = expected.is_some_and(|secret| extract_request_token(&req)
        .is_some_and(|t| constant_time_eq(t.as_bytes(), secret.as_bytes())));
    if admin || (expected.is_none() && state.accounts.project.is_none()) {
        req.extensions_mut().insert(state.library.clone());
        return next.run(req).await;
    }
    if let Some(id) = extract_request_token(&req)
        && let Some(session) = state.accounts.resolve_session(&state, &id).await
    {
        if path.starts_with("/api/downloads")
            || path.starts_with("/api/addons")
            || path == "/api/config"
            || path == "/api/tv/playlists"
        {
            return crate::state::ApiError::forbidden("Administrator access required")
                .into_response();
        }
        if let Some(sid) = path
            .strip_prefix("/api/player/")
            .and_then(|s| s.split('/').next())
            && !state
                .transcodes
                .read()
                .await
                .get(sid)
                .is_some_and(|s| s.owner == session.library.owner())
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        req.extensions_mut().insert(session.library);
        return next.run(req).await;
    }

    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({
            "error": "Unauthorized",
            "code": "UNAUTHORIZED"
        })),
    )
        .into_response()
}

/// Reads an HTTP response body incrementally and aborts immediately once `max_bytes` is exceeded.
pub async fn read_body_limited(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<bytes::Bytes, String> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        return Err(format!(
            "Response body exceeds limit ({cl} > {max_bytes} bytes)"
        ));
    }

    let mut buf = BytesMut::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| format!("Failed reading response stream: {e}"))?;
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("Response body exceeds limit ({max_bytes} bytes)"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn validates_filenames_and_headers() {
        assert!(is_safe_filename("sprite_001.jpg"));
        assert!(is_safe_filename("thumbnails.vtt"));
        assert!(!is_safe_filename(""));
        assert!(!is_safe_filename("   "));
        assert!(!is_safe_filename("."));
        assert!(!is_safe_filename(".."));
        assert!(!is_safe_filename("../secret"));
        assert!(!is_safe_filename("a/b"));
        assert!(!is_safe_filename("a\\b"));
        assert!(!is_safe_filename("ok\0bad"));

        assert_eq!(sanitize_header_value("foo\r\nbar\0baz"), "foobarbaz");
    }

    #[test]
    fn classifies_disallowed_ips() {
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(172, 16, 5, 4))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(
            169, 254, 169, 254
        ))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))));
        assert!(is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))));
        assert!(!is_disallowed_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))));

        assert!(is_disallowed_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_disallowed_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
        assert!(is_disallowed_ip(IpAddr::V6(
            "fc00::1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_disallowed_ip(IpAddr::V6(
            "fd12:3456::1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_disallowed_ip(IpAddr::V6(
            "fe80::1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_disallowed_ip(IpAddr::V6(
            "::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_disallowed_ip(IpAddr::V6(
            "::ffff:169.254.169.254".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(!is_disallowed_ip(IpAddr::V6(
            "2606:2800:220:1:248:1893:25c8:1946".parse::<Ipv6Addr>().unwrap()
        )));
    }

    #[tokio::test]
    async fn validates_outbound_urls() {
        assert!(validate_outbound_url("file:///etc/passwd", true).await.is_err());
        assert!(validate_outbound_url("http://127.0.0.1:8080/a", false).await.is_err());
        assert!(validate_outbound_url("http://169.254.169.254/latest", false).await.is_err());
        assert!(validate_outbound_url("http://localhost/test", false).await.is_err());
        assert!(validate_outbound_url("http://[::ffff:127.0.0.1]/a", false).await.is_err());
        assert!(validate_outbound_url("http://127.0.0.1:8080/a", true).await.is_ok());
        assert!(validate_outbound_url("https://93.184.216.34/video.mp4", false).await.is_ok());
    }

    #[test]
    fn checks_cors_origins_strictly() {
        let extra = vec!["https://app.example.com".to_string()];
        assert!(is_origin_allowed("http://127.0.0.1", &extra));
        assert!(is_origin_allowed("http://127.0.0.1:5173", &extra));
        assert!(is_origin_allowed("http://localhost:3030", &extra));
        assert!(is_origin_allowed("https://app.example.com/", &extra));
        assert!(!is_origin_allowed("http://localhost.evil.com", &extra));
        assert!(!is_origin_allowed("https://evil.com", &extra));
    }

    #[test]
    fn constant_time_compare_works() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b"secret1"));
    }

    #[test]
    fn extracts_session_cookie_and_formats_secure_flag() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("other=1; moviebox_session=tok_abc-123; foo=bar"),
        );
        assert_eq!(extract_cookie_token(&headers).as_deref(), Some("tok_abc-123"));
        assert!(build_session_cookie("tok", 60, true).contains("; Secure"));
        assert!(!build_session_cookie("tok", 60, false).contains("; Secure"));
    }
}
