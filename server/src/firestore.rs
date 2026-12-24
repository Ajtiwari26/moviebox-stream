// Minimal Cloud Firestore REST v1 client authenticated via a GCP Service Account JWT.
// Keeps zero Firebase Admin SDK bloat and uses only crates already in Cargo.lock.
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::state::ApiError;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const FIRESTORE_SCOPE: &str = "https://www.googleapis.com/auth/datastore";
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct ServiceAccountJson {
    project_id: String,
    client_email: String,
    private_key: String,
    #[serde(default)]
    token_uri: Option<String>,
}

#[derive(Serialize)]
struct JwtClaims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
}

fn default_expires_in() -> u64 {
    3600
}

struct CachedToken {
    value: String,
    refresh_at: Instant,
}

pub struct FirestoreClient {
    http: reqwest::Client,
    project_id: String,
    client_email: String,
    token_uri: String,
    encoding_key: EncodingKey,
    token_cache: Mutex<Option<CachedToken>>,
}

impl FirestoreClient {
    pub fn from_env(http: reqwest::Client) -> Option<Arc<Self>> {
        if let Ok(raw_json) = std::env::var("MOVIEBOX_FIREBASE_SA_JSON") {
            let trimmed = raw_json.trim();
            if !trimmed.is_empty() {
                match Self::from_json_str(http.clone(), trimmed) {
                    Ok(client) => {
                        log::info!("Firestore cloud sync enabled for project '{}'", client.project_id);
                        return Some(Arc::new(client));
                    }
                    Err(e) => {
                        log::error!("Invalid MOVIEBOX_FIREBASE_SA_JSON: {e}");
                        return None;
                    }
                }
            }
        }
        let path_var = std::env::var("MOVIEBOX_FIREBASE_SA_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())?;
        match Self::from_file(http, Path::new(&path_var)) {
            Ok(client) => {
                log::info!("Firestore cloud sync enabled for project '{}'", client.project_id);
                Some(Arc::new(client))
            }
            Err(e) => {
                log::error!("Failed loading MOVIEBOX_FIREBASE_SA_PATH ({path_var}): {e}");
                None
            }
        }
    }

    pub fn from_file(http: reqwest::Client, path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?;
        Self::from_json_str(http, &raw)
    }

    pub fn from_json_str(http: reqwest::Client, raw: &str) -> Result<Self, String> {
        let sa: ServiceAccountJson =
            serde_json::from_str(raw).map_err(|e| format!("invalid service account JSON: {e}"))?;
        let encoding_key = EncodingKey::from_rsa_pem(sa.private_key.as_bytes())
            .map_err(|e| format!("invalid service account private_key PEM: {e}"))?;
        let token_uri = sa
            .token_uri
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| TOKEN_URL.to_string());
        Ok(Self {
            http,
            project_id: sa.project_id,
            client_email: sa.client_email,
            token_uri,
            encoding_key,
            token_cache: Mutex::new(None),
        })
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    fn doc_url(&self, doc_path: &str) -> String {
        let clean = doc_path.trim_matches('/');
        format!(
            "https://firestore.googleapis.com/v1/projects/{}/databases/(default)/documents/{clean}",
            self.project_id
        )
    }

    async fn access_token(&self) -> Result<String, ApiError> {
        let mut guard = self.token_cache.lock().await;
        if let Some(ref cached) = *guard
            && Instant::now() < cached.refresh_at
        {
            return Ok(cached.value.clone());
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let claims = JwtClaims {
            iss: &self.client_email,
            scope: FIRESTORE_SCOPE,
            aud: &self.token_uri,
            iat: now,
            exp: now + 3600,
        };
        let header = Header::new(Algorithm::RS256);
        let assertion = encode(&header, &claims, &self.encoding_key)
            .map_err(|e| ApiError::internal(format!("Failed signing Firestore JWT: {e}")))?;

        let resp = self
            .http
            .post(&self.token_uri)
            .timeout(DEFAULT_HTTP_TIMEOUT)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|e| ApiError::upstream(format!("Firestore token request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            return Err(ApiError::upstream(format!(
                "Firestore token endpoint returned {status}"
            )));
        }

        let body: TokenResponse = resp
            .json()
            .await
            .map_err(|e| ApiError::upstream(format!("Invalid Firestore token response: {e}")))?;
        let ttl = body.expires_in.saturating_sub(120).max(60);
        *guard = Some(CachedToken {
            value: body.access_token.clone(),
            refresh_at: Instant::now() + Duration::from_secs(ttl),
        });
        Ok(body.access_token)
    }

    pub async fn get_json<T: DeserializeOwned>(&self, doc_path: &str) -> Result<Option<T>, ApiError> {
        let token = self.access_token().await?;
        let resp = self
            .http
            .get(self.doc_url(doc_path))
            .bearer_auth(&token)
            .timeout(DEFAULT_HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| ApiError::upstream(format!("Firestore read failed: {e}")))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            log::warn!("Firestore GET {doc_path} failed ({status}): {detail}");
            return Err(ApiError::upstream(format!("Firestore read error ({status})")));
        }

        let doc: Value = resp
            .json()
            .await
            .map_err(|e| ApiError::upstream(format!("Firestore decode failed: {e}")))?;
        let decoded = decode_fields(doc.get("fields").and_then(Value::as_object));
        let parsed = serde_json::from_value(Value::Object(decoded))
            .map_err(|e| ApiError::internal(format!("Firestore schema mismatch on {doc_path}: {e}")))?;
        Ok(Some(parsed))
    }

    pub async fn set_json<T: Serialize>(&self, doc_path: &str, data: &T) -> Result<(), ApiError> {
        let value = serde_json::to_value(data)
            .map_err(|e| ApiError::internal(format!("Firestore serialize failed: {e}")))?;
        let Value::Object(map) = value else {
            return Err(ApiError::internal("Firestore document must be an object"));
        };
        let fields = encode_fields(&map);
        let token = self.access_token().await?;
        let resp = self
            .http
            .patch(self.doc_url(doc_path))
            .bearer_auth(&token)
            .timeout(DEFAULT_HTTP_TIMEOUT)
            .json(&serde_json::json!({ "fields": fields }))
            .send()
            .await
            .map_err(|e| ApiError::upstream(format!("Firestore write failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            log::warn!("Firestore PATCH {doc_path} failed ({status}): {detail}");
            return Err(ApiError::upstream(format!("Firestore write error ({status})")));
        }
        Ok(())
    }

    pub async fn delete_doc(&self, doc_path: &str) -> Result<(), ApiError> {
        let token = self.access_token().await?;
        let resp = self
            .http
            .delete(self.doc_url(doc_path))
            .bearer_auth(&token)
            .timeout(DEFAULT_HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| ApiError::upstream(format!("Firestore delete failed: {e}")))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND || resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        log::warn!("Firestore DELETE {doc_path} failed ({status})");
        Err(ApiError::upstream(format!("Firestore delete error ({status})")))
    }
}

pub fn encode_fields(map: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        out.insert(k.clone(), encode_value(v));
    }
    out
}

pub fn encode_value(val: &Value) -> Value {
    match val {
        Value::Null => serde_json::json!({ "nullValue": null }),
        Value::Bool(b) => serde_json::json!({ "booleanValue": b }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::json!({ "integerValue": i.to_string() })
            } else if let Some(u) = n.as_u64() {
                serde_json::json!({ "integerValue": u.to_string() })
            } else if let Some(f) = n.as_f64() {
                serde_json::json!({ "doubleValue": f })
            } else {
                serde_json::json!({ "nullValue": null })
            }
        }
        Value::String(s) => serde_json::json!({ "stringValue": s }),
        Value::Array(items) => {
            let values: Vec<Value> = items.iter().map(encode_value).collect();
            serde_json::json!({ "arrayValue": { "values": values } })
        }
        Value::Object(map) => {
            serde_json::json!({ "mapValue": { "fields": encode_fields(map) } })
        }
    }
}

pub fn decode_fields(fields: Option<&Map<String, Value>>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(fields) = fields else {
        return out;
    };
    for (k, v) in fields {
        out.insert(k.clone(), decode_value(v));
    }
    out
}

pub fn decode_value(val: &Value) -> Value {
    let Some(obj) = val.as_object() else {
        return Value::Null;
    };
    if obj.contains_key("nullValue") {
        Value::Null
    } else if let Some(b) = obj.get("booleanValue").and_then(Value::as_bool) {
        Value::Bool(b)
    } else if let Some(s) = obj.get("integerValue") {
        if let Some(raw) = s.as_str() {
            raw.parse::<i64>()
                .map(|n| Value::Number(n.into()))
                .or_else(|_| raw.parse::<u64>().map(|n| Value::Number(n.into())))
                .unwrap_or(Value::Null)
        } else if let Some(n) = s.as_i64() {
            Value::Number(n.into())
        } else {
            Value::Null
        }
    } else if let Some(f) = obj.get("doubleValue").and_then(Value::as_f64) {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    } else if let Some(s) = obj.get("stringValue").and_then(Value::as_str) {
        Value::String(s.to_string())
    } else if let Some(s) = obj.get("timestampValue").and_then(Value::as_str) {
        Value::String(s.to_string())
    } else if let Some(arr) = obj.get("arrayValue").and_then(Value::as_object) {
        let items = arr
            .get("values")
            .and_then(Value::as_array)
            .map(|vs| vs.iter().map(decode_value).collect())
            .unwrap_or_default();
        Value::Array(items)
    } else if let Some(mv) = obj.get("mapValue").and_then(Value::as_object) {
        Value::Object(decode_fields(mv.get("fields").and_then(Value::as_object)))
    } else {
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_firestore_values() {
        let input = serde_json::json!({
            "str": "hello",
            "int": 42,
            "big": 1766543210123_i64,
            "flt": 1.5,
            "flag": true,
            "empty": null,
            "arr": [1, "two", { "nested": true }],
            "map": { "a": "b", "c": [] }
        });
        let Value::Object(obj) = input.clone() else {
            unreachable!()
        };
        let encoded = encode_fields(&obj);
        let decoded = Value::Object(decode_fields(Some(&encoded)));
        assert_eq!(decoded, input);
    }
}
