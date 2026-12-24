// Firebase is the identity provider for Google and Phone OTP sign-in.
// Stream maintains a canonical `user_id` linking Gmail + Phone + Guest data,
// backed by Cloud Firestore (with local JSON fallback when Firestore SA is unset).
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::firestore::FirestoreClient;
use crate::state::{ApiError, AppState, Library};
use crate::sync_store::{
    HistoryDoc, LikesDoc, ListsDoc, PrefsDoc, merge_history, merge_likes, merge_lists, merge_prefs,
    now_ms, tombstones_to_vec,
};

const KEYS_URL: &str =
    "https://www.googleapis.com/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com";
pub const TTL: u64 = 30 * 24 * 60 * 60; // 30 days for persistent cross-device sessions
const SESSION_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
struct Claims {
    sub: String,
    iat: u64,
    auth_time: u64,
    firebase: Provider,
    email: Option<String>,
    email_verified: Option<bool>,
    phone_number: Option<String>,
    name: Option<String>,
    picture: Option<String>,
}

#[derive(Deserialize)]
struct Provider {
    sign_in_provider: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRecord {
    pub user_id: String,
    #[serde(default)]
    pub is_guest: bool,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone_number: Option<String>,
    #[serde(default)]
    pub firebase_uids: Vec<String>,
    #[serde(default)]
    pub linked_providers: Vec<String>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub sessions_valid_after_ms: i64,
    #[serde(default)]
    pub history_revision: i64,
    #[serde(default)]
    pub likes_revision: i64,
    #[serde(default)]
    pub lists_revision: i64,
    #[serde(default)]
    pub prefs_revision: i64,
}

impl UserRecord {
    pub fn label(&self) -> String {
        if let Some(ref e) = self.email
            && !e.is_empty()
        {
            return e.clone();
        }
        if let Some(ref p) = self.phone_number
            && !p.is_empty()
        {
            return p.clone();
        }
        if !self.display_name.is_empty() {
            return self.display_name.clone();
        }
        if self.is_guest {
            "Guest".to_string()
        } else {
            self.user_id.clone()
        }
    }

    pub fn to_profile_dto(&self) -> UserProfileDto {
        UserProfileDto {
            user_id: self.user_id.clone(),
            is_guest: self.is_guest,
            display_name: self.display_name.clone(),
            avatar_url: self.avatar_url.clone(),
            email: self.email.clone(),
            phone_number: self.phone_number.clone(),
            linked_providers: self.linked_providers.clone(),
            history_revision: self.history_revision,
            likes_revision: self.likes_revision,
            lists_revision: self.lists_revision,
            prefs_revision: self.prefs_revision,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfileDto {
    pub user_id: String,
    pub is_guest: bool,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub email: Option<String>,
    pub phone_number: Option<String>,
    pub linked_providers: Vec<String>,
    pub history_revision: i64,
    pub likes_revision: i64,
    pub lists_revision: i64,
    pub prefs_revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdentityMapping {
    user_id: String,
    #[serde(default)]
    provider: Option<String>,
    updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSession {
    user_id: String,
    is_guest: bool,
    label: String,
    #[serde(default)]
    device_id: Option<String>,
    created_at_ms: i64,
    expires_at_ms: i64,
    #[serde(default)]
    revoked: bool,
}

#[derive(Clone)]
pub struct Session {
    pub user_id: String,
    pub is_guest: bool,
    pub label: String,
    pub profile: UserProfileDto,
    pub library: Arc<Library>,
    until: Instant,
    cache_until: Instant,
}

pub struct Accounts {
    pub project: Option<String>,
    allowed: Vec<String>,
    keys: Mutex<Option<(Instant, JwkSet)>>,
    sessions: Mutex<HashMap<String, Session>>,
    libraries: Mutex<HashMap<String, Arc<Library>>>,
    profiles: Mutex<HashMap<String, UserRecord>>,
    sync_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

struct VerifiedIdentity {
    uid: String,
    provider: String,
    email: Option<String>,
    phone_number: Option<String>,
    name: Option<String>,
    picture: Option<String>,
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
            libraries: Mutex::default(),
            profiles: Mutex::default(),
            sync_locks: Mutex::default(),
        }
    }

    pub async fn sync_lock(&self, user_id: &str) -> Arc<Mutex<()>> {
        let mut map = self.sync_locks.lock().await;
        Arc::clone(
            map.entry(user_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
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

    async fn verify_firebase_token(
        &self,
        state: &AppState,
        token: &str,
    ) -> Result<VerifiedIdentity, ApiError> {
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
        let now = jsonwebtoken::get_current_timestamp();
        self.validate_claims(claims, now)
    }

    fn validate_claims(&self, claims: Claims, now: u64) -> Result<VerifiedIdentity, ApiError> {
        let uid = claims.sub;
        if uid.is_empty()
            || uid.len() > 128
            || claims.iat > now
            || claims.auth_time > now
            || now - claims.auth_time > 300
        {
            return Err(invalid());
        }
        let provider = claims.firebase.sign_in_provider;
        let (email, phone_number) = match provider.as_str() {
            "google.com" if claims.email_verified == Some(true) => (
                claims.email.filter(|s| !s.trim().is_empty()),
                claims.phone_number.filter(|s| !s.trim().is_empty()),
            ),
            "phone" => (
                None,
                claims.phone_number.filter(|s| !s.trim().is_empty()),
            ),
            _ => return Err(invalid()),
        };
        if email.is_none() && phone_number.is_none() {
            return Err(invalid());
        }
        if !self.allowed.iter().any(|v| v == "*" || v == &uid) {
            return Err(ApiError::forbidden(
                "This account has not been granted access to Stream.",
            ));
        }
        Ok(VerifiedIdentity {
            uid,
            provider,
            email,
            phone_number,
            name: claims.name.filter(|s| !s.trim().is_empty()),
            picture: claims.picture.filter(|s| !s.trim().is_empty()),
        })
    }

    pub async fn login(&self, state: &AppState, token: &str) -> Result<String, ApiError> {
        let (session_token, _) = self
            .login_with_options(state, token, None, None, None)
            .await?;
        Ok(session_token)
    }

    pub async fn login_with_options(
        &self,
        state: &AppState,
        token: &str,
        guest_user_id: Option<&str>,
        device_id: Option<&str>,
        current_guest_user_id: Option<&str>,
    ) -> Result<(String, UserProfileDto), ApiError> {
        let identity = self.verify_firebase_token(state, token).await?;
        let now = now_ms();
        let mut user = self
            .resolve_or_create_user(state, &identity, now)
            .await?;

        // Merge any guest data initiated on this browser/device
        if let Some(gid) = guest_user_id.or(current_guest_user_id)
            && !gid.trim().is_empty()
            && gid.trim() != user.user_id
        {
            let _ = self
                .migrate_guest_into(state, gid.trim(), &user.user_id)
                .await;
            if let Ok(Some(reloaded)) = self.load_user(state, &user.user_id).await {
                user = reloaded;
            }
        }

        let library = self.open_and_hydrate_library(state, &user).await?;
        let session_token = self
            .create_session(state, &user, library, device_id, now)
            .await?;
        Ok((session_token, user.to_profile_dto()))
    }

    pub async fn link_firebase(
        &self,
        state: &AppState,
        current_user_id: &str,
        token: &str,
    ) -> Result<UserProfileDto, ApiError> {
        let identity = self.verify_firebase_token(state, token).await?;
        let now = now_ms();
        let mut current = self
            .load_user(state, current_user_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Account not found"))?;
        if current.is_guest {
            return Err(ApiError::bad_request(
                "Sign in with Google or Phone first before linking another login method.",
            ));
        }

        // If this identity already belongs to another Stream user, merge that library into current
        if let Some(other_id) = self.lookup_identity(state, &identity).await?
            && other_id != current.user_id
        {
            let _ = self
                .migrate_user_data(state, &other_id, &current.user_id, true)
                .await;
            if let Some(other_user) = self.load_user(state, &other_id).await? {
                for uid in other_user.firebase_uids {
                    if !current.firebase_uids.contains(&uid) {
                        current.firebase_uids.push(uid);
                    }
                }
                for p in other_user.linked_providers {
                    if !current.linked_providers.contains(&p) {
                        current.linked_providers.push(p);
                    }
                }
                if current.email.is_none() {
                    current.email = other_user.email;
                }
                if current.phone_number.is_none() {
                    current.phone_number = other_user.phone_number;
                }
                if current.avatar_url.is_none() {
                    current.avatar_url = other_user.avatar_url;
                }
                if let Some(ref fs) = state.firestore {
                    let _ = fs.delete_doc(&format!("users/{other_id}")).await;
                }
            }
        }

        apply_identity_to_user(&mut current, &identity, now);
        self.save_user(state, &current).await?;
        self.write_identity_mappings(state, &identity, &current.user_id, now)
            .await?;
        self.refresh_cached_profile(&current).await;
        Ok(current.to_profile_dto())
    }

    pub async fn login_guest(
        &self,
        state: &AppState,
        device_id: &str,
    ) -> Result<(String, UserProfileDto), ApiError> {
        let clean_dev: String = device_id
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(80)
            .collect();
        let effective_dev = if clean_dev.is_empty() {
            format!("guest_{}", uuid::Uuid::new_v4().simple())
        } else {
            clean_dev
        };
        let now = now_ms();
        let id_key = format!("guest_{}", sha256_hex(&effective_dev));
        let user_id = if let Some(existing_id) = self.get_identity_doc(state, &id_key).await? {
            existing_id
        } else {
            format!("g_{}", &sha256_hex(&effective_dev)[..24])
        };
        let mut user = match self.load_user(state, &user_id).await? {
            Some(u) => u,
            None => {
                let u = UserRecord {
                    user_id: user_id.clone(),
                    is_guest: true,
                    display_name: "Guest".to_string(),
                    avatar_url: None,
                    email: None,
                    phone_number: None,
                    firebase_uids: Vec::new(),
                    linked_providers: vec!["guest".to_string()],
                    created_at_ms: now,
                    updated_at_ms: now,
                    sessions_valid_after_ms: 0,
                    history_revision: 0,
                    likes_revision: 0,
                    lists_revision: 0,
                    prefs_revision: 0,
                };
                self.save_user(state, &u).await?;
                self.set_identity_doc(state, &id_key, &user_id, Some("guest"), now)
                    .await?;
                u
            }
        };
        user.updated_at_ms = now;
        let library = self.open_and_hydrate_library(state, &user).await?;
        let token = self
            .create_session(state, &user, library, Some(&effective_dev), now)
            .await?;
        Ok((token, user.to_profile_dto()))
    }

    pub async fn migrate_guest_into(
        &self,
        state: &AppState,
        guest_id_or_device: &str,
        target_user_id: &str,
    ) -> Result<(usize, usize, usize), ApiError> {
        if guest_id_or_device.is_empty() || guest_id_or_device == target_user_id {
            return Ok((0, 0, 0));
        }
        let resolved_guest_id = if guest_id_or_device.starts_with("g_") {
            guest_id_or_device.to_string()
        } else {
            let key = format!("guest_{}", sha256_hex(guest_id_or_device));
            match self.get_identity_doc(state, &key).await? {
                Some(id) => id,
                None => format!("g_{}", &sha256_hex(guest_id_or_device)[..24]),
            }
        };
        if resolved_guest_id == target_user_id {
            return Ok((0, 0, 0));
        }
        let Some(guest_user) = self.load_user(state, &resolved_guest_id).await? else {
            return Ok((0, 0, 0));
        };
        if !guest_user.is_guest {
            return Ok((0, 0, 0));
        }
        let counts = self
            .migrate_user_data(state, &resolved_guest_id, target_user_id, true)
            .await?;
        if let Some(ref fs) = state.firestore {
            let _ = fs.delete_doc(&format!("users/{resolved_guest_id}")).await;
            let _ = fs.delete_doc(&format!("users/{resolved_guest_id}/sync/history")).await;
            let _ = fs.delete_doc(&format!("users/{resolved_guest_id}/sync/likes")).await;
            let _ = fs.delete_doc(&format!("users/{resolved_guest_id}/sync/lists")).await;
            let _ = fs.delete_doc(&format!("users/{resolved_guest_id}/sync/prefs")).await;
        }
        self.profiles.lock().await.remove(&resolved_guest_id);
        self.libraries.lock().await.remove(&resolved_guest_id);
        Ok(counts)
    }

    async fn migrate_user_data(
        &self,
        state: &AppState,
        source_user_id: &str,
        target_user_id: &str,
        clear_source_local: bool,
    ) -> Result<(usize, usize, usize), ApiError> {
        let now = now_ms();
        let src_user = match self.load_user(state, source_user_id).await? {
            Some(u) => u,
            None => return Ok((0, 0, 0)),
        };
        let mut dst_user = match self.load_user(state, target_user_id).await? {
            Some(u) => u,
            None => return Ok((0, 0, 0)),
        };
        let src_lib = self.open_and_hydrate_library(state, &src_user).await?;
        let dst_lib = self.open_and_hydrate_library(state, &dst_user).await?;

        let (src_h, src_l, src_li, src_p) = (
            src_lib.export_history_doc()?,
            src_lib.export_likes_doc()?,
            src_lib.export_lists_doc()?,
            src_lib.export_prefs_doc()?,
        );
        let (dst_h, dst_l, dst_li, dst_p) = (
            dst_lib.export_history_doc()?,
            dst_lib.export_likes_doc()?,
            dst_lib.export_lists_doc()?,
            dst_lib.export_prefs_doc()?,
        );

        let (mh, mh_del, h_ch) =
            merge_history(&dst_h.items, &dst_h.deleted, &src_h.items, &tombstones_to_vec(&src_h.deleted), now);
        let (ml, ml_del, l_ch) =
            merge_likes(&dst_l.items, &dst_l.deleted, &src_l.items, &tombstones_to_vec(&src_l.deleted), now);
        let (mli, mli_del, li_ch) =
            merge_lists(&dst_li.lists, &dst_li.deleted, &src_li.lists, &tombstones_to_vec(&src_li.deleted), now);
        let (mp, p_ch) = merge_prefs(&dst_p.prefs, &src_p.prefs);

        if h_ch {
            let doc = HistoryDoc { items: mh, deleted: mh_del, revision: now };
            dst_lib.apply_history_doc(doc.clone())?;
            dst_user.history_revision = now;
            if let Some(ref fs) = state.firestore {
                fs.set_json(&format!("users/{target_user_id}/sync/history"), &doc).await?;
            }
        }
        if l_ch {
            let doc = LikesDoc { items: ml, deleted: ml_del, revision: now };
            dst_lib.apply_likes_doc(doc.clone())?;
            dst_user.likes_revision = now;
            if let Some(ref fs) = state.firestore {
                fs.set_json(&format!("users/{target_user_id}/sync/likes"), &doc).await?;
            }
        }
        if li_ch {
            let doc = ListsDoc { lists: mli, deleted: mli_del, revision: now };
            dst_lib.apply_lists_doc(doc.clone())?;
            dst_user.lists_revision = now;
            if let Some(ref fs) = state.firestore {
                fs.set_json(&format!("users/{target_user_id}/sync/lists"), &doc).await?;
            }
        }
        if p_ch {
            let doc = PrefsDoc { prefs: mp, revision: now };
            dst_lib.apply_prefs_doc(doc.clone())?;
            dst_user.prefs_revision = now;
            if let Some(ref fs) = state.firestore {
                fs.set_json(&format!("users/{target_user_id}/sync/prefs"), &doc).await?;
            }
        }
        if h_ch || l_ch || li_ch || p_ch {
            dst_user.updated_at_ms = now;
            self.save_user(state, &dst_user).await?;
            self.refresh_cached_profile(&dst_user).await;
        }
        if clear_source_local {
            let dir = state
                .paths
                .history_path
                .with_file_name("viewers")
                .join(component(source_user_id));
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok((src_h.items.len(), src_l.items.len(), src_li.lists.len()))
    }

    pub async fn update_profile(
        &self,
        state: &AppState,
        user_id: &str,
        display_name: Option<String>,
        avatar_url: Option<String>,
    ) -> Result<UserProfileDto, ApiError> {
        let mut user = self
            .load_user(state, user_id)
            .await?
            .ok_or_else(|| ApiError::not_found("Account not found"))?;
        if let Some(name) = display_name {
            let trimmed = name.trim();
            if !trimmed.is_empty() && trimmed.len() <= 64 {
                user.display_name = trimmed.to_string();
            }
        }
        if let Some(url) = avatar_url {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                user.avatar_url = None;
            } else if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                user.avatar_url = Some(trimmed.chars().take(512).collect());
            }
        }
        user.updated_at_ms = now_ms();
        self.save_user(state, &user).await?;
        self.refresh_cached_profile(&user).await;
        Ok(user.to_profile_dto())
    }

    pub async fn load_user(
        &self,
        state: &AppState,
        user_id: &str,
    ) -> Result<Option<UserRecord>, ApiError> {
        if let Some(ref fs) = state.firestore {
            let doc = fs.get_json::<UserRecord>(&format!("users/{user_id}")).await?;
            if let Some(ref u) = doc {
                self.profiles
                    .lock()
                    .await
                    .insert(user_id.to_string(), u.clone());
            }
            return Ok(doc);
        }
        Ok(self.profiles.lock().await.get(user_id).cloned())
    }

    pub async fn save_user(&self, state: &AppState, user: &UserRecord) -> Result<(), ApiError> {
        self.profiles
            .lock()
            .await
            .insert(user.user_id.clone(), user.clone());
        if let Some(ref fs) = state.firestore {
            fs.set_json(&format!("users/{}", user.user_id), user)
                .await?;
        }
        Ok(())
    }

    async fn resolve_or_create_user(
        &self,
        state: &AppState,
        identity: &VerifiedIdentity,
        now: i64,
    ) -> Result<UserRecord, ApiError> {
        let mut user = if let Some(existing_id) = self.lookup_identity(state, identity).await? {
            match self.load_user(state, &existing_id).await? {
                Some(u) => u,
                None => self.new_user_record(existing_id, identity, now),
            }
        } else {
            let user_id = if state.firestore.is_some() {
                format!("u_{}", uuid::Uuid::new_v4().simple())
            } else {
                // Keep hex(project)/hex(uid) stable when running local-only without Firestore.
                let project = self.project.as_deref().unwrap_or("default");
                format!("{}_{}", component(project), component(&identity.uid))
            };
            self.new_user_record(user_id, identity, now)
        };
        apply_identity_to_user(&mut user, identity, now);
        self.save_user(state, &user).await?;
        self.write_identity_mappings(state, identity, &user.user_id, now)
            .await?;
        Ok(user)
    }

    fn new_user_record(
        &self,
        user_id: String,
        identity: &VerifiedIdentity,
        now: i64,
    ) -> UserRecord {
        let display_name = identity
            .name
            .clone()
            .or_else(|| identity.email.as_deref().map(|e| e.split('@').next().unwrap_or("Viewer").to_string()))
            .or_else(|| identity.phone_number.clone())
            .unwrap_or_else(|| "Viewer".to_string());
        UserRecord {
            user_id,
            is_guest: false,
            display_name,
            avatar_url: identity.picture.clone(),
            email: identity.email.clone(),
            phone_number: identity.phone_number.clone(),
            firebase_uids: vec![identity.uid.clone()],
            linked_providers: vec![identity.provider.clone()],
            created_at_ms: now,
            updated_at_ms: now,
            sessions_valid_after_ms: 0,
            history_revision: 0,
            likes_revision: 0,
            lists_revision: 0,
            prefs_revision: 0,
        }
    }

    async fn lookup_identity(
        &self,
        state: &AppState,
        identity: &VerifiedIdentity,
    ) -> Result<Option<String>, ApiError> {
        let fb_key = format!("fb_{}", component(&identity.uid));
        if let Some(id) = self.get_identity_doc(state, &fb_key).await? {
            return Ok(Some(id));
        }
        if let Some(ref email) = identity.email {
            let em_key = format!("email_{}", sha256_hex(&email.trim().to_ascii_lowercase()));
            if let Some(id) = self.get_identity_doc(state, &em_key).await? {
                return Ok(Some(id));
            }
        }
        if let Some(ref phone) = identity.phone_number {
            let ph_key = format!("phone_{}", sha256_hex(&normalize_phone(phone)));
            if let Some(id) = self.get_identity_doc(state, &ph_key).await? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    async fn write_identity_mappings(
        &self,
        state: &AppState,
        identity: &VerifiedIdentity,
        user_id: &str,
        now: i64,
    ) -> Result<(), ApiError> {
        let fb_key = format!("fb_{}", component(&identity.uid));
        self.set_identity_doc(state, &fb_key, user_id, Some(&identity.provider), now)
            .await?;
        if let Some(ref email) = identity.email {
            let em_key = format!("email_{}", sha256_hex(&email.trim().to_ascii_lowercase()));
            self.set_identity_doc(state, &em_key, user_id, Some("google.com"), now)
                .await?;
        }
        if let Some(ref phone) = identity.phone_number {
            let ph_key = format!("phone_{}", sha256_hex(&normalize_phone(phone)));
            self.set_identity_doc(state, &ph_key, user_id, Some("phone"), now)
                .await?;
        }
        Ok(())
    }

    async fn get_identity_doc(
        &self,
        state: &AppState,
        key: &str,
    ) -> Result<Option<String>, ApiError> {
        if let Some(ref fs) = state.firestore {
            let doc = fs
                .get_json::<IdentityMapping>(&format!("identities/{key}"))
                .await?;
            return Ok(doc.map(|m| m.user_id));
        }
        Ok(None)
    }

    async fn set_identity_doc(
        &self,
        state: &AppState,
        key: &str,
        user_id: &str,
        provider: Option<&str>,
        now: i64,
    ) -> Result<(), ApiError> {
        if let Some(ref fs) = state.firestore {
            fs.set_json(
                &format!("identities/{key}"),
                &IdentityMapping {
                    user_id: user_id.to_string(),
                    provider: provider.map(str::to_string),
                    updated_at_ms: now,
                },
            )
            .await?;
        }
        Ok(())
    }

    pub async fn open_and_hydrate_library(
        &self,
        state: &AppState,
        user: &UserRecord,
    ) -> Result<Arc<Library>, ApiError> {
        let existing = self.libraries.lock().await.get(&user.user_id).cloned();
        let lib = if let Some(l) = existing {
            l
        } else {
            let dir = state
                .paths
                .history_path
                .with_file_name("viewers")
                .join(component(&user.user_id));
            let mut scoped = state.paths.clone();
            scoped.history_path = dir.join("history.json");
            scoped.favorites_path = dir.join("favorites.json");
            let uid = user.user_id.clone();
            let is_guest = user.is_guest;
            let opened = tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(dir)?;
                Ok::<_, std::io::Error>(Arc::new(Library::open_for_user(
                    scoped,
                    true,
                    Some(uid),
                    is_guest,
                )))
            })
            .await
            .map_err(|_| ApiError::internal("Cannot open library"))?
            .map_err(|_| ApiError::internal("Cannot open library"))?;
            self.libraries
                .lock()
                .await
                .insert(user.user_id.clone(), Arc::clone(&opened));
            opened
        };

        if let Some(ref fs) = state.firestore {
            self.pull_remote_into_library(fs, user, &lib).await;
        }
        Ok(lib)
    }

    pub async fn pull_remote_into_library(
        &self,
        fs: &FirestoreClient,
        user: &UserRecord,
        lib: &Library,
    ) {
        let uid = &user.user_id;
        let user_lock = self.sync_lock(uid).await;
        let _guard = user_lock.lock().await;
        let (local_h, local_l, local_li, local_p) = match lib.sync.lock() {
            Ok(s) => (
                s.history_revision,
                s.likes_revision,
                s.lists_revision,
                s.prefs_revision,
            ),
            Err(_) => return,
        };
        let now = now_ms();
        let mut bumped_h = None;
        let mut bumped_l = None;
        let mut bumped_li = None;
        let mut bumped_p = None;

        if user.history_revision != local_h
            && let Ok(local_doc) = lib.export_history_doc()
        {
            match fs.get_json::<HistoryDoc>(&format!("users/{uid}/sync/history")).await {
                Ok(Some(remote)) => {
                    let (merged, tomb, changed_vs_remote) = merge_history(
                        &remote.items,
                        &remote.deleted,
                        &local_doc.items,
                        &tombstones_to_vec(&local_doc.deleted),
                        now,
                    );
                    let rev = if changed_vs_remote {
                        now.max(remote.revision + 1).max(local_doc.revision + 1)
                    } else {
                        remote.revision.max(local_doc.revision)
                    };
                    let doc = HistoryDoc {
                        items: merged,
                        deleted: tomb,
                        revision: rev,
                    };
                    let _ = lib.apply_history_doc(doc.clone());
                    if changed_vs_remote
                        && fs.set_json(&format!("users/{uid}/sync/history"), &doc).await.is_ok()
                    {
                        bumped_h = Some(rev);
                    }
                }
                Ok(None) if local_doc.revision > 0 && !local_doc.items.is_empty() => {
                    if fs.set_json(&format!("users/{uid}/sync/history"), &local_doc).await.is_ok() {
                        bumped_h = Some(local_doc.revision);
                    }
                }
                _ => {}
            }
        }
        if user.likes_revision != local_l
            && let Ok(local_doc) = lib.export_likes_doc()
        {
            match fs.get_json::<LikesDoc>(&format!("users/{uid}/sync/likes")).await {
                Ok(Some(remote)) => {
                    let (merged, tomb, changed_vs_remote) = merge_likes(
                        &remote.items,
                        &remote.deleted,
                        &local_doc.items,
                        &tombstones_to_vec(&local_doc.deleted),
                        now,
                    );
                    let rev = if changed_vs_remote {
                        now.max(remote.revision + 1).max(local_doc.revision + 1)
                    } else {
                        remote.revision.max(local_doc.revision)
                    };
                    let doc = LikesDoc {
                        items: merged,
                        deleted: tomb,
                        revision: rev,
                    };
                    let _ = lib.apply_likes_doc(doc.clone());
                    if changed_vs_remote
                        && fs.set_json(&format!("users/{uid}/sync/likes"), &doc).await.is_ok()
                    {
                        bumped_l = Some(rev);
                    }
                }
                Ok(None) if local_doc.revision > 0 && !local_doc.items.is_empty() => {
                    if fs.set_json(&format!("users/{uid}/sync/likes"), &local_doc).await.is_ok() {
                        bumped_l = Some(local_doc.revision);
                    }
                }
                _ => {}
            }
        }
        if user.lists_revision != local_li
            && let Ok(local_doc) = lib.export_lists_doc()
        {
            match fs.get_json::<ListsDoc>(&format!("users/{uid}/sync/lists")).await {
                Ok(Some(remote)) => {
                    let (merged, tomb, changed_vs_remote) = merge_lists(
                        &remote.lists,
                        &remote.deleted,
                        &local_doc.lists,
                        &tombstones_to_vec(&local_doc.deleted),
                        now,
                    );
                    let rev = if changed_vs_remote {
                        now.max(remote.revision + 1).max(local_doc.revision + 1)
                    } else {
                        remote.revision.max(local_doc.revision)
                    };
                    let doc = ListsDoc {
                        lists: merged,
                        deleted: tomb,
                        revision: rev,
                    };
                    let _ = lib.apply_lists_doc(doc.clone());
                    if changed_vs_remote
                        && fs.set_json(&format!("users/{uid}/sync/lists"), &doc).await.is_ok()
                    {
                        bumped_li = Some(rev);
                    }
                }
                Ok(None) if local_doc.revision > 0 && !local_doc.lists.is_empty() => {
                    if fs.set_json(&format!("users/{uid}/sync/lists"), &local_doc).await.is_ok() {
                        bumped_li = Some(local_doc.revision);
                    }
                }
                _ => {}
            }
        }
        if user.prefs_revision != local_p
            && let Ok(local_doc) = lib.export_prefs_doc()
        {
            match fs.get_json::<PrefsDoc>(&format!("users/{uid}/sync/prefs")).await {
                Ok(Some(remote)) => {
                    let (merged, changed_vs_remote) = merge_prefs(&remote.prefs, &local_doc.prefs);
                    let rev = if changed_vs_remote {
                        now.max(remote.revision + 1).max(local_doc.revision + 1)
                    } else {
                        remote.revision.max(local_doc.revision)
                    };
                    let doc = PrefsDoc {
                        prefs: merged,
                        revision: rev,
                    };
                    let _ = lib.apply_prefs_doc(doc.clone());
                    if changed_vs_remote
                        && fs.set_json(&format!("users/{uid}/sync/prefs"), &doc).await.is_ok()
                    {
                        bumped_p = Some(rev);
                    }
                }
                Ok(None) if local_doc.revision > 0 => {
                    if fs.set_json(&format!("users/{uid}/sync/prefs"), &local_doc).await.is_ok() {
                        bumped_p = Some(local_doc.revision);
                    }
                }
                _ => {}
            }
        }

        if bumped_h.is_some() || bumped_l.is_some() || bumped_li.is_some() || bumped_p.is_some() {
            let mut next_user = user.clone();
            if let Some(r) = bumped_h {
                next_user.history_revision = next_user.history_revision.max(r);
            }
            if let Some(r) = bumped_l {
                next_user.likes_revision = next_user.likes_revision.max(r);
            }
            if let Some(r) = bumped_li {
                next_user.lists_revision = next_user.lists_revision.max(r);
            }
            if let Some(r) = bumped_p {
                next_user.prefs_revision = next_user.prefs_revision.max(r);
            }
            next_user.updated_at_ms = now;
            if fs.set_json(&format!("users/{uid}"), &next_user).await.is_ok() {
                self.profiles
                    .lock()
                    .await
                    .insert(uid.to_string(), next_user.clone());
                self.refresh_cached_profile(&next_user).await;
            }
        }
    }

    async fn create_session(
        &self,
        state: &AppState,
        user: &UserRecord,
        library: Arc<Library>,
        device_id: Option<&str>,
        now: i64,
    ) -> Result<String, ApiError> {
        let raw_token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let token_hash = sha256_hex(&raw_token);
        if let Some(ref fs) = state.firestore {
            let stored = StoredSession {
                user_id: user.user_id.clone(),
                is_guest: user.is_guest,
                label: user.label(),
                device_id: device_id.map(str::to_string),
                created_at_ms: now,
                expires_at_ms: now.saturating_add((TTL as i64) * 1000),
                revoked: false,
            };
            fs.set_json(&format!("sessions/{token_hash}"), &stored)
                .await?;
        }
        let session = Session {
            user_id: user.user_id.clone(),
            is_guest: user.is_guest,
            label: user.label(),
            profile: user.to_profile_dto(),
            library,
            until: Instant::now() + Duration::from_secs(TTL),
            cache_until: Instant::now() + SESSION_CACHE_TTL,
        };
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, s| s.until > Instant::now());
        sessions.insert(raw_token.clone(), session);
        Ok(raw_token)
    }

    pub async fn get(&self, id: &str) -> Option<Session> {
        self.sessions
            .lock()
            .await
            .get(id)
            .filter(|s| s.until > Instant::now())
            .cloned()
    }

    pub async fn resolve_session(&self, state: &AppState, id: &str) -> Option<Session> {
        if id.trim().is_empty() {
            return None;
        }
        {
            let guard = self.sessions.lock().await;
            if let Some(s) = guard.get(id)
                && s.until > Instant::now()
                && (state.firestore.is_none() || s.cache_until > Instant::now())
            {
                return Some(s.clone());
            }
        }
        let fs = state.firestore.as_ref()?;
        let hash = sha256_hex(id);
        let stored = fs
            .get_json::<StoredSession>(&format!("sessions/{hash}"))
            .await
            .ok()??;
        let now = now_ms();
        if stored.revoked || stored.expires_at_ms <= now {
            self.sessions.lock().await.remove(id);
            return None;
        }
        let user = self.load_user(state, &stored.user_id).await.ok()??;
        if user.sessions_valid_after_ms > 0 && stored.created_at_ms < user.sessions_valid_after_ms {
            self.sessions.lock().await.remove(id);
            return None;
        }
        let library = self.open_and_hydrate_library(state, &user).await.ok()?;
        let remaining_ms = (stored.expires_at_ms - now).max(1) as u64;
        let session = Session {
            user_id: user.user_id.clone(),
            is_guest: user.is_guest,
            label: user.label(),
            profile: user.to_profile_dto(),
            library,
            until: Instant::now() + Duration::from_millis(remaining_ms),
            cache_until: Instant::now() + SESSION_CACHE_TTL,
        };
        self.sessions
            .lock()
            .await
            .insert(id.to_string(), session.clone());
        Some(session)
    }

    pub async fn revoke(&self, state: &AppState, id: &str) {
        self.sessions.lock().await.remove(id);
        if let Some(ref fs) = state.firestore {
            let hash = sha256_hex(id);
            let _ = fs.delete_doc(&format!("sessions/{hash}")).await;
        }
    }

    pub async fn revoke_all_for_user(&self, state: &AppState, user_id: &str) -> Result<(), ApiError> {
        let now = now_ms();
        if let Some(mut user) = self.load_user(state, user_id).await? {
            user.sessions_valid_after_ms = now;
            user.updated_at_ms = now;
            self.save_user(state, &user).await?;
        }
        self.sessions
            .lock()
            .await
            .retain(|_, s| s.user_id != user_id);
        Ok(())
    }

    async fn refresh_cached_profile(&self, user: &UserRecord) {
        let dto = user.to_profile_dto();
        let label = user.label();
        let mut sessions = self.sessions.lock().await;
        for s in sessions.values_mut() {
            if s.user_id == user.user_id {
                s.profile = dto.clone();
                s.label = label.clone();
                s.is_guest = user.is_guest;
            }
        }
    }

    pub async fn library_for(&self, user_id: &str) -> Option<Arc<Library>> {
        self.libraries.lock().await.get(user_id).cloned()
    }

    pub async fn bump_revision_and_persist_user(
        &self,
        state: &AppState,
        user_id: Option<&str>,
        history_rev: Option<i64>,
        likes_rev: Option<i64>,
        lists_rev: Option<i64>,
        prefs_rev: Option<i64>,
    ) {
        let Some(uid) = user_id else { return };
        let Ok(Some(mut user)) = self.load_user(state, uid).await else {
            return;
        };
        if let Some(r) = history_rev {
            user.history_revision = user.history_revision.max(r);
        }
        if let Some(r) = likes_rev {
            user.likes_revision = user.likes_revision.max(r);
        }
        if let Some(r) = lists_rev {
            user.lists_revision = user.lists_revision.max(r);
        }
        if let Some(r) = prefs_rev {
            user.prefs_revision = user.prefs_revision.max(r);
        }
        user.updated_at_ms = now_ms();
        if let Err(e) = self.save_user(state, &user).await {
            log::warn!("Failed persisting revision for {uid}: {}", e.message);
        } else {
            self.refresh_cached_profile(&user).await;
        }
    }
}

fn apply_identity_to_user(user: &mut UserRecord, identity: &VerifiedIdentity, now: i64) {
    if !user.firebase_uids.contains(&identity.uid) {
        user.firebase_uids.push(identity.uid.clone());
    }
    if !user.linked_providers.contains(&identity.provider) {
        user.linked_providers.push(identity.provider.clone());
    }
    if user.email.is_none() {
        user.email = identity.email.clone();
    }
    if user.phone_number.is_none() {
        user.phone_number = identity.phone_number.clone();
    }
    if user.avatar_url.is_none() {
        user.avatar_url = identity.picture.clone();
    }
    if let Some(ref name) = identity.name
        && (user.display_name.is_empty()
            || user.display_name == "Viewer"
            || user.display_name == "Guest"
            || Some(&user.display_name) == user.phone_number.as_ref())
    {
        user.display_name = name.clone();
    }
    user.is_guest = false;
    user.updated_at_ms = now;
}

pub fn normalize_phone(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect();
    if cleaned.starts_with('+') {
        cleaned
    } else if cleaned.len() == 10 {
        format!("+91{cleaned}")
    } else {
        format!("+{cleaned}")
    }
}

pub fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    digest.iter().fold(String::with_capacity(64), |mut s, b| {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
        s
    })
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
    use crate::state::StoragePaths;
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
            name: Some("Ajay".to_string()),
            picture: None,
        }
    }

    fn accounts() -> Accounts {
        Accounts {
            project: Some("test-app".to_owned()),
            allowed: vec!["a".into(), "b".into()],
            keys: Mutex::default(),
            sessions: Mutex::default(),
            libraries: Mutex::default(),
            profiles: Mutex::default(),
            sync_locks: Mutex::default(),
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
            assert!(accounts.validate_claims(claims(uid, provider), now).is_err());
        }
        let mut unverified = claims("a", "google.com");
        unverified.email_verified = Some(false);
        assert!(accounts.validate_claims(unverified, 100).is_err());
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
        let id_a = state.accounts.validate_claims(claims("a", "google.com"), 100).unwrap();
        let id_b = state.accounts.validate_claims(claims("b", "phone"), 100).unwrap();
        let user_a = state.accounts.resolve_or_create_user(&state, &id_a, now_ms()).await.unwrap();
        let user_b = state.accounts.resolve_or_create_user(&state, &id_b, now_ms()).await.unwrap();
        let lib_a = state.accounts.open_and_hydrate_library(&state, &user_a).await.unwrap();
        let lib_b = state.accounts.open_and_hydrate_library(&state, &user_b).await.unwrap();
        let a = state.accounts.create_session(&state, &user_a, lib_a, None, now_ms()).await.unwrap();
        let b = state.accounts.create_session(&state, &user_b, lib_b, None, now_ms()).await.unwrap();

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
        let fresh_user = state.accounts.resolve_or_create_user(&state, &id_a, now_ms()).await.unwrap();
        let fresh_lib = state.accounts.open_and_hydrate_library(&state, &fresh_user).await.unwrap();
        let fresh = state.accounts.create_session(&state, &fresh_user, fresh_lib, None, now_ms()).await.unwrap();
        assert_eq!(
            request(&app, &fresh, "/api/favorites", None).await.1[0]["title"],
            "Test"
        );
        assert_eq!(
            request(&app, &fresh, "/api/history", None).await.1["recent"][0]["progress_seconds"],
            100
        );
    }

    #[tokio::test]
    async fn guest_library_migrates_into_authenticated_user() {
        let tmp = tempfile::tempdir().unwrap();
        let state =
            AppState::with_accounts(StoragePaths::in_root(tmp.path()), false, None, accounts());
        let (guest_tok, guest_profile) = state.accounts.login_guest(&state, "dev_123").await.unwrap();
        let app = crate::build_app(state.clone(), None);
        let item = json!({"provider":"moviebox","subject_id":"77","title":"Guest Pick","progress_seconds":90,"duration_seconds":600});
        assert_eq!(
            request(&app, &guest_tok, "/api/favorites/toggle", Some(item.clone())).await.0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, &guest_tok, "/api/history/progress", Some(item)).await.0,
            StatusCode::NO_CONTENT
        );

        let id_a = state.accounts.validate_claims(claims("a", "google.com"), 100).unwrap();
        let user_a = state.accounts.resolve_or_create_user(&state, &id_a, now_ms()).await.unwrap();
        state
            .accounts
            .migrate_guest_into(&state, &guest_profile.user_id, &user_a.user_id)
            .await
            .unwrap();
        let lib_a = state.accounts.open_and_hydrate_library(&state, &user_a).await.unwrap();
        let tok_a = state.accounts.create_session(&state, &user_a, lib_a, None, now_ms()).await.unwrap();
        assert_eq!(
            request(&app, &tok_a, "/api/favorites", None).await.1[0]["title"],
            "Guest Pick"
        );
        assert_eq!(
            request(&app, &tok_a, "/api/history", None).await.1["recent"][0]["progress_seconds"],
            90
        );
    }
}
