// Firebase is the identity provider. Only opaque, revocable Stream sessions
// travel with image, media and API requests after the initial exchange.
use crate::state::{ApiError, AppState, Library, StoragePaths};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const KEYS_URL: &str =
    "https://www.googleapis.com/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com";
pub const TTL: u64 = 5 * 24 * 60 * 60;

#[derive(Deserialize)]
struct Claims {
    sub: String,
    iat: u64,
    auth_time: u64,
    firebase: Provider,
    email: Option<String>,
    email_verified: Option<bool>,
    phone_number: Option<String>,
}

#[derive(Deserialize)]
struct Provider {
    sign_in_provider: String,
}

#[derive(Clone)]
pub struct Session {
    uid: String,
    pub label: String,
    pub library: Arc<Library>,
    until: Instant,
}

pub struct Accounts {
    pub project: Option<String>,
    allowed: Vec<String>,
    keys: Mutex<Option<(Instant, JwkSet)>>,
    sessions: Mutex<HashMap<String, Session>>,
}

impl Accounts {
    pub fn from_env() -> Self {
        let project = std::env::var("MOVIEBOX_FIREBASE_PROJECT_ID")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let allowed = std::env::var("MOVIEBOX_FIREBASE_ALLOWED_UIDS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        Self {
            project,
            allowed,
            keys: Mutex::new(None),
            sessions: Mutex::default(),
        }
    }

    async fn key(&self, http: &reqwest::Client, kid: &str) -> Result<DecodingKey, ApiError> {
        let mut cached = self.keys.lock().await;
        if cached
            .as_ref()
            .is_none_or(|(until, _)| *until <= Instant::now())
        {
            let unavailable = |_| ApiError::upstream("Google sign-in verification unavailable");
            let resp = http
                .get(KEYS_URL)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(unavailable)?;
            let ttl = resp
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    v.split(',')
                        .find_map(|s| s.trim().strip_prefix("max-age=")?.parse::<u64>().ok())
                })
                .unwrap_or(300)
                .min(3600);
            let keys = resp.json::<JwkSet>().await.map_err(unavailable)?;
            *cached = Some((Instant::now() + Duration::from_secs(ttl), keys));
        }
        let key = cached
            .as_ref()
            .and_then(|(_, keys)| keys.find(kid))
            .ok_or_else(invalid)?;
        DecodingKey::from_jwk(key).map_err(|_| invalid())
    }

    pub async fn login(&self, state: &AppState, token: &str) -> Result<String, ApiError> {
        let project = self.project.as_deref().ok_or_else(invalid)?;
        if token.len() > 16384 {
            return Err(invalid());
        }
        let header = decode_header(token).map_err(|_| invalid())?;
        if header.alg != Algorithm::RS256 {
            return Err(invalid());
        }
        let key = self
            .key(&state.http, &header.kid.ok_or_else(invalid)?)
            .await?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = 0;
        validation.set_audience(&[project]);
        validation.set_issuer(&[format!("https://securetoken.google.com/{project}")]);
        validation.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        let claims = decode::<Claims>(token, &key, &validation)
            .map_err(|_| invalid())?
            .claims;
        self.issue(&state.paths, claims, jsonwebtoken::get_current_timestamp())
            .await
    }

    async fn issue(
        &self,
        paths: &StoragePaths,
        claims: Claims,
        now: u64,
    ) -> Result<String, ApiError> {
        let uid = claims.sub;
        if uid.is_empty()
            || uid.len() > 128
            || claims.iat > now
            || claims.auth_time > now
            || now - claims.auth_time > 300
        {
            return Err(invalid());
        }
        let label = match claims.firebase.sign_in_provider.as_str() {
            "google.com" if claims.email_verified == Some(true) => claims.email,
            "phone" => claims.phone_number,
            _ => None,
        }
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
        if !self.allowed.iter().any(|v| v == "*" || v == &uid) {
            return Err(ApiError::forbidden(
                "This account has not been granted access to Stream.",
            ));
        }
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, s| s.until > Instant::now());
        let library = if let Some(existing) = sessions.values().find(|s| s.uid == uid) {
            existing.library.clone()
        } else {
            // Hex encoding keeps untrusted UIDs out of file paths, even on case-insensitive disks.
            let project = self.project.as_deref().ok_or_else(invalid)?;
            let dir = paths
                .history_path
                .with_file_name("viewers")
                .join(component(project))
                .join(component(&uid));
            let mut scoped = paths.clone();
            scoped.history_path = dir.join("history.json");
            scoped.favorites_path = dir.join("favorites.json");
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(dir)?;
                Ok::<_, std::io::Error>(Arc::new(Library::open(scoped, true)))
            })
            .await
            .map_err(|_| ApiError::internal("Cannot open library"))?
            .map_err(|_| ApiError::internal("Cannot open library"))?
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        sessions.insert(
            id.clone(),
            Session {
                uid,
                label,
                library,
                until: Instant::now() + Duration::from_secs(TTL),
            },
        );
        Ok(id)
    }

    pub async fn get(&self, id: &str) -> Option<Session> {
        self.sessions
            .lock()
            .await
            .get(id)
            .filter(|s| s.until > Instant::now())
            .cloned()
    }

    pub async fn revoke(&self, id: &str) {
        self.sessions.lock().await.remove(id);
    }
}

fn component(value: &str) -> String {
    use std::fmt::Write;
    value.bytes().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn invalid() -> ApiError {
    ApiError::forbidden("Sign-in could not be verified. Please sign in again.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    fn claims(uid: &str, provider: &str) -> Claims {
        Claims {
            sub: uid.to_string(),
            iat: 100,
            auth_time: 100,
            firebase: Provider {
                sign_in_provider: provider.to_string(),
            },
            email: Some("viewer@example.org".to_string()),
            email_verified: Some(true),
            phone_number: Some("+15555550123".to_string()),
        }
    }

    fn accounts() -> Accounts {
        Accounts {
            project: Some("test-app".to_owned()),
            allowed: vec!["a".into(), "b".into()],
            keys: Mutex::default(),
            sessions: Mutex::default(),
        }
    }

    #[tokio::test]
    async fn rejects_invalid_login_and_disallowed_viewers() {
        let tmp = tempfile::tempdir().unwrap();
        let state =
            AppState::with_accounts(StoragePaths::in_root(tmp.path()), false, None, accounts());
        let accounts = &state.accounts;
        assert!(accounts.login(&state, "invalid").await.is_err());
        for (uid, provider, now) in [
            ("a", "google.com", 401),
            ("a", "anonymous", 100),
            ("c", "phone", 100),
            ("", "google.com", 100),
        ] {
            assert!(
                accounts
                    .issue(&state.paths, claims(uid, provider), now)
                    .await
                    .is_err()
            );
        }
        let mut unverified = claims("a", "google.com");
        unverified.email_verified = Some(false);
        assert!(accounts.issue(&state.paths, unverified, 100).await.is_err());
    }

    async fn request(
        app: &axum::Router,
        cookie: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .uri(path)
            .method(if body.is_some() { "POST" } else { "GET" })
            .header("cookie", format!("moviebox_session={cookie}"))
            .header("content-type", "application/json")
            .body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn firebase_only_gates_routes_and_isolates_libraries_across_logins() {
        let tmp = tempfile::tempdir().unwrap();
        let state =
            AppState::with_accounts(StoragePaths::in_root(tmp.path()), false, None, accounts());
        let app = crate::build_app(state.clone(), None);
        let a = state
            .accounts
            .issue(&state.paths, claims("a", "google.com"), 100)
            .await
            .unwrap();
        let b = state
            .accounts
            .issue(&state.paths, claims("b", "phone"), 100)
            .await
            .unwrap();
        assert_eq!(
            request(&app, "", "/api/favorites", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&app, &a, "/api/config", None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&app, &a, "/api/downloads", None).await.0,
            StatusCode::FORBIDDEN
        );
        let item = json!({"provider":"moviebox","subject_id":"42","title":"Test","progress_seconds":100,"duration_seconds":300});
        assert_eq!(
            request(&app, &a, "/api/favorites/toggle", Some(item.clone()))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, &a, "/api/history/progress", Some(item))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(request(&app, &b, "/api/favorites", None).await.1, json!([]));
        assert_eq!(
            request(&app, &b, "/api/history", None).await.1["recent"],
            json!([])
        );
        request(&app, &a, "/api/auth/logout", Some(json!({}))).await;
        assert_eq!(
            request(&app, &a, "/api/favorites", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let fresh = state
            .accounts
            .issue(&state.paths, claims("a", "google.com"), 100)
            .await
            .unwrap();
        assert_eq!(
            request(&app, &fresh, "/api/favorites", None).await.1[0]["title"],
            "Test"
        );
        assert_eq!(
            request(&app, &fresh, "/api/history", None).await.1["recent"][0]["progress_seconds"],
            100
        );
    }
}
