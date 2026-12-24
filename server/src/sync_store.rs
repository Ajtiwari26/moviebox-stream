// Knot-style cross-device synchronization primitives for Stream:
// - Monotonic millisecond revisions per domain (history, likes, lists, prefs)
// - 30-day TTL deletion tombstones preventing stale resurrection across devices
// - Dynamic watchlist cover resolution (newest item with artwork)
// - Atomic guest-to-account merge rules
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use moviebox_tui::favorites::FavoriteItem;
use moviebox_tui::history::WatchHistoryItem;
use serde::{Deserialize, Serialize};

pub const TOMBSTONE_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const MAX_TOMBSTONES: usize = 300;
pub const MAX_HISTORY_ITEMS: usize = 250;
pub const MAX_LIKES_ITEMS: usize = 500;
pub const MAX_LISTS: usize = 50;
pub const MAX_LIST_ITEMS: usize = 250;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn history_key(provider: &str, subject_id: &str, season: usize, episode: usize) -> String {
    format!(
        "{}::{}::{}::{}",
        provider.trim().to_ascii_lowercase(),
        subject_id.trim(),
        season,
        episode
    )
}

pub fn history_show_key(
    provider: &str,
    subject_id: &str,
    stype: i64,
    title: &str,
    release_year: &str,
) -> String {
    let prov = provider.trim().to_ascii_lowercase();
    let sid = subject_id.trim();
    if !sid.is_empty() {
        format!("{prov}::{sid}::{stype}")
    } else {
        let clean = moviebox_tui::providers::moviebox::clean_moviebox_title(title)
            .to_ascii_lowercase();
        format!("{prov}::title::{clean}::{stype}::{}", release_year.trim())
    }
}

pub fn is_likely_filename(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.ends_with(".mkv")
        || lower.ends_with(".mp4")
        || lower.ends_with(".avi")
        || lower.ends_with(".webm")
        || lower.ends_with(".mov")
        || lower.ends_with(".flv")
        || lower.ends_with(".ts")
}

pub fn like_key(provider: &str, subject_id: &str) -> String {
    format!(
        "{}::{}",
        provider.trim().to_ascii_lowercase(),
        subject_id.trim()
    )
}

pub fn list_item_key(provider: &str, subject_id: &str) -> String {
    like_key(provider, subject_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TombstoneEntry {
    pub key: String,
    pub deleted_at_ms: i64,
}

pub fn prune_tombstones(map: &mut HashMap<String, i64>, now: i64) {
    let cutoff = now.saturating_sub(TOMBSTONE_TTL_MS);
    map.retain(|k, ts| !k.trim().is_empty() && *ts >= cutoff);
    if map.len() > MAX_TOMBSTONES {
        let mut pairs: Vec<(String, i64)> = map.drain().collect();
        pairs.sort_by_key(|(_, ts)| std::cmp::Reverse(*ts));
        pairs.truncate(MAX_TOMBSTONES - 50);
        for (k, ts) in pairs {
            map.insert(k, ts);
        }
    }
}

pub fn tombstones_to_vec(map: &HashMap<String, i64>) -> Vec<TombstoneEntry> {
    let mut out: Vec<TombstoneEntry> = map
        .iter()
        .map(|(k, ts)| TombstoneEntry {
            key: k.clone(),
            deleted_at_ms: *ts,
        })
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.deleted_at_ms));
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncedHistoryItem {
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default = "default_stype")]
    pub stype: i64,
    #[serde(default)]
    pub release_year: String,
    #[serde(default)]
    pub season: usize,
    #[serde(default)]
    pub episode: usize,
    #[serde(default)]
    pub timestamp: u64,
    #[serde(default)]
    pub duration_seconds: Option<u64>,
    #[serde(default)]
    pub progress_seconds: u64,
    #[serde(default)]
    pub completed: bool,
    #[serde(default)]
    pub stream_filename: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
    #[serde(default)]
    pub device_id: Option<String>,
}

fn default_stype() -> i64 {
    1
}

impl SyncedHistoryItem {
    pub fn key(&self) -> String {
        history_key(&self.provider, &self.subject_id, self.season, self.episode)
    }

    pub fn show_key(&self) -> String {
        history_show_key(
            &self.provider,
            &self.subject_id,
            self.stype,
            &self.title,
            &self.release_year,
        )
    }

    pub fn from_watch_item(item: &WatchHistoryItem, updated_at_ms: i64) -> Self {
        Self {
            provider: item.provider.clone(),
            subject_id: item.subject_id.clone(),
            title: item.title.clone(),
            cover_url: item.cover_url.clone(),
            stype: item.stype,
            release_year: item.release_year.clone(),
            season: item.season,
            episode: item.episode,
            timestamp: item.timestamp,
            duration_seconds: item.duration_seconds,
            progress_seconds: item.progress_seconds,
            completed: item.completed,
            stream_filename: item.stream_filename.clone(),
            updated_at_ms,
            device_id: None,
        }
    }

    pub fn to_watch_item(&self) -> WatchHistoryItem {
        WatchHistoryItem {
            provider: self.provider.clone(),
            subject_id: self.subject_id.clone(),
            title: self.title.clone(),
            cover_url: self.cover_url.clone(),
            stype: self.stype,
            release_year: self.release_year.clone(),
            season: self.season,
            episode: self.episode,
            timestamp: if self.timestamp > 0 {
                self.timestamp
            } else {
                (self.updated_at_ms / 1000).max(0) as u64
            },
            duration_seconds: self.duration_seconds,
            progress_seconds: self.progress_seconds,
            completed: self.completed,
            stream_filename: self.stream_filename.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncedLikeItem {
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default = "default_stype")]
    pub stype: i64,
    #[serde(default)]
    pub release_year: String,
    #[serde(default)]
    pub added_at: u64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl SyncedLikeItem {
    pub fn key(&self) -> String {
        like_key(&self.provider, &self.subject_id)
    }

    pub fn from_fav(item: &FavoriteItem, updated_at_ms: i64) -> Self {
        Self {
            provider: item.provider.clone(),
            subject_id: item.subject_id.clone(),
            title: item.title.clone(),
            cover_url: item.cover_url.clone(),
            stype: item.stype,
            release_year: item.release_year.clone(),
            added_at: item.added_at,
            updated_at_ms,
        }
    }

    pub fn to_fav(&self) -> FavoriteItem {
        FavoriteItem {
            provider: self.provider.clone(),
            subject_id: self.subject_id.clone(),
            title: self.title.clone(),
            cover_url: self.cover_url.clone(),
            stype: self.stype,
            release_year: self.release_year.clone(),
            added_at: if self.added_at > 0 {
                self.added_at
            } else {
                (self.updated_at_ms / 1000).max(0) as u64
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchlistItem {
    pub provider: String,
    pub subject_id: String,
    pub title: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default = "default_stype")]
    pub stype: i64,
    #[serde(default)]
    pub release_year: String,
    #[serde(default)]
    pub added_at_ms: i64,
}

impl WatchlistItem {
    pub fn key(&self) -> String {
        list_item_key(&self.provider, &self.subject_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserWatchlist {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub items: Vec<WatchlistItem>,
    #[serde(default)]
    pub deleted_items: HashMap<String, i64>,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl UserWatchlist {
    /// Knot dynamic cover rule: always use the artwork of the most recently added item.
    pub fn refresh_cover(&mut self) {
        self.cover_url = self
            .items
            .iter()
            .rev()
            .find_map(|i| i.cover_url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_string);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleStylePrefs {
    pub font_size_px: f64,
    pub vertical_align: String,
    pub vertical_offset_pct: f64,
    pub bg_opacity: f64,
    pub text_color: String,
    pub edge_style: String,
    pub sync_offset_secs: f64,
}

impl Default for SubtitleStylePrefs {
    fn default() -> Self {
        Self {
            font_size_px: 28.0,
            vertical_align: "bottom".to_string(),
            vertical_offset_pct: 8.0,
            bg_opacity: 0.6,
            text_color: "#FFFFFF".to_string(),
            edge_style: "drop-shadow".to_string(),
            sync_offset_secs: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPrefs {
    #[serde(default)]
    pub subtitle_styles: SubtitleStylePrefs,
    #[serde(default = "default_video_fit")]
    pub video_fit_mode: String,
    #[serde(default)]
    pub preferred_audio_lang: Option<String>,
    #[serde(default)]
    pub preferred_sub_lang: Option<String>,
    #[serde(default)]
    pub max_quality_height: Option<u32>,
    #[serde(default)]
    pub active_provider: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

fn default_video_fit() -> String {
    "auto".to_string()
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            subtitle_styles: SubtitleStylePrefs::default(),
            video_fit_mode: default_video_fit(),
            preferred_audio_lang: None,
            preferred_sub_lang: None,
            max_quality_height: None,
            active_provider: None,
            updated_at_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryDoc {
    #[serde(default)]
    pub items: Vec<SyncedHistoryItem>,
    #[serde(default)]
    pub deleted: HashMap<String, i64>,
    #[serde(default)]
    pub revision: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LikesDoc {
    #[serde(default)]
    pub items: Vec<SyncedLikeItem>,
    #[serde(default)]
    pub deleted: HashMap<String, i64>,
    #[serde(default)]
    pub revision: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListsDoc {
    #[serde(default)]
    pub lists: Vec<UserWatchlist>,
    #[serde(default)]
    pub deleted: HashMap<String, i64>,
    #[serde(default)]
    pub revision: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrefsDoc {
    #[serde(default)]
    pub prefs: UserPrefs,
    #[serde(default)]
    pub revision: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncSnapshot {
    pub history_revision: i64,
    pub likes_revision: i64,
    pub lists_revision: i64,
    pub prefs_revision: i64,
    pub history_deleted: HashMap<String, i64>,
    pub likes_deleted: HashMap<String, i64>,
    pub history_updated_at: HashMap<String, i64>,
    pub likes_updated_at: HashMap<String, i64>,
    pub lists: Vec<UserWatchlist>,
    pub lists_deleted: HashMap<String, i64>,
    pub prefs: UserPrefs,
}

pub fn merge_history(
    server_items: &[SyncedHistoryItem],
    server_deleted: &HashMap<String, i64>,
    incoming_items: &[SyncedHistoryItem],
    incoming_deleted: &[TombstoneEntry],
    now: i64,
) -> (Vec<SyncedHistoryItem>, HashMap<String, i64>, bool) {
    let mut tomb = server_deleted.clone();
    let mut modified = false;

    for entry in incoming_deleted {
        if entry.key.trim().is_empty() {
            continue;
        }
        let ts = if entry.deleted_at_ms > 0 {
            entry.deleted_at_ms.min(now + 60_000)
        } else {
            now
        };
        let prev = tomb.get(&entry.key).copied().unwrap_or(0);
        if ts > prev {
            tomb.insert(entry.key.clone(), ts);
            modified = true;
        }
    }

    let mut map: HashMap<String, SyncedHistoryItem> = HashMap::new();
    for item in server_items.iter().chain(incoming_items.iter()) {
        if item.provider.trim().is_empty() || item.subject_id.trim().is_empty() || item.title.trim().is_empty() {
            continue;
        }
        let ep_key = item.key();
        let show_key = item.show_key();
        let item_ts = if item.updated_at_ms > 0 {
            item.updated_at_ms
        } else {
            (item.timestamp as i64).saturating_mul(1000)
        };
        let del_ts = tomb.get(&ep_key).copied().unwrap_or(0);
        if del_ts > 0 && item_ts <= del_ts {
            continue;
        }
        if del_ts > 0 && item_ts > del_ts {
            tomb.remove(&ep_key);
            modified = true;
        }
        let mut norm = item.clone();
        norm.updated_at_ms = item_ts;
        if norm.timestamp == 0 && item_ts > 0 {
            norm.timestamp = (item_ts / 1000) as u64;
        }
        match map.get(&show_key) {
            None => {
                map.insert(show_key, norm);
                modified = true;
            }
            Some(existing) => {
                let same_ep = existing.season == norm.season && existing.episode == norm.episode;
                let norm_wins = norm.updated_at_ms > existing.updated_at_ms
                    || (norm.updated_at_ms == existing.updated_at_ms
                        && (norm.season, norm.episode, norm.progress_seconds, norm.completed)
                            > (
                                existing.season,
                                existing.episode,
                                existing.progress_seconds,
                                existing.completed,
                            ));
                if norm_wins {
                    if same_ep {
                        if norm.stream_filename.is_none() {
                            norm.stream_filename = existing.stream_filename.clone();
                        }
                        if norm.duration_seconds.is_none() {
                            norm.duration_seconds = existing.duration_seconds;
                        }
                    }
                    if norm.cover_url.is_none() {
                        norm.cover_url = existing.cover_url.clone();
                    }
                    if norm.release_year.trim().is_empty() && !existing.release_year.trim().is_empty() {
                        norm.release_year = existing.release_year.clone();
                    }
                    if is_likely_filename(&norm.title) && !is_likely_filename(&existing.title) {
                        norm.title = existing.title.clone();
                    }
                    map.insert(show_key, norm);
                    modified = true;
                } else if same_ep && existing.cover_url.is_none() && norm.cover_url.is_some() {
                    let mut updated = existing.clone();
                    updated.cover_url = norm.cover_url;
                    map.insert(show_key, updated);
                    modified = true;
                }
            }
        }
    }

    let mut merged: Vec<SyncedHistoryItem> = map.into_values().collect();
    merged.sort_by_key(|i| std::cmp::Reverse(i.updated_at_ms));
    merged.truncate(MAX_HISTORY_ITEMS);
    prune_tombstones(&mut tomb, now);

    // Check exact equality against server_items to avoid spurious revision bumps
    let unchanged = merged.len() == server_items.len()
        && tomb == *server_deleted
        && merged.iter().all(|m| {
            server_items.iter().any(|s| {
                s.key() == m.key()
                    && s.updated_at_ms == m.updated_at_ms
                    && s.progress_seconds == m.progress_seconds
                    && s.duration_seconds == m.duration_seconds
                    && s.completed == m.completed
                    && s.title == m.title
            })
        });
    if unchanged {
        return (merged, tomb, false);
    }
    let _ = modified;
    (merged, tomb, true)
}

pub fn merge_likes(
    server_items: &[SyncedLikeItem],
    server_deleted: &HashMap<String, i64>,
    incoming_items: &[SyncedLikeItem],
    incoming_deleted: &[TombstoneEntry],
    now: i64,
) -> (Vec<SyncedLikeItem>, HashMap<String, i64>, bool) {
    let mut tomb = server_deleted.clone();
    let mut modified = false;

    for entry in incoming_deleted {
        if entry.key.trim().is_empty() {
            continue;
        }
        let ts = if entry.deleted_at_ms > 0 {
            entry.deleted_at_ms.min(now + 60_000)
        } else {
            now
        };
        let prev = tomb.get(&entry.key).copied().unwrap_or(0);
        if ts > prev {
            tomb.insert(entry.key.clone(), ts);
            modified = true;
        }
    }

    let mut map: HashMap<String, SyncedLikeItem> = HashMap::new();
    for item in server_items.iter().chain(incoming_items.iter()) {
        if item.provider.trim().is_empty() || item.subject_id.trim().is_empty() || item.title.trim().is_empty() {
            continue;
        }
        let k = item.key();
        let item_ts = if item.updated_at_ms > 0 {
            item.updated_at_ms
        } else {
            (item.added_at as i64).saturating_mul(1000)
        };
        let del_ts = tomb.get(&k).copied().unwrap_or(0);
        if del_ts > 0 && item_ts <= del_ts {
            continue;
        }
        if del_ts > 0 && item_ts > del_ts {
            tomb.remove(&k);
            modified = true;
        }
        let mut norm = item.clone();
        norm.updated_at_ms = item_ts;
        if norm.added_at == 0 && item_ts > 0 {
            norm.added_at = (item_ts / 1000) as u64;
        }
        match map.get(&k) {
            None => {
                map.insert(k, norm);
                modified = true;
            }
            Some(existing) if norm.updated_at_ms > existing.updated_at_ms => {
                map.insert(k, norm);
                modified = true;
            }
            Some(_) => {}
        }
    }

    let mut merged: Vec<SyncedLikeItem> = map.into_values().collect();
    merged.sort_by_key(|i| std::cmp::Reverse(i.updated_at_ms));
    merged.truncate(MAX_LIKES_ITEMS);
    prune_tombstones(&mut tomb, now);

    if !modified
        && merged.len() == server_items.len()
        && merged
            .iter()
            .all(|m| server_items.iter().any(|s| s.key() == m.key() && s.updated_at_ms == m.updated_at_ms))
    {
        return (merged, tomb, false);
    }
    (merged, tomb, true)
}

pub fn merge_lists(
    server_lists: &[UserWatchlist],
    server_deleted: &HashMap<String, i64>,
    incoming_lists: &[UserWatchlist],
    incoming_deleted: &[TombstoneEntry],
    now: i64,
) -> (Vec<UserWatchlist>, HashMap<String, i64>, bool) {
    let mut tomb = server_deleted.clone();
    let mut modified = false;

    for entry in incoming_deleted {
        if entry.key.trim().is_empty() {
            continue;
        }
        let ts = if entry.deleted_at_ms > 0 {
            entry.deleted_at_ms.min(now + 60_000)
        } else {
            now
        };
        let prev = tomb.get(&entry.key).copied().unwrap_or(0);
        if ts > prev {
            tomb.insert(entry.key.clone(), ts);
            modified = true;
        }
    }

    let mut map: HashMap<String, UserWatchlist> = HashMap::new();
    for list in server_lists.iter().chain(incoming_lists.iter()) {
        let id = list.id.trim();
        let title = list.title.trim();
        if id.is_empty() || title.is_empty() {
            continue;
        }
        let del_ts = tomb.get(id).copied().unwrap_or(0);
        if del_ts > 0 && list.updated_at_ms <= del_ts {
            continue;
        }
        if del_ts > 0 && list.updated_at_ms > del_ts {
            tomb.remove(id);
            modified = true;
        }
        if let Some(existing) = map.get_mut(id) {
            // Merge metadata by newest updated_at_ms
            if list.updated_at_ms > existing.updated_at_ms {
                existing.title = title.to_string();
                existing.description = list.description.clone();
                existing.updated_at_ms = list.updated_at_ms;
                modified = true;
            }
            // Merge item tombstones
            for (dk, dts) in &list.deleted_items {
                let prev = existing.deleted_items.get(dk).copied().unwrap_or(0);
                if *dts > prev {
                    existing.deleted_items.insert(dk.clone(), *dts);
                    modified = true;
                }
            }
            // Merge items respecting item tombstones
            let mut item_map: HashMap<String, WatchlistItem> = existing
                .items
                .drain(..)
                .map(|i| (i.key(), i))
                .collect();
            for item in &list.items {
                let ik = item.key();
                let item_del = existing.deleted_items.get(&ik).copied().unwrap_or(0);
                if item_del > 0 && item.added_at_ms <= item_del {
                    continue;
                }
                if item_del > 0 && item.added_at_ms > item_del {
                    existing.deleted_items.remove(&ik);
                    modified = true;
                }
                match item_map.get(&ik) {
                    None => {
                        item_map.insert(ik, item.clone());
                        modified = true;
                    }
                    Some(prev) if item.added_at_ms > prev.added_at_ms => {
                        item_map.insert(ik, item.clone());
                        modified = true;
                    }
                    Some(_) => {}
                }
            }
            let mut merged_items: Vec<WatchlistItem> = item_map
                .into_values()
                .filter(|i| existing.deleted_items.get(&i.key()).copied().unwrap_or(0) < i.added_at_ms)
                .collect();
            merged_items.sort_by_key(|i| i.added_at_ms);
            merged_items.truncate(MAX_LIST_ITEMS);
            existing.items = merged_items;
            prune_tombstones(&mut existing.deleted_items, now);
            existing.refresh_cover();
        } else {
            let mut copy = list.clone();
            copy.id = id.to_string();
            copy.title = title.to_string();
            let mut item_map: HashMap<String, WatchlistItem> = HashMap::new();
            for item in copy.items.drain(..) {
                let ik = item.key();
                let item_del = copy.deleted_items.get(&ik).copied().unwrap_or(0);
                if item_del > 0 && item.added_at_ms <= item_del {
                    continue;
                }
                item_map.insert(ik, item);
            }
            let mut merged_items: Vec<WatchlistItem> = item_map.into_values().collect();
            merged_items.sort_by_key(|i| i.added_at_ms);
            merged_items.truncate(MAX_LIST_ITEMS);
            copy.items = merged_items;
            prune_tombstones(&mut copy.deleted_items, now);
            copy.refresh_cover();
            map.insert(copy.id.clone(), copy);
            modified = true;
        }
    }

    let mut merged: Vec<UserWatchlist> = map.into_values().collect();
    merged.sort_by_key(|l| std::cmp::Reverse(l.updated_at_ms));
    merged.truncate(MAX_LISTS);
    prune_tombstones(&mut tomb, now);
    let changed = modified || merged.len() != server_lists.len();
    (merged, tomb, changed)
}

pub fn merge_prefs(current: &UserPrefs, incoming: &UserPrefs) -> (UserPrefs, bool) {
    if incoming.updated_at_ms > current.updated_at_ms {
        let mut next = incoming.clone();
        next.subtitle_styles.font_size_px = next.subtitle_styles.font_size_px.clamp(12.0, 72.0);
        next.subtitle_styles.vertical_offset_pct =
            next.subtitle_styles.vertical_offset_pct.clamp(0.0, 45.0);
        next.subtitle_styles.bg_opacity = next.subtitle_styles.bg_opacity.clamp(0.0, 1.0);
        next.subtitle_styles.sync_offset_secs =
            next.subtitle_styles.sync_offset_secs.clamp(-30.0, 30.0);
        if !matches!(next.video_fit_mode.as_str(), "auto" | "fit" | "fill") {
            next.video_fit_mode = "auto".to_string();
        }
        (next, true)
    } else {
        (current.clone(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_likes_respects_tombstones_and_readd() {
        let server = vec![SyncedLikeItem {
            provider: "moviebox".into(),
            subject_id: "1".into(),
            title: "Dune".into(),
            cover_url: Some("https://img/dune.jpg".into()),
            stype: 1,
            release_year: "2024".into(),
            added_at: 100,
            updated_at_ms: 100_000,
        }];
        let mut server_del = HashMap::new();
        server_del.insert(like_key("moviebox", "2"), 200_000);

        let incoming = vec![
            // Older than tombstone -> must NOT resurrect
            SyncedLikeItem {
                provider: "moviebox".into(),
                subject_id: "2".into(),
                title: "Old".into(),
                cover_url: None,
                stype: 1,
                release_year: "".into(),
                added_at: 150,
                updated_at_ms: 150_000,
            },
            // Newer than tombstone -> must re-add
            SyncedLikeItem {
                provider: "moviebox".into(),
                subject_id: "3".into(),
                title: "Fresh".into(),
                cover_url: None,
                stype: 1,
                release_year: "".into(),
                added_at: 300,
                updated_at_ms: 300_000,
            },
        ];
        let del = vec![TombstoneEntry {
            key: like_key("moviebox", "1"),
            deleted_at_ms: 250_000,
        }];

        let (merged, tomb, changed) = merge_likes(&server, &server_del, &incoming, &del, 400_000);
        assert!(changed);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].subject_id, "3");
        assert!(tomb.contains_key("moviebox::1"));
        assert!(tomb.contains_key("moviebox::2"));
    }

    #[test]
    fn merge_lists_updates_dynamic_cover_and_honors_item_tombstones() {
        let l1 = UserWatchlist {
            id: "wl-1".into(),
            title: "Sci-Fi".into(),
            description: "".into(),
            cover_url: None,
            items: vec![WatchlistItem {
                provider: "moviebox".into(),
                subject_id: "10".into(),
                title: "Arrival".into(),
                cover_url: Some("https://img/arrival.jpg".into()),
                stype: 1,
                release_year: "2016".into(),
                added_at_ms: 1000,
            }],
            deleted_items: HashMap::new(),
            created_at_ms: 1000,
            updated_at_ms: 1000,
        };
        let l2 = UserWatchlist {
            id: "wl-1".into(),
            title: "Sci-Fi Favs".into(),
            description: "Best".into(),
            cover_url: None,
            items: vec![WatchlistItem {
                provider: "moviebox".into(),
                subject_id: "20".into(),
                title: "Interstellar".into(),
                cover_url: Some("https://img/interstellar.jpg".into()),
                stype: 1,
                release_year: "2014".into(),
                added_at_ms: 2000,
            }],
            deleted_items: HashMap::from([("moviebox::10".into(), 2500)]),
            created_at_ms: 1000,
            updated_at_ms: 2500,
        };
        let (merged, _, _) = merge_lists(&[l1], &HashMap::new(), &[l2], &[], 3000);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "Sci-Fi Favs");
        assert_eq!(merged[0].items.len(), 1);
        assert_eq!(merged[0].items[0].subject_id, "20");
        assert_eq!(
            merged[0].cover_url.as_deref(),
            Some("https://img/interstellar.jpg")
        );
    }

    #[test]
    fn merge_history_keeps_latest_progress_and_preserves_metadata() {
        let old = SyncedHistoryItem {
            provider: "moviebox".into(),
            subject_id: "99".into(),
            title: "Show".into(),
            cover_url: Some("https://img/show.jpg".into()),
            stype: 2,
            release_year: "2025".into(),
            season: 1,
            episode: 2,
            timestamp: 100,
            duration_seconds: Some(3600),
            progress_seconds: 300,
            completed: false,
            stream_filename: Some("show.1080p.mkv".into()),
            updated_at_ms: 100_000,
            device_id: Some("web".into()),
        };
        let newer = SyncedHistoryItem {
            progress_seconds: 1200,
            cover_url: None,
            stream_filename: None,
            duration_seconds: None,
            updated_at_ms: 200_000,
            device_id: Some("mobile".into()),
            ..old.clone()
        };
        let (merged, _, changed) =
            merge_history(&[old], &HashMap::new(), &[newer], &[], 300_000);
        assert!(changed);
        assert_eq!(merged[0].progress_seconds, 1200);
        assert_eq!(merged[0].stream_filename.as_deref(), Some("show.1080p.mkv"));
        assert_eq!(merged[0].duration_seconds, Some(3600));
    }

    #[test]
    fn merge_history_replaces_old_episode_without_leaking_duration_or_filename() {
        let ep1 = SyncedHistoryItem {
            provider: "moviebox".into(),
            subject_id: "99".into(),
            title: "Severance".into(),
            cover_url: Some("https://img/sev.jpg".into()),
            stype: 2,
            release_year: "2022".into(),
            season: 1,
            episode: 1,
            timestamp: 100,
            duration_seconds: Some(3200),
            progress_seconds: 3150,
            completed: true,
            stream_filename: Some("Severance.S01E01.1080p.mkv".into()),
            updated_at_ms: 100_000,
            device_id: Some("web".into()),
        };
        let ep2 = SyncedHistoryItem {
            title: "Severance.S01E02.720p.mkv".into(),
            cover_url: None,
            season: 1,
            episode: 2,
            timestamp: 200,
            duration_seconds: None,
            progress_seconds: 420,
            completed: false,
            stream_filename: None,
            updated_at_ms: 200_000,
            device_id: Some("mobile".into()),
            ..ep1.clone()
        };
        let (merged, _, changed) = merge_history(&[ep1], &HashMap::new(), &[ep2], &[], 300_000);
        assert!(changed);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].season, 1);
        assert_eq!(merged[0].episode, 2);
        assert_eq!(merged[0].title, "Severance");
        assert_eq!(merged[0].cover_url.as_deref(), Some("https://img/sev.jpg"));
        assert_eq!(merged[0].progress_seconds, 420);
        assert_eq!(merged[0].duration_seconds, None);
        assert_eq!(merged[0].stream_filename, None);
        assert!(!merged[0].completed);
    }
}
