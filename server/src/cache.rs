use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::RwLock;

const MAX_L1_ENTRIES: usize = 512;
const REDIS_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_REDIS_VALUE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REDIS_LINE_BYTES: usize = 64 * 1024;
const REDIS_WARN_INTERVAL_SECS: u64 = 60;

static LAST_REDIS_WARN_UNIX: AtomicU64 = AtomicU64::new(0);

fn warn_redis(msg: &str) {
    let now = now_unix();
    let last = LAST_REDIS_WARN_UNIX.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= REDIS_WARN_INTERVAL_SECS
        && LAST_REDIS_WARN_UNIX
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        log::warn!("{msg}");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RedisConfig {
    addr: String,
    username: Option<String>,
    password: Option<String>,
    db: Option<u32>,
}

pub fn md5_hex(input: &str) -> String {
    use md5::Digest;
    let mut hasher = md5::Md5::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct CacheEntry {
    value: String,
    expires_at_unix: u64,
    seq: u64,
}

#[derive(Serialize, Deserialize)]
struct DiskCacheEnvelope {
    expires_at_unix: u64,
    value: String,
}

pub struct CacheLayer {
    l1: RwLock<HashMap<String, CacheEntry>>,
    seq: AtomicU64,
    disk_dir: PathBuf,
    redis_cfg: Option<RedisConfig>,
}

impl CacheLayer {
    pub fn new(cache_dir: &Path) -> Self {
        let redis_cfg = std::env::var("REDIS_URL")
            .ok()
            .and_then(|raw| parse_redis_config(&raw));
        Self::new_with_redis(cache_dir, redis_cfg)
    }

    fn new_with_redis(cache_dir: &Path, redis_cfg: Option<RedisConfig>) -> Self {
        let disk_dir = cache_dir.join("api_cache");
        let _ = std::fs::create_dir_all(&disk_dir);
        Self {
            l1: RwLock::new(HashMap::new()),
            seq: AtomicU64::new(0),
            disk_dir,
            redis_cfg,
        }
    }

    fn disk_path(&self, key: &str) -> PathBuf {
        self.disk_dir.join(format!("{}.json", md5_hex(key)))
    }

    pub async fn prune_expired_l2(&self) {
        let now = now_unix();
        let Ok(mut entries) = tokio::fs::read_dir(&self.disk_dir).await else {
            return;
        };
        let mut removed = 0usize;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some("tmp") => {
                    if tokio::fs::remove_file(&path).await.is_ok() {
                        removed += 1;
                    }
                }
                Some("json") => {
                    let should_remove = match tokio::fs::read(&path).await {
                        Ok(bytes) => serde_json::from_slice::<DiskCacheEnvelope>(&bytes)
                            .map(|env| env.expires_at_unix <= now)
                            .unwrap_or(true),
                        Err(_) => true,
                    };
                    if should_remove && tokio::fs::remove_file(&path).await.is_ok() {
                        removed += 1;
                    }
                }
                _ => {}
            }
        }
        if removed > 0 {
            log::debug!("Pruned {removed} expired/orphan L2 cache files");
        }
    }

    async fn l1_get(&self, key: &str, now: u64) -> Option<String> {
        let mut map = self.l1.write().await;
        match map.get_mut(key) {
            Some(entry) if entry.expires_at_unix > now => {
                entry.seq = self.seq.fetch_add(1, Ordering::Relaxed);
                Some(entry.value.clone())
            }
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    async fn l1_insert(&self, key: String, value: String, expires_at_unix: u64, now: u64) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut map = self.l1.write().await;
        map.retain(|_, entry| entry.expires_at_unix > now);
        while map.len() >= MAX_L1_ENTRIES && !map.contains_key(&key) {
            let oldest_key = map
                .iter()
                .min_by_key(|(_, entry)| entry.seq)
                .map(|(k, _)| k.clone());
            if let Some(old) = oldest_key {
                map.remove(&old);
            } else {
                break;
            }
        }
        map.insert(
            key,
            CacheEntry {
                value,
                expires_at_unix,
                seq,
            },
        );
    }

    async fn l2_read(&self, key: &str, now: u64) -> Option<DiskCacheEnvelope> {
        let path = self.disk_path(key);
        let bytes = tokio::fs::read(&path).await.ok()?;
        let Ok(env) = serde_json::from_slice::<DiskCacheEnvelope>(&bytes) else {
            let _ = tokio::fs::remove_file(&path).await;
            return None;
        };
        if env.expires_at_unix <= now {
            let _ = tokio::fs::remove_file(&path).await;
            return None;
        }
        Some(env)
    }

    async fn l2_write(&self, key: &str, payload: &[u8]) {
        if tokio::fs::create_dir_all(&self.disk_dir).await.is_err() {
            return;
        }
        let target = self.disk_path(key);
        let tmp_name = format!(
            "{}.{}.tmp",
            md5_hex(key),
            uuid::Uuid::new_v4().simple()
        );
        let tmp = self.disk_dir.join(tmp_name);
        if tokio::fs::write(&tmp, payload).await.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
            return;
        }
        if tokio::fs::rename(&tmp, &target).await.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
    }

    pub async fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let now = now_unix();

        if let Some(raw) = self.l1_get(key, now).await {
            if let Ok(parsed) = serde_json::from_str::<T>(&raw) {
                return Some(parsed);
            }
            self.l1.write().await.remove(key);
        }

        // Check Redis before L2 disk so Redis actually serves warm hits across
        // restarts/workers and reports live hit telemetry.
        if let Some(ref cfg) = self.redis_cfg
            && let Some(raw_env) = redis_get(cfg, key).await
            && let Ok(env) = serde_json::from_str::<DiskCacheEnvelope>(&raw_env)
            && env.expires_at_unix > now
            && let Ok(parsed) = serde_json::from_str::<T>(&env.value)
        {
            self.l1_insert(key.to_string(), env.value.clone(), env.expires_at_unix, now)
                .await;
            self.l2_write(key, raw_env.as_bytes()).await;
            return Some(parsed);
        }

        if let Some(env) = self.l2_read(key, now).await {
            if let Ok(parsed) = serde_json::from_str::<T>(&env.value) {
                self.l1_insert(key.to_string(), env.value, env.expires_at_unix, now)
                    .await;
                return Some(parsed);
            }
            let _ = tokio::fs::remove_file(self.disk_path(key)).await;
        }

        None
    }

    pub async fn set_json<T: Serialize>(&self, key: &str, value: &T, ttl_secs: u64) {
        if ttl_secs == 0 {
            self.remove(key).await;
            return;
        }
        let Ok(raw_value) = serde_json::to_string(value) else {
            return;
        };
        let now = now_unix();
        let expires_at_unix = now.saturating_add(ttl_secs);

        self.l1_insert(key.to_string(), raw_value.clone(), expires_at_unix, now)
            .await;

        let envelope = DiskCacheEnvelope {
            expires_at_unix,
            value: raw_value,
        };
        let Ok(payload) = serde_json::to_vec(&envelope) else {
            return;
        };

        self.l2_write(key, &payload).await;

        if let Some(ref cfg) = self.redis_cfg {
            redis_setex(cfg, key, ttl_secs, &payload).await;
        }
    }

    pub async fn remove(&self, key: &str) {
        self.l1.write().await.remove(key);
        let _ = tokio::fs::remove_file(self.disk_path(key)).await;
        if let Some(ref cfg) = self.redis_cfg {
            redis_del(cfg, key).await;
        }
    }
}

fn parse_redis_config(raw: &str) -> Option<RedisConfig> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "redis" {
        return None;
    }
    let host = parsed.host_str()?;
    let port = parsed.port().unwrap_or(6379);
    let addr = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let username = (!parsed.username().is_empty()).then(|| {
        percent_encoding::percent_decode_str(parsed.username())
            .decode_utf8_lossy()
            .into_owned()
    });
    let password = parsed.password().map(|p| {
        percent_encoding::percent_decode_str(p)
            .decode_utf8_lossy()
            .into_owned()
    });
    let db_str = parsed.path().trim_start_matches('/');
    let db = if db_str.is_empty() {
        None
    } else {
        Some(db_str.parse::<u32>().ok()?)
    };
    Some(RedisConfig {
        addr,
        username,
        password,
        db,
    })
}

fn encode_resp_command(args: &[&[u8]]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(32);
    buf.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        buf.extend_from_slice(arg);
        buf.extend_from_slice(b"\r\n");
    }
    buf
}

async fn read_resp_line<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<String, String> {
    let mut buf = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("Redis read failed: {e}"))?;
        if available.is_empty() {
            return Err("Redis closed connection unexpectedly".to_string());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos + 1) > MAX_REDIS_LINE_BYTES {
                return Err("Redis RESP line exceeded 64 KiB cap".to_string());
            }
            buf.extend_from_slice(&available[..=pos]);
            reader.consume(pos + 1);
            break;
        }
        let chunk_len = available.len();
        if buf.len().saturating_add(chunk_len) > MAX_REDIS_LINE_BYTES {
            return Err("Redis RESP line exceeded 64 KiB cap".to_string());
        }
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
    }
    String::from_utf8(buf).map_err(|e| format!("Redis RESP line was not UTF-8: {e}"))
}

async fn connect_redis(cfg: &RedisConfig) -> Result<BufReader<TcpStream>, String> {
    let stream = TcpStream::connect(&cfg.addr)
        .await
        .map_err(|e| format!("Redis connect failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    if let Some(ref password) = cfg.password {
        let cmd = if let Some(ref user) = cfg.username {
            encode_resp_command(&[b"AUTH", user.as_bytes(), password.as_bytes()])
        } else {
            encode_resp_command(&[b"AUTH", password.as_bytes()])
        };
        reader
            .get_mut()
            .write_all(&cmd)
            .await
            .map_err(|e| format!("Redis AUTH write failed: {e}"))?;
        reader
            .get_mut()
            .flush()
            .await
            .map_err(|e| format!("Redis AUTH flush failed: {e}"))?;
        let line = read_resp_line(&mut reader).await?;
        if !line.starts_with("+OK") {
            return Err(format!("Redis AUTH rejected: {}", line.trim()));
        }
    }
    if let Some(db) = cfg.db
        && db > 0
    {
        let db_str = db.to_string();
        let cmd = encode_resp_command(&[b"SELECT", db_str.as_bytes()]);
        reader
            .get_mut()
            .write_all(&cmd)
            .await
            .map_err(|e| format!("Redis SELECT write failed: {e}"))?;
        reader
            .get_mut()
            .flush()
            .await
            .map_err(|e| format!("Redis SELECT flush failed: {e}"))?;
        let line = read_resp_line(&mut reader).await?;
        if !line.starts_with("+OK") {
            return Err(format!("Redis SELECT {db} rejected: {}", line.trim()));
        }
    }
    Ok(reader)
}

async fn redis_get(cfg: &RedisConfig, key: &str) -> Option<String> {
    let fut = async {
        let mut reader = connect_redis(cfg).await?;
        let cmd = encode_resp_command(&[b"GET", key.as_bytes()]);
        reader
            .get_mut()
            .write_all(&cmd)
            .await
            .map_err(|e| format!("Redis GET write failed: {e}"))?;
        reader
            .get_mut()
            .flush()
            .await
            .map_err(|e| format!("Redis GET flush failed: {e}"))?;

        let header = read_resp_line(&mut reader).await?;
        let Some(len_str) = header.strip_prefix('$').map(str::trim) else {
            return Err(format!("Redis GET unexpected reply: {}", header.trim()));
        };
        let len = len_str
            .parse::<isize>()
            .map_err(|_| format!("Redis GET invalid bulk length: {len_str}"))?;
        if len < 0 {
            return Ok(None);
        }
        let len_usize = usize::try_from(len).map_err(|_| "Redis GET negative length".to_string())?;
        if len_usize > MAX_REDIS_VALUE_BYTES {
            return Err("Redis GET payload exceeded max size".to_string());
        }
        let mut data = vec![0u8; len_usize];
        reader
            .read_exact(&mut data)
            .await
            .map_err(|e| format!("Redis GET payload read failed: {e}"))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|e| format!("Redis GET CRLF read failed: {e}"))?;
        if crlf != *b"\r\n" {
            return Err("Redis GET bulk string missing trailing CRLF".to_string());
        }
        String::from_utf8(data)
            .map(Some)
            .map_err(|e| format!("Redis GET invalid UTF-8: {e}"))
    };
    match tokio::time::timeout(REDIS_TIMEOUT, fut).await {
        Ok(Ok(val)) => val,
        Ok(Err(err)) => {
            warn_redis(&err);
            None
        }
        Err(_) => {
            warn_redis("Redis GET timed out");
            None
        }
    }
}

async fn redis_setex(cfg: &RedisConfig, key: &str, ttl_secs: u64, value: &[u8]) {
    let ttl_str = ttl_secs.to_string();
    let fut = async {
        let mut reader = connect_redis(cfg).await?;
        let cmd = encode_resp_command(&[b"SETEX", key.as_bytes(), ttl_str.as_bytes(), value]);
        reader
            .get_mut()
            .write_all(&cmd)
            .await
            .map_err(|e| format!("Redis SETEX write failed: {e}"))?;
        reader
            .get_mut()
            .flush()
            .await
            .map_err(|e| format!("Redis SETEX flush failed: {e}"))?;
        let line = read_resp_line(&mut reader).await?;
        if !line.starts_with('+') {
            return Err(format!("Redis SETEX error: {}", line.trim()));
        }
        Ok::<(), String>(())
    };
    match tokio::time::timeout(REDIS_TIMEOUT, fut).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => warn_redis(&err),
        Err(_) => warn_redis("Redis SETEX timed out"),
    }
}

async fn redis_del(cfg: &RedisConfig, key: &str) {
    let fut = async {
        let mut reader = connect_redis(cfg).await?;
        let cmd = encode_resp_command(&[b"DEL", key.as_bytes()]);
        reader
            .get_mut()
            .write_all(&cmd)
            .await
            .map_err(|e| format!("Redis DEL write failed: {e}"))?;
        reader
            .get_mut()
            .flush()
            .await
            .map_err(|e| format!("Redis DEL flush failed: {e}"))?;
        let line = read_resp_line(&mut reader).await?;
        if !line.starts_with(':') {
            return Err(format!("Redis DEL error: {}", line.trim()));
        }
        Ok::<(), String>(())
    };
    match tokio::time::timeout(REDIS_TIMEOUT, fut).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => warn_redis(&err),
        Err(_) => warn_redis("Redis DEL timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Sample {
        name: String,
        count: u32,
    }

    #[tokio::test]
    async fn l1_l2_roundtrip_and_disk_persistence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = CacheLayer::new_with_redis(dir.path(), None);
        let sample = Sample {
            name: "inception".to_string(),
            count: 42,
        };

        assert_eq!(cache.get_json::<Sample>("title:moviebox:1").await, None);
        cache.set_json("title:moviebox:1", &sample, 60).await;
        assert_eq!(
            cache.get_json::<Sample>("title:moviebox:1").await,
            Some(sample.clone())
        );

        let fresh = CacheLayer::new_with_redis(dir.path(), None);
        assert_eq!(
            fresh.get_json::<Sample>("title:moviebox:1").await,
            Some(sample)
        );

        fresh.remove("title:moviebox:1").await;
        assert_eq!(fresh.get_json::<Sample>("title:moviebox:1").await, None);
    }

    #[tokio::test]
    async fn expired_l1_and_l2_entries_are_ignored_and_pruned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = CacheLayer::new_with_redis(dir.path(), None);
        let key = "streams:moviebox:99:0:0";
        let past = now_unix().saturating_sub(10);

        let env = DiskCacheEnvelope {
            expires_at_unix: past,
            value: serde_json::to_string(&Sample {
                name: "old".to_string(),
                count: 1,
            })
            .expect("serialize"),
        };
        let path = cache.disk_path(key);
        std::fs::write(&path, serde_json::to_vec(&env).expect("env")).expect("write");
        assert!(path.exists());
        assert_eq!(cache.get_json::<Sample>(key).await, None);
        assert!(!path.exists());

        cache
            .l1
            .write()
            .await
            .insert(
                key.to_string(),
                CacheEntry {
                    value: env.value,
                    expires_at_unix: past,
                    seq: 0,
                },
            );
        assert_eq!(cache.get_json::<Sample>(key).await, None);
        assert!(!cache.l1.read().await.contains_key(key));
    }

    #[tokio::test]
    async fn l1_enforces_lru_eviction() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = CacheLayer::new_with_redis(dir.path(), None);
        let now = now_unix();
        for i in 0..MAX_L1_ENTRIES {
            cache
                .l1_insert(format!("k{i}"), format!("\"{i}\""), now + 60, now)
                .await;
        }
        // Touch k0 so k1 becomes the least-recently-used key.
        assert_eq!(cache.l1_get("k0", now).await, Some("\"0\"".to_string()));
        cache
            .l1_insert("k_new".to_string(), "\"new\"".to_string(), now + 60, now)
            .await;
        let map = cache.l1.read().await;
        assert_eq!(map.len(), MAX_L1_ENTRIES);
        assert!(map.contains_key("k0"));
        assert!(!map.contains_key("k1"));
        assert!(map.contains_key("k_new"));
    }

    #[test]
    fn parses_redis_url_variants() {
        assert_eq!(
            parse_redis_config("redis://127.0.0.1"),
            Some(RedisConfig {
                addr: "127.0.0.1:6379".to_string(),
                username: None,
                password: None,
                db: None,
            })
        );
        assert_eq!(
            parse_redis_config("redis://user:pass%21@localhost:6380/2"),
            Some(RedisConfig {
                addr: "localhost:6380".to_string(),
                username: Some("user".to_string()),
                password: Some("pass!".to_string()),
                db: Some(2),
            })
        );
        assert_eq!(
            parse_redis_config("redis://:secret@[::1]:6381/1"),
            Some(RedisConfig {
                addr: "[::1]:6381".to_string(),
                username: None,
                password: Some("secret".to_string()),
                db: Some(1),
            })
        );
        assert_eq!(parse_redis_config("redis://127.0.0.1/notadb"), None);
        assert_eq!(parse_redis_config("http://localhost:6379"), None);
        assert_eq!(parse_redis_config("   "), None);
    }
}
