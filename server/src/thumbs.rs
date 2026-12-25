use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{
    IntoResponse, Response,
    sse::{Event, Sse},
};
use axum::routing::{get, post};
use image::RgbImage;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

use crate::ffmpeg::{active_generation, active_hls_dir, apply_input_headers};
use crate::security::is_safe_filename;
use crate::state::{ApiError, AppState, ThumbEvent, ThumbJob, ThumbSource};

const THUMB_W: u32 = 160;
const THUMB_H: u32 = 90;
const PREVIEW_W: u32 = 240;
const PREVIEW_H: u32 = 135;
const PREVIEW_BUCKET_SECS: u64 = 5;
const PREVIEW_REMOTE_TIMEOUT_SECS: u64 = 35;
const PREVIEW_SEMAPHORE_WAIT_SECS: u64 = 10;
const TILE_COLS: usize = 10;
const TILE_ROWS: usize = 5;
const TILES_PER_SHEET: usize = TILE_COLS * TILE_ROWS;
const SHEET_W: u32 = THUMB_W * TILE_COLS as u32;
const SHEET_H: u32 = THUMB_H * TILE_ROWS as u32;
const SPRITE_JPEG_QUALITY: u8 = 80;

const HLS_HARVEST_POLL_MS: u64 = 1500;
const HLS_HARVEST_MAX_IDLE_POLLS: usize = 20;
const HLS_HARVEST_MAX_DURATION_SECS: u64 = 120 * 60;
const HLS_HARVEST_SAMPLE_STRIDE: usize = 2;
const HLS_HARVEST_BATCH_NOTIFY: usize = 2;

const REMOTE_COARSE_MAX_TILES: usize = 16;
const REMOTE_COARSE_MAX_CONSECUTIVE_FAILURES: usize = 3;
const MAX_THUMB_ENTRIES: usize = 64;

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
static THUMB_RUN_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_THUMB_RUNS: LazyLock<Mutex<HashMap<PathBuf, ActiveThumbRun>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static THUMB_SOURCE_ORDER: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static THUMB_JOB_ORDER: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static PLAYBACK_PRIORITY_UNTIL: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn mark_playback_priority(source_url: &str, secs: u64) {
    if !source_url.starts_with("http://") && !source_url.starts_with("https://") {
        return;
    }
    let until = Instant::now() + Duration::from_secs(secs);
    if let Ok(mut map) = PLAYBACK_PRIORITY_UNTIL.lock() {
        map.retain(|_, v| *v > Instant::now());
        map.insert(source_url.to_string(), until);
    }
}

pub fn is_remote_preview_blocked(source_url: &str) -> bool {
    if !source_url.starts_with("http://") && !source_url.starts_with("https://") {
        return false;
    }
    let now = Instant::now();
    PLAYBACK_PRIORITY_UNTIL
        .lock()
        .map(|mut map| {
            map.retain(|_, v| *v > now);
            map.get(source_url).is_some_and(|until| *until > now)
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct ThumbJobSpec {
    pub job_id: String,
    pub source_url: String,
    pub headers: Vec<(String, String)>,
    pub is_local_file: bool,
    pub hls_dir: Option<PathBuf>,
    pub start_offset_secs: f64,
    pub duration_secs: Option<f64>,
}

struct ActiveThumbRun {
    run_id: u64,
    hls_dir: Option<PathBuf>,
    flush_lock: Arc<Mutex<()>>,
}

struct ActiveRunGuard {
    dir: PathBuf,
    run_id: u64,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = ACTIVE_THUMB_RUNS.lock()
            && map.get(&self.dir).is_some_and(|e| e.run_id == self.run_id)
        {
            map.remove(&self.dir);
        }
    }
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct FrameExtractOpts {
    persist: bool,
    target_w: u32,
    target_h: u32,
    pad_to_exact: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct HlsSegmentInfo {
    filename: String,
    start_secs: f64,
    end_secs: f64,
}

#[derive(Debug, Clone)]
struct TileCue {
    start_secs: f64,
    end_secs: f64,
    sprite_idx: usize,
    col: usize,
    row: usize,
}

fn slot_to_coords(flat_slot: usize) -> (usize, usize, usize) {
    let sprite_idx = (flat_slot / TILES_PER_SHEET) + 1;
    let slot_in_sheet = flat_slot % TILES_PER_SHEET;
    let row = slot_in_sheet / TILE_COLS;
    let col = slot_in_sheet % TILE_COLS;
    (sprite_idx, row, col)
}

fn coords_to_slot(sprite_idx: usize, row: usize, col: usize) -> usize {
    (sprite_idx - 1) * TILES_PER_SHEET + row * TILE_COLS + col
}

struct ProgressiveSpritePacker {
    job_id: String,
    dir: PathBuf,
    cues: Vec<TileCue>,
    occupied_slots: HashSet<usize>,
    skipped_sheets: HashSet<usize>,
    sprite_count: usize,
    cached_sheet_idx: Option<usize>,
    cached_sheet_img: Option<RgbImage>,
    sheet_dirty: bool,
}

impl ProgressiveSpritePacker {
    fn new(job_id: String, dir: PathBuf) -> Self {
        Self {
            job_id,
            dir,
            cues: Vec::new(),
            occupied_slots: HashSet::new(),
            skipped_sheets: HashSet::new(),
            sprite_count: 0,
            cached_sheet_idx: None,
            cached_sheet_img: None,
            sheet_dirty: false,
        }
    }

    fn load_existing_or_new(job_id: String, dir: PathBuf) -> Self {
        let mut packer = Self::new(job_id, dir);
        let vtt_path = packer.dir.join("thumbnails.vtt");
        let Ok(vtt) = std::fs::read_to_string(&vtt_path) else {
            return packer;
        };

        let mut sheet_valid_cache: HashMap<usize, bool> = HashMap::new();
        let mut pending_times: Option<(f64, f64)> = None;
        for line in vtt.lines() {
            let trimmed = line.trim();
            if let Some((start_s, end_s)) = trimmed.split_once("-->") {
                if let (Some(start_secs), Some(end_secs)) =
                    (parse_vtt_secs(start_s.trim()), parse_vtt_secs(end_s.trim()))
                {
                    pending_times = Some((start_secs, end_secs));
                }
                continue;
            }
            if let Some((start_secs, end_secs)) = pending_times.take()
                && let Some(idx_pos) = trimmed.find("sprite_")
                && let Some(hash_pos) = trimmed.find("#xywh=")
            {
                let Some(num_slice) = trimmed.get(idx_pos + 7..) else {
                    continue;
                };
                let sprite_idx = num_slice
                    .split('.')
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let Some(coord_slice) = trimmed.get(hash_pos + 6..) else {
                    continue;
                };
                let coords: Vec<usize> = coord_slice
                    .split(',')
                    .filter_map(|s| s.parse::<usize>().ok())
                    .collect();
                if sprite_idx > 0 && coords.len() >= 2 {
                    let col = coords[0] / (THUMB_W as usize);
                    let row = coords[1] / (THUMB_H as usize);
                    if col >= TILE_COLS || row >= TILE_ROWS {
                        continue;
                    }
                    let sheet_path = packer.dir.join(format!("sprite_{sprite_idx:03}.jpg"));
                    let is_valid = *sheet_valid_cache.entry(sprite_idx).or_insert_with(|| {
                        if !sheet_path.exists() {
                            return false;
                        }
                        let ok = std::fs::read(&sheet_path)
                            .ok()
                            .and_then(|b| image::load_from_memory(&b).ok())
                            .map(|img| img.width() == SHEET_W && img.height() == SHEET_H)
                            .unwrap_or(false);
                        if !ok {
                            // Never overwrite an unreadable or wrong-sized sheet on disk.
                            packer.skipped_sheets.insert(sprite_idx);
                        }
                        ok
                    });
                    if is_valid {
                        let flat_slot = coords_to_slot(sprite_idx, row, col);
                        packer.sprite_count = packer.sprite_count.max(sprite_idx);
                        packer.occupied_slots.insert(flat_slot);
                        packer.cues.push(TileCue {
                            start_secs,
                            end_secs,
                            sprite_idx,
                            col,
                            row,
                        });
                    }
                }
            }
        }
        packer
    }

    fn tile_count(&self) -> usize {
        self.cues.len()
    }

    fn sprite_count(&self) -> usize {
        self.sprite_count
    }

    fn is_dirty(&self) -> bool {
        self.sheet_dirty
    }

    fn covered_until(&self) -> f64 {
        self.cues
            .iter()
            .map(|c| c.end_secs)
            .fold(0.0_f64, f64::max)
    }

    fn next_free_slot(&self) -> usize {
        let mut slot = 0usize;
        loop {
            let sprite_idx = (slot / TILES_PER_SHEET) + 1;
            if self.skipped_sheets.contains(&sprite_idx) {
                slot = sprite_idx * TILES_PER_SHEET;
                continue;
            }
            if !self.occupied_slots.contains(&slot) {
                return slot;
            }
            slot += 1;
        }
    }

    fn add_tile(&mut self, start_secs: f64, end_secs: f64, tile: &RgbImage) -> Result<bool, String> {
        let safe_start = start_secs.max(0.0);
        if self
            .cues
            .iter()
            .any(|c| (c.start_secs - safe_start).abs() < 1.0)
        {
            return Ok(false);
        }

        let (flat_slot, sprite_idx, row, col) = loop {
            let candidate_slot = self.next_free_slot();
            let (s_idx, r, c) = slot_to_coords(candidate_slot);
            if self.ensure_sheet_loaded(s_idx)? {
                break (candidate_slot, s_idx, r, c);
            }
        };

        if let Some(sheet) = self.cached_sheet_img.as_mut() {
            copy_tile_into_sheet(sheet, col, row, tile);
            self.sheet_dirty = true;
        }

        self.sprite_count = self.sprite_count.max(sprite_idx);
        self.occupied_slots.insert(flat_slot);
        self.cues.push(TileCue {
            start_secs: safe_start,
            end_secs: end_secs.max(safe_start + 0.5),
            sprite_idx,
            col,
            row,
        });
        Ok(true)
    }

    /// Returns `Ok(true)` when `sprite_idx` is loaded and safe to update, or `Ok(false)` when
    /// an existing file on disk is unreadable/wrong-sized and has been skipped to preserve it.
    fn ensure_sheet_loaded(&mut self, sprite_idx: usize) -> Result<bool, String> {
        if self.skipped_sheets.contains(&sprite_idx) {
            return Ok(false);
        }
        if self.cached_sheet_idx == Some(sprite_idx) && self.cached_sheet_img.is_some() {
            return Ok(true);
        }
        if self.sheet_dirty
            && let (Some(prev_idx), Some(prev_img)) =
                (self.cached_sheet_idx, self.cached_sheet_img.as_ref())
        {
            write_sheet_jpeg_atomic(&self.dir, prev_idx, prev_img)?;
            self.sheet_dirty = false;
        }
        let sheet_path = self.dir.join(format!("sprite_{sprite_idx:03}.jpg"));
        let img = if sheet_path.exists() {
            match std::fs::read(&sheet_path)
                .ok()
                .and_then(|bytes| image::load_from_memory(&bytes).ok())
            {
                Some(decoded) => {
                    let rgb = decoded.to_rgb8();
                    if rgb.width() == SHEET_W && rgb.height() == SHEET_H {
                        rgb
                    } else {
                        self.skipped_sheets.insert(sprite_idx);
                        return Ok(false);
                    }
                }
                None => {
                    self.skipped_sheets.insert(sprite_idx);
                    return Ok(false);
                }
            }
        } else {
            RgbImage::new(SHEET_W, SHEET_H)
        };
        self.cached_sheet_idx = Some(sprite_idx);
        self.cached_sheet_img = Some(img);
        Ok(true)
    }

    fn render_vtt(&self) -> String {
        let mut sorted = self.cues.clone();
        sorted.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        let mut per_sheet_counts: HashMap<usize, usize> = HashMap::new();
        for cue in &sorted {
            *per_sheet_counts.entry(cue.sprite_idx).or_insert(0) += 1;
        }

        let mut out = String::from("WEBVTT\n\n");
        for (i, cue) in sorted.iter().enumerate() {
            let mut end = cue.end_secs.max(cue.start_secs + 0.1);
            if let Some(next) = sorted.get(i + 1)
                && next.start_secs > cue.start_secs
                && end > next.start_secs
            {
                end = next.start_secs;
            }
            let x = (cue.col as u32) * THUMB_W;
            let y = (cue.row as u32) * THUMB_H;
            let sheet_ver = per_sheet_counts.get(&cue.sprite_idx).copied().unwrap_or(0);
            out.push_str(&format!(
                "{} --> {}\n/api/thumbs/{}/sprite_{:03}.jpg?v={sheet_ver}#xywh={x},{y},{THUMB_W},{THUMB_H}\n\n",
                format_vtt_secs(cue.start_secs),
                format_vtt_secs(end),
                self.job_id,
                cue.sprite_idx,
            ));
        }
        out
    }

    fn flush_if_current(
        &mut self,
        run_id: u64,
        flush_lock: &Mutex<()>,
    ) -> Result<Option<(usize, usize, f64)>, String> {
        let _guard = flush_lock
            .lock()
            .map_err(|_| "Thumb flush lock poisoned".to_string())?;
        if !is_run_current(&self.dir, run_id) {
            return Ok(None);
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("Failed creating thumb dir: {e}"))?;
        if self.sheet_dirty
            && let (Some(idx), Some(img)) = (self.cached_sheet_idx, self.cached_sheet_img.as_ref())
        {
            if !is_run_current(&self.dir, run_id) {
                return Ok(None);
            }
            write_sheet_jpeg_atomic(&self.dir, idx, img)?;
            self.sheet_dirty = false;
        }
        if !is_run_current(&self.dir, run_id) {
            return Ok(None);
        }
        let vtt = self.render_vtt();
        write_file_atomic(&self.dir.join("thumbnails.vtt"), vtt.as_bytes(), "vtt")?;
        Ok(Some((self.sprite_count, self.cues.len(), self.covered_until())))
    }

    #[cfg(test)]
    fn flush(&mut self) -> Result<(usize, usize, f64), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("Failed creating thumb dir: {e}"))?;
        if self.sheet_dirty
            && let (Some(idx), Some(img)) = (self.cached_sheet_idx, self.cached_sheet_img.as_ref())
        {
            write_sheet_jpeg_atomic(&self.dir, idx, img)?;
            self.sheet_dirty = false;
        }
        let vtt = self.render_vtt();
        write_file_atomic(&self.dir.join("thumbnails.vtt"), vtt.as_bytes(), "vtt")?;
        Ok((self.sprite_count, self.cues.len(), self.covered_until()))
    }
}

#[derive(Deserialize)]
struct StartThumbRequest {
    job_id: String,
    duration_secs: f64,
}

async fn start_thumbs_handler(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartThumbRequest>,
) -> Result<impl IntoResponse, ApiError> {
    if !is_safe_filename(&req.job_id) || !req.duration_secs.is_finite() || req.duration_secs <= 10.0
    {
        return Err(ApiError::bad_request(
            "Invalid job_id or duration_secs (must be finite and > 10)",
        ));
    }

    let source = state
        .thumb_sources
        .read()
        .await
        .get(&req.job_id)
        .map(|s| (s.source_url.clone(), s.headers.clone(), s.is_local_file))
        .ok_or_else(|| ApiError::not_found("Unknown thumbnail preview source"))?;

    let vtt_url = start_progressive_thumb_job(
        Arc::clone(&state),
        ThumbJobSpec {
            job_id: req.job_id.clone(),
            source_url: source.0,
            headers: source.1,
            is_local_file: source.2,
            hls_dir: None,
            start_offset_secs: 0.0,
            duration_secs: Some(req.duration_secs),
        },
    );

    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "started": true,
            "job_id": req.job_id,
            "vtt_url": vtt_url,
        })),
    ))
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/thumbs/start", post(start_thumbs_handler))
        .route("/api/thumbs/events", get(thumbs_sse))
        .route("/api/thumbs/events/{job_id}", get(thumbs_sse_job))
        .route("/api/thumbs/frame/{job_id}", get(serve_thumb_frame))
        .route("/api/thumbs/{job_id}/{file}", get(serve_thumb_asset))
}

pub async fn register_thumb_source(
    state: &AppState,
    job_id: &str,
    source_url: String,
    headers: Vec<(String, String)>,
    is_local_file: bool,
) {
    let evicted = if let Ok(mut order) = THUMB_SOURCE_ORDER.lock() {
        order.retain(|k| k != job_id);
        order.push_back(job_id.to_string());
        let mut stale = Vec::new();
        while order.len() > MAX_THUMB_ENTRIES {
            if let Some(old) = order.pop_front() {
                stale.push(old);
            }
        }
        stale
    } else {
        Vec::new()
    };

    let mut sources = state.thumb_sources.write().await;
    for old in evicted {
        sources.remove(&old);
    }
    sources.insert(
        job_id.to_string(),
        ThumbSource {
            source_url,
            headers,
            is_local_file,
        },
    );
}

pub fn pick_interval_secs(duration_secs: Option<f64>) -> f64 {
    match duration_secs {
        Some(d) if d <= 90.0 => 2.0,
        Some(d) if d <= 600.0 => 4.0,
        Some(d) if d <= 2400.0 => 8.0,
        _ => 10.0,
    }
}

fn is_hls_coverage_complete(
    saw_endlist: bool,
    initial_start_offset: f64,
    duration_secs: Option<f64>,
    covered_until: f64,
) -> bool {
    saw_endlist
        && initial_start_offset <= 15.0
        && duration_secs.is_some_and(|d| d.is_finite() && d > 0.0 && covered_until >= d * 0.90)
}

fn is_run_current(dir: &Path, run_id: u64) -> bool {
    ACTIVE_THUMB_RUNS
        .lock()
        .map(|map| map.get(dir).is_some_and(|e| e.run_id == run_id))
        .unwrap_or(false)
}

fn emit_thumb_event(state: &AppState, job: &ThumbJob, event: ThumbEvent) {
    if let Ok(mut lock) = job.status.lock() {
        *lock = event.clone();
    }
    let _ = state.thumb_tx.send(event);
}

fn try_claim_run(
    dir: &Path,
    new_hls_dir: Option<&Path>,
    existing_status: Option<&ThumbEvent>,
    run_id: u64,
) -> Option<Arc<Mutex<()>>> {
    let is_failed = existing_status.is_some_and(|s| s.status == "failed");
    let is_complete = existing_status.and_then(|s| s.complete).unwrap_or(false);
    let mut map = ACTIVE_THUMB_RUNS.lock().ok()?;

    if let Some(entry) = map.get(dir) {
        let same_hls = entry.hls_dir.as_deref() == new_hls_dir;
        if new_hls_dir.is_some() && !same_hls {
            let flush_lock = Arc::clone(&entry.flush_lock);
            map.insert(
                dir.to_path_buf(),
                ActiveThumbRun {
                    run_id,
                    hls_dir: new_hls_dir.map(Path::to_path_buf),
                    flush_lock: Arc::clone(&flush_lock),
                },
            );
            return Some(flush_lock);
        }
        return None;
    }

    if existing_status.is_some() && !is_failed && is_complete && new_hls_dir.is_none() {
        return None;
    }

    let flush_lock = Arc::new(Mutex::new(()));
    map.insert(
        dir.to_path_buf(),
        ActiveThumbRun {
            run_id,
            hls_dir: new_hls_dir.map(Path::to_path_buf),
            flush_lock: Arc::clone(&flush_lock),
        },
    );
    Some(flush_lock)
}

async fn insert_thumb_job_bounded(state: &AppState, job_id: String, job: Arc<ThumbJob>) {
    let evicted = if let Ok(mut order) = THUMB_JOB_ORDER.lock() {
        order.retain(|k| k != &job_id);
        order.push_back(job_id.clone());
        let mut stale = Vec::new();
        while order.len() > MAX_THUMB_ENTRIES {
            if let Some(old) = order.pop_front() {
                stale.push(old);
            }
        }
        stale
    } else {
        Vec::new()
    };

    let mut jobs = state.thumb_jobs.write().await;
    for old in evicted {
        jobs.remove(&old);
    }
    jobs.insert(job_id, job);
}

pub fn start_progressive_thumb_job(state: Arc<AppState>, spec: ThumbJobSpec) -> Option<String> {
    if !is_safe_filename(&spec.job_id) {
        return None;
    }
    let dir = state.paths.thumbs_dir.join(&spec.job_id);
    let vtt_path = dir.join("thumbnails.vtt");
    let expected_vtt_url = format!("/api/thumbs/{}/thumbnails.vtt", spec.job_id);

    if vtt_path.exists() {
        let prev_complete = state
            .thumb_jobs
            .try_read()
            .ok()
            .and_then(|jobs| {
                jobs.get(&spec.job_id)
                    .and_then(|j| j.status.lock().ok().and_then(|s| s.complete))
            })
            .unwrap_or(false);
        if prev_complete || (spec.is_local_file && spec.hls_dir.is_none()) {
            let (cue_count, parsed_covered) = parse_existing_vtt_summary(&vtt_path);
            let ready = ThumbEvent {
                job_id: spec.job_id.clone(),
                status: "ready".to_string(),
                ready_sprites: count_sprites(&dir),
                vtt_url: Some(expected_vtt_url.clone()),
                error: None,
                tile_count: (cue_count > 0).then_some(cue_count),
                covered_until: parsed_covered.or(spec.duration_secs),
                complete: Some(true),
            };
            let _ = state.thumb_tx.send(ready);
            return Some(expected_vtt_url);
        }
    }

    if !spec.is_local_file
        && spec.hls_dir.is_none()
        && !spec.duration_secs.is_some_and(|d| d.is_finite() && d > 10.0)
    {
        return None;
    }

    let state_clone = Arc::clone(&state);
    tokio::spawn(async move {
        let run_id = THUMB_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let existing_status = state_clone
            .thumb_jobs
            .read()
            .await
            .get(&spec.job_id)
            .and_then(|j| j.status.lock().ok().map(|s| s.clone()));

        let Some(flush_lock) = try_claim_run(
            &dir,
            spec.hls_dir.as_deref(),
            existing_status.as_ref(),
            run_id,
        ) else {
            return;
        };
        let _active_guard = ActiveRunGuard {
            dir: dir.clone(),
            run_id,
        };

        let initial_event = ThumbEvent {
            job_id: spec.job_id.clone(),
            status: "generating".to_string(),
            ready_sprites: 0,
            vtt_url: None,
            error: None,
            tile_count: Some(0),
            covered_until: None,
            complete: Some(false),
        };
        let job = Arc::new(ThumbJob {
            id: spec.job_id.clone(),
            dir: dir.clone(),
            status: Mutex::new(initial_event.clone()),
        });
        insert_thumb_job_bounded(&state_clone, spec.job_id.clone(), Arc::clone(&job)).await;
        emit_thumb_event(&state_clone, &job, initial_event);

        if spec.is_local_file && spec.hls_dir.is_none() {
            let res = generate_sprites_and_vtt(
                &spec.job_id,
                &dir,
                &spec.source_url,
                &spec.headers,
                spec.duration_secs,
            )
            .await;

            let event = match res {
                Ok((sprites, vtt_url, cue_count)) => ThumbEvent {
                    job_id: spec.job_id.clone(),
                    status: "ready".to_string(),
                    ready_sprites: sprites,
                    vtt_url: Some(vtt_url),
                    error: None,
                    tile_count: Some(cue_count),
                    covered_until: spec.duration_secs,
                    complete: Some(true),
                },
                Err(err) => ThumbEvent {
                    job_id: spec.job_id.clone(),
                    status: "failed".to_string(),
                    ready_sprites: 0,
                    vtt_url: None,
                    error: Some(err),
                    tile_count: Some(0),
                    covered_until: None,
                    complete: Some(false),
                },
            };
            if is_run_current(&dir, run_id) {
                emit_thumb_event(&state_clone, &job, event);
            }
        } else if let Some(hls_dir) = spec.hls_dir.clone() {
            harvest_hls_segments(state_clone, job, spec, hls_dir, run_id, flush_lock).await;
        } else {
            harvest_remote_coarse_mp4(state_clone, job, spec, run_id, flush_lock).await;
        }
    });

    None
}

async fn flush_packer_blocking(
    mut packer: ProgressiveSpritePacker,
    run_id: u64,
    flush_lock: Arc<Mutex<()>>,
) -> (
    ProgressiveSpritePacker,
    Result<Option<(usize, usize, f64)>, String>,
) {
    match tokio::task::spawn_blocking(move || {
        let res = packer.flush_if_current(run_id, &flush_lock);
        (packer, res)
    })
    .await
    {
        Ok(pair) => pair,
        Err(e) => (
            ProgressiveSpritePacker::new(String::new(), PathBuf::new()),
            Err(format!("Sprite flush task failed: {e}")),
        ),
    }
}

async fn add_tile_blocking(
    mut packer: ProgressiveSpritePacker,
    jpeg_bytes: Vec<u8>,
    start_secs: f64,
    end_secs: f64,
) -> (ProgressiveSpritePacker, Result<bool, String>) {
    match tokio::task::spawn_blocking(move || {
        let res = image::load_from_memory(&jpeg_bytes)
            .map(|img| img.to_rgb8())
            .map_err(|e| format!("Failed decoding tile JPEG: {e}"))
            .and_then(|rgb| packer.add_tile(start_secs, end_secs, &rgb));
        (packer, res)
    })
    .await
    {
        Ok(pair) => pair,
        Err(e) => (
            ProgressiveSpritePacker::new(String::new(), PathBuf::new()),
            Err(format!("Tile pack task failed: {e}")),
        ),
    }
}

fn emit_progressive_ready(
    state: &AppState,
    job: &ThumbJob,
    job_id: &str,
    ready_sprites: usize,
    tile_count: usize,
    covered_until: f64,
    complete: bool,
) {
    emit_thumb_event(
        state,
        job,
        ThumbEvent {
            job_id: job_id.to_string(),
            status: "ready".to_string(),
            ready_sprites,
            vtt_url: Some(format!("/api/thumbs/{job_id}/thumbnails.vtt?v={tile_count}")),
            error: None,
            tile_count: Some(tile_count),
            covered_until: Some(covered_until),
            complete: Some(complete),
        },
    );
}

fn remove_stale_sprites(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().to_string();
        if (name.starts_with("sprite_") && name.ends_with(".jpg")) || name == "thumbnails.vtt" {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

async fn snapshot_hls_session(
    state: &AppState,
    hls_dir: &Path,
) -> Option<(u64, PathBuf, f64)> {
    let sessions = state.transcodes.read().await;
    sessions
        .values()
        .find(|s| s.work_dir == hls_dir || hls_dir.parent() == Some(s.work_dir.as_path()))
        .map(|s| {
            let generation = active_generation(s);
            let active_dir = active_hls_dir(s);
            let offset = s.start_offset_secs.lock().map(|g| *g).unwrap_or(0.0);
            (generation, active_dir, offset)
        })
}

async fn harvest_hls_segments(
    state: Arc<AppState>,
    job: Arc<ThumbJob>,
    spec: ThumbJobSpec,
    hls_dir: PathBuf,
    run_id: u64,
    flush_lock: Arc<Mutex<()>>,
) {
    let dir = job.dir.clone();
    if let Err(err) = tokio::fs::create_dir_all(&dir).await {
        if is_run_current(&dir, run_id) {
            emit_thumb_event(
                &state,
                &job,
                ThumbEvent {
                    job_id: spec.job_id.clone(),
                    status: "failed".to_string(),
                    ready_sprites: 0,
                    vtt_url: None,
                    error: Some(format!("Failed creating thumb dir: {err}")),
                    tile_count: Some(0),
                    covered_until: None,
                    complete: Some(false),
                },
            );
        }
        return;
    }

    let mut packer = ProgressiveSpritePacker::load_existing_or_new(spec.job_id.clone(), dir.clone());
    let mut has_emitted_first = packer.tile_count() > 0;
    if has_emitted_first {
        emit_progressive_ready(
            &state,
            &job,
            &spec.job_id,
            packer.sprite_count(),
            packer.tile_count(),
            packer.covered_until(),
            false,
        );
    }

    let initial_start_offset = spec.start_offset_secs.max(0.0);
    let started = Instant::now();
    let max_duration = Duration::from_secs(HLS_HARVEST_MAX_DURATION_SECS);
    let mut seen_segments: HashSet<String> = HashSet::new();
    let mut cached_init: Option<(String, Vec<u8>)> = None;
    let mut current_gen: Option<u64> = None;
    let mut current_hls_dir = hls_dir.clone();
    let mut current_offset = initial_start_offset;
    let mut idle_polls = 0usize;
    let mut unnotified_tiles = 0usize;
    let mut ever_saw_transcode = false;
    let mut saw_endlist = false;

    loop {
        if !is_run_current(&dir, run_id) || started.elapsed() >= max_duration {
            break;
        }

        let live_snapshot = snapshot_hls_session(&state, &hls_dir).await;
        let mut session_gone = false;
        if let Some((generation, active_dir, off)) = live_snapshot {
            ever_saw_transcode = true;
            if current_gen != Some(generation) || (off - current_offset).abs() > 0.5 {
                current_gen = Some(generation);
                current_hls_dir = active_dir;
                current_offset = off.max(0.0);
                seen_segments.clear();
                cached_init = None;
                idle_polls = 0;
            }
        } else if ever_saw_transcode {
            session_gone = true;
        }

        let mut made_progress = false;
        if let Ok(master) = tokio::fs::read_to_string(current_hls_dir.join("master.m3u8")).await
            && let Some(video_pl_name) = parse_video_playlist_from_master(&master)
            && let Ok(playlist) = tokio::fs::read_to_string(current_hls_dir.join(video_pl_name)).await
        {
            let (init_opt, segments, has_endlist) = parse_completed_hls_segments(&playlist);
            saw_endlist = has_endlist;

            if let Some(init_name) = init_opt {
                if cached_init.as_ref().is_none_or(|(n, _)| n != &init_name)
                    && let Ok(bytes) = tokio::fs::read(current_hls_dir.join(&init_name)).await
                    && !bytes.is_empty()
                {
                    cached_init = Some((init_name, bytes));
                }

                if let Some((_, init_bytes)) = cached_init.as_ref() {
                    let tile_opts = FrameExtractOpts {
                        persist: false,
                        target_w: THUMB_W,
                        target_h: THUMB_H,
                        pad_to_exact: true,
                    };
                    for (seg_idx, seg) in segments.iter().enumerate() {
                        if !is_run_current(&dir, run_id) {
                            return;
                        }
                        if !seg_idx.is_multiple_of(HLS_HARVEST_SAMPLE_STRIDE) {
                            continue;
                        }
                        if !seen_segments.insert(seg.filename.clone()) {
                            continue;
                        }

                        // Snapshot generation and offset before extracting each tile.
                        let snap_before = snapshot_hls_session(&state, &hls_dir).await;
                        let (snap_gen, snap_dir, snap_offset) = match snap_before {
                            Some((g, d, o)) => (Some(g), d, o.max(0.0)),
                            None => (current_gen, current_hls_dir.clone(), current_offset),
                        };
                        if snap_gen != current_gen {
                            seen_segments.remove(&seg.filename);
                            break;
                        }

                        let Ok(seg_bytes) = tokio::fs::read(snap_dir.join(&seg.filename)).await
                        else {
                            seen_segments.remove(&seg.filename);
                            continue;
                        };
                        if seg_bytes.is_empty() {
                            seen_segments.remove(&seg.filename);
                            continue;
                        }

                        let tmp_out = make_temp_file_in_dir(&dir, "hls_tile", "jpg");
                        match extract_frame_from_fmp4_bytes_sized(
                            &tmp_out,
                            init_bytes.clone(),
                            seg_bytes,
                            &tile_opts,
                        )
                        .await
                        {
                            Ok(jpeg) => {
                                // Skip committing if generation changed mid-extraction.
                                let after_gen =
                                    snapshot_hls_session(&state, &hls_dir).await.map(|(g, _, _)| g);
                                if snap_gen.is_some() && after_gen != snap_gen {
                                    break;
                                }
                                if !is_run_current(&dir, run_id) {
                                    return;
                                }

                                let next_sampled_end = segments
                                    .get(seg_idx + HLS_HARVEST_SAMPLE_STRIDE)
                                    .map(|next| next.start_secs)
                                    .unwrap_or_else(|| {
                                        let seg_dur = (seg.end_secs - seg.start_secs).max(0.5);
                                        seg.start_secs
                                            + seg_dur * (HLS_HARVEST_SAMPLE_STRIDE as f64)
                                    });
                                let abs_start = snap_offset + seg.start_secs;
                                let abs_end = snap_offset + next_sampled_end.max(seg.end_secs);
                                let (updated, add_res) =
                                    add_tile_blocking(packer, jpeg, abs_start, abs_end).await;
                                packer = updated;
                                if packer.job_id.is_empty() {
                                    break;
                                }
                                if matches!(add_res, Ok(true)) {
                                    made_progress = true;
                                    idle_polls = 0;
                                    unnotified_tiles += 1;
                                    if !has_emitted_first
                                        || unnotified_tiles >= HLS_HARVEST_BATCH_NOTIFY
                                    {
                                        let (updated, flush_res) = flush_packer_blocking(
                                            packer,
                                            run_id,
                                            Arc::clone(&flush_lock),
                                        )
                                        .await;
                                        packer = updated;
                                        if let Ok(Some((sprites, tiles, covered))) = flush_res {
                                            emit_progressive_ready(
                                                &state,
                                                &job,
                                                &spec.job_id,
                                                sprites,
                                                tiles,
                                                covered,
                                                false,
                                            );
                                            has_emitted_first = true;
                                            unnotified_tiles = 0;
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                // Skip unreadable segment cleanly without stalling the harvester.
                            }
                        }
                    }
                }
            }
        }

        if packer.job_id.is_empty() || saw_endlist || session_gone {
            break;
        }
        if !made_progress {
            idle_polls += 1;
            if idle_polls >= HLS_HARVEST_MAX_IDLE_POLLS {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(HLS_HARVEST_POLL_MS)).await;
    }

    if !is_run_current(&dir, run_id) || packer.job_id.is_empty() {
        return;
    }

    if packer.tile_count() > 0 {
        let complete = is_hls_coverage_complete(
            saw_endlist,
            initial_start_offset,
            spec.duration_secs,
            packer.covered_until(),
        );
        if packer.is_dirty() || !has_emitted_first {
            let (updated, flush_res) =
                flush_packer_blocking(packer, run_id, Arc::clone(&flush_lock)).await;
            packer = updated;
            if let Ok(Some((sprites, tiles, covered))) = flush_res {
                emit_progressive_ready(
                    &state,
                    &job,
                    &spec.job_id,
                    sprites,
                    tiles,
                    covered,
                    complete,
                );
                return;
            }
        }
        emit_progressive_ready(
            &state,
            &job,
            &spec.job_id,
            packer.sprite_count(),
            packer.tile_count(),
            packer.covered_until(),
            complete,
        );
    } else {
        emit_thumb_event(
            &state,
            &job,
            ThumbEvent {
                job_id: spec.job_id.clone(),
                status: "failed".to_string(),
                ready_sprites: 0,
                vtt_url: None,
                error: Some("No HLS segments available for thumbnails".to_string()),
                tile_count: Some(0),
                covered_until: None,
                complete: Some(false),
            },
        );
    }
}

fn compute_remote_coarse_timestamps(duration_secs: f64) -> Vec<(f64, f64, f64)> {
    if !duration_secs.is_finite() || duration_secs <= 10.0 {
        return Vec::new();
    }
    let mut first_t = (duration_secs * 0.03).max(5.0);
    if first_t >= duration_secs {
        first_t = (duration_secs * 0.1).min(duration_secs - 0.5).max(0.0);
    }
    let last_t = (duration_secs * 0.96).max(first_t).min(duration_secs);
    let span = (last_t - first_t).max(0.0);
    let count = ((span / 4.0).ceil() as usize + 1).clamp(1, REMOTE_COARSE_MAX_TILES);
    let step = if count > 1 {
        span / (count - 1) as f64
    } else {
        span
    };

    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        let ts = if count == 1 {
            first_t
        } else {
            first_t + (i as f64) * step
        };
        let cue_start = if i == 0 {
            0.0
        } else {
            (ts - step * 0.5).max(0.0)
        };
        let cue_end = if i + 1 == count {
            duration_secs
        } else {
            (ts + step * 0.5).min(duration_secs)
        };
        samples.push((ts, cue_start, cue_end.max(cue_start + 0.5)));
    }
    samples
}

async fn harvest_remote_coarse_mp4(
    state: Arc<AppState>,
    job: Arc<ThumbJob>,
    spec: ThumbJobSpec,
    run_id: u64,
    flush_lock: Arc<Mutex<()>>,
) {
    let Some(dur) = spec.duration_secs else {
        return;
    };
    let samples = compute_remote_coarse_timestamps(dur);
    if samples.is_empty() {
        return;
    }

    let dir = job.dir.clone();
    if let Err(err) = tokio::fs::create_dir_all(&dir).await {
        if is_run_current(&dir, run_id) {
            emit_thumb_event(
                &state,
                &job,
                ThumbEvent {
                    job_id: spec.job_id.clone(),
                    status: "failed".to_string(),
                    ready_sprites: 0,
                    vtt_url: None,
                    error: Some(format!("Failed creating thumb dir: {err}")),
                    tile_count: Some(0),
                    covered_until: None,
                    complete: Some(false),
                },
            );
        }
        return;
    }
    remove_stale_sprites(&dir);

    let mut packer = ProgressiveSpritePacker::new(spec.job_id.clone(), dir.clone());
    let tile_opts = FrameExtractOpts {
        persist: false,
        target_w: THUMB_W,
        target_h: THUMB_H,
        pad_to_exact: true,
    };

    let mut consecutive_failures = 0usize;
    let mut aborted_early = false;
    let mut emitted_complete = false;
    let mut last_err = String::new();
    let total = samples.len();

    for (idx, (seek_ts, cue_start, cue_end)) in samples.into_iter().enumerate() {
        if !is_run_current(&dir, run_id) {
            return;
        }
        let permit = match tokio::time::timeout(
            Duration::from_secs(PREVIEW_SEMAPHORE_WAIT_SECS),
            Arc::clone(&state.thumb_frame_semaphore).acquire_owned(),
        )
        .await
        {
            Ok(Ok(p)) => p,
            _ => {
                consecutive_failures += 1;
                last_err = "Preview frame extractor busy".to_string();
                if consecutive_failures >= REMOTE_COARSE_MAX_CONSECUTIVE_FAILURES {
                    aborted_early = true;
                    break;
                }
                continue;
            }
        };

        let tmp_out = make_temp_file_in_dir(&dir, "coarse_tile", "jpg");
        let fetch_res = extract_single_frame_jpeg_sized(
            &tmp_out,
            &spec.source_url,
            &spec.headers,
            seek_ts,
            PREVIEW_REMOTE_TIMEOUT_SECS,
            &tile_opts,
        )
        .await;
        drop(permit);

        match fetch_res {
            Ok(jpeg) => {
                consecutive_failures = 0;
                let (updated, add_res) =
                    add_tile_blocking(packer, jpeg, cue_start, cue_end).await;
                packer = updated;
                if packer.job_id.is_empty() {
                    aborted_early = true;
                    break;
                }
                if matches!(add_res, Ok(true)) {
                    let (updated, flush_res) =
                        flush_packer_blocking(packer, run_id, Arc::clone(&flush_lock)).await;
                    packer = updated;
                    if let Ok(Some((sprites, tiles, covered))) = flush_res {
                        let is_last = idx + 1 == total;
                        if is_last {
                            emitted_complete = true;
                        }
                        emit_progressive_ready(
                            &state,
                            &job,
                            &spec.job_id,
                            sprites,
                            tiles,
                            covered,
                            is_last,
                        );
                    }
                }
            }
            Err(err) => {
                consecutive_failures += 1;
                last_err = err;
                if consecutive_failures >= REMOTE_COARSE_MAX_CONSECUTIVE_FAILURES {
                    aborted_early = true;
                    break;
                }
            }
        }
    }

    if !is_run_current(&dir, run_id) || packer.job_id.is_empty() {
        return;
    }

    if packer.tile_count() > 0 {
        if aborted_early || !emitted_complete {
            emit_progressive_ready(
                &state,
                &job,
                &spec.job_id,
                packer.sprite_count(),
                packer.tile_count(),
                packer.covered_until(),
                !aborted_early,
            );
        }
    } else {
        emit_thumb_event(
            &state,
            &job,
            ThumbEvent {
                job_id: spec.job_id.clone(),
                status: "failed".to_string(),
                ready_sprites: 0,
                vtt_url: None,
                error: Some(if last_err.is_empty() {
                    "Remote coarse thumbnail pass failed".to_string()
                } else {
                    last_err
                }),
                tile_count: Some(0),
                covered_until: None,
                complete: Some(false),
            },
        );
    }
}

async fn generate_sprites_and_vtt(
    job_id: &str,
    dir: &Path,
    source_url: &str,
    headers: &[(String, String)],
    duration_secs: Option<f64>,
) -> Result<(usize, String, usize), String> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("Failed creating thumb dir: {e}"))?;

    let interval_secs = pick_interval_secs(duration_secs);
    let vf = format!(
        "fps=1/{interval_secs},scale={THUMB_W}:{THUMB_H}:force_original_aspect_ratio=decrease,pad={THUMB_W}:{THUMB_H}:(ow-iw)/2:(oh-ih)/2,tile={TILE_COLS}x{TILE_ROWS}"
    );
    let out_pattern = dir.join("sprite_%03d.jpg");

    let mut cmd = Command::new("ffmpeg");
    cmd.kill_on_drop(true);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    apply_input_headers(&mut cmd, source_url, headers);
    if interval_secs >= 8.0 {
        cmd.args(["-skip_frame", "nokey"]);
    }
    cmd.args(["-threads", "2", "-i", source_url, "-vf", &vf, "-q:v", "4"]);
    cmd.arg(&out_pattern);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    let output = run_ffmpeg_with_host_lease(source_url, cmd, Duration::from_secs(180))
        .await
        .map_err(|e| format!("ffmpeg thumbnail failed: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg thumbnail failed: {stderr}"));
    }

    let sprite_count = count_sprites(dir);
    if sprite_count == 0 {
        return Err("No sprite sheets produced".to_string());
    }

    let vtt = build_thumbnails_vtt(job_id, sprite_count, duration_secs, interval_secs);
    let cue_count = vtt.lines().filter(|l| l.contains(" --> ")).count();
    let vtt_path = dir.join("thumbnails.vtt");
    write_file_atomic(&vtt_path, vtt.as_bytes(), "vtt")?;

    Ok((
        sprite_count,
        format!("/api/thumbs/{job_id}/thumbnails.vtt"),
        cue_count,
    ))
}

pub fn build_thumbnails_vtt(
    job_id: &str,
    sprite_count: usize,
    duration_secs: Option<f64>,
    interval_secs: f64,
) -> String {
    let max_cues = duration_secs
        .map(|d| ((d / interval_secs).ceil() as usize).max(1))
        .unwrap_or(sprite_count * TILES_PER_SHEET);

    let mut out = String::from("WEBVTT\n\n");
    let mut cue_idx = 0usize;
    for sprite_idx in 1..=sprite_count {
        for row in 0..TILE_ROWS {
            for col in 0..TILE_COLS {
                if cue_idx >= max_cues {
                    return out;
                }
                let start = (cue_idx as f64) * interval_secs;
                let end = ((cue_idx + 1) as f64) * interval_secs;
                let x = (col as u32) * THUMB_W;
                let y = (row as u32) * THUMB_H;
                out.push_str(&format!(
                    "{} --> {}\n/api/thumbs/{job_id}/sprite_{sprite_idx:03}.jpg#xywh={x},{y},{THUMB_W},{THUMB_H}\n\n",
                    format_vtt_secs(start),
                    format_vtt_secs(end),
                ));
                cue_idx += 1;
            }
        }
    }
    out
}

fn format_vtt_secs(seconds: f64) -> String {
    let total_ms = (seconds * 1000.0).round().max(0.0) as u64;
    let h = total_ms / 3_600_000;
    let m = (total_ms % 3_600_000) / 60_000;
    let s = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

fn parse_vtt_secs(raw: &str) -> Option<f64> {
    let (hms, ms_str) = raw.trim().split_once('.')?;
    let mut parts = hms.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let ms: f64 = ms_str.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s + ms / 1000.0)
}

fn parse_existing_vtt_summary(path: &Path) -> (usize, Option<f64>) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return (0, None);
    };
    let mut count = 0usize;
    let mut max_end: Option<f64> = None;
    for line in content.lines() {
        if let Some((_, end_part)) = line.split_once(" --> ") {
            count += 1;
            if let Some(secs) = parse_vtt_secs(end_part) {
                max_end = Some(max_end.map_or(secs, |m| m.max(secs)));
            }
        }
    }
    (count, max_end)
}

fn count_sprites(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.starts_with("sprite_") && name.ends_with(".jpg") && !name.contains(".tmp")
        })
        .count()
}

fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (0, 0);
    }
    let scale = (max_w as f64 / src_w as f64).min(max_h as f64 / src_h as f64);
    let w = (src_w as f64 * scale).round().clamp(1.0, max_w as f64) as u32;
    let h = (src_h as f64 * scale).round().clamp(1.0, max_h as f64) as u32;
    (w, h)
}

fn copy_tile_into_sheet(sheet: &mut RgbImage, col: usize, row: usize, tile: &RgbImage) {
    let base_x = (col as u32) * THUMB_W;
    let base_y = (row as u32) * THUMB_H;
    let black = image::Rgb([0, 0, 0]);
    for y in 0..THUMB_H {
        for x in 0..THUMB_W {
            sheet.put_pixel(base_x + x, base_y + y, black);
        }
    }

    let resized;
    let src = if tile.width() == THUMB_W && tile.height() == THUMB_H {
        tile
    } else {
        let (fit_w, fit_h) = fit_dimensions(tile.width(), tile.height(), THUMB_W, THUMB_H);
        if fit_w == 0 || fit_h == 0 {
            return;
        }
        resized = image::imageops::resize(tile, fit_w, fit_h, FilterType::Triangle);
        &resized
    };

    let off_x = (THUMB_W.saturating_sub(src.width())) / 2;
    let off_y = (THUMB_H.saturating_sub(src.height())) / 2;
    for y in 0..src.height().min(THUMB_H) {
        for x in 0..src.width().min(THUMB_W) {
            sheet.put_pixel(base_x + off_x + x, base_y + off_y + y, *src.get_pixel(x, y));
        }
    }
}

fn write_sheet_jpeg_atomic(dir: &Path, sprite_idx: usize, sheet: &RgbImage) -> Result<(), String> {
    let mut buf = Vec::with_capacity((SHEET_W * SHEET_H / 4) as usize);
    let mut encoder = JpegEncoder::new_with_quality(&mut buf, SPRITE_JPEG_QUALITY);
    encoder
        .encode_image(sheet)
        .map_err(|e| format!("Failed encoding sprite JPEG: {e}"))?;
    let path = dir.join(format!("sprite_{sprite_idx:03}.jpg"));
    write_file_atomic(&path, &buf, "jpg")
}

fn write_file_atomic(target: &Path, bytes: &[u8], ext: &str) -> Result<(), String> {
    let dir = target
        .parent()
        .ok_or_else(|| "Target path has no parent dir".to_string())?;
    let stem = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    let tmp_path = make_temp_file_in_dir(dir, stem, ext);
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    std::fs::write(&tmp_path, bytes)
        .map_err(|e| format!("Failed writing temp file {}: {e}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, target)
        .map_err(|e| format!("Failed renaming temp file to {}: {e}", target.display()))?;
    tmp_guard.disarm();
    Ok(())
}

fn make_temp_file_in_dir(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".tmp_{stem}.{}.{seq}.{ext}", std::process::id()))
}

fn make_temp_output_path(out_path: &Path) -> PathBuf {
    let dir = out_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = out_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("frame");
    make_temp_file_in_dir(dir, stem, "jpg")
}

async fn thumbs_sse(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let rx = state.thumb_tx.subscribe();
    let initial: Vec<Result<Event, std::convert::Infallible>> = {
        let jobs = state.thumb_jobs.read().await;
        jobs.values()
            .filter_map(|j| j.status.lock().ok().map(|s| s.clone()))
            .map(|ev| {
                Ok(Event::default()
                    .json_data(ev)
                    .unwrap_or_else(|_| Event::default().data("{}")))
            })
            .collect()
    };
    let initial_stream = tokio_stream::iter(initial);
    let live_stream = BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => Some(Ok::<Event, std::convert::Infallible>(
            Event::default()
                .json_data(ev)
                .unwrap_or_else(|_| Event::default().data("{}")),
        )),
        Err(_) => None,
    });
    Sse::new(initial_stream.chain(live_stream)).keep_alive(axum::response::sse::KeepAlive::default())
}

async fn thumbs_sse_job(
    State(state): State<Arc<AppState>>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    if !is_safe_filename(&job_id) {
        return Err(ApiError::bad_request("Invalid thumbnail job id"));
    }

    let rx = state.thumb_tx.subscribe();
    let initial: Vec<Result<Event, std::convert::Infallible>> = {
        let jobs = state.thumb_jobs.read().await;
        jobs.get(&job_id)
            .and_then(|j| j.status.lock().ok().map(|s| s.clone()))
            .map(|ev| {
                Ok(Event::default()
                    .json_data(ev)
                    .unwrap_or_else(|_| Event::default().data("{}")))
            })
            .into_iter()
            .collect()
    };
    let filter_id = job_id;
    let initial_stream = tokio_stream::iter(initial);
    let live_stream = BroadcastStream::new(rx).filter_map(move |msg| match msg {
        Ok(ev) if ev.job_id == filter_id => Some(Ok::<Event, std::convert::Infallible>(
            Event::default()
                .json_data(ev)
                .unwrap_or_else(|_| Event::default().data("{}")),
        )),
        _ => None,
    });
    Ok(Sse::new(initial_stream.chain(live_stream))
        .keep_alive(axum::response::sse::KeepAlive::default()))
}

async fn serve_thumb_asset(
    State(state): State<Arc<AppState>>,
    AxumPath((job_id, file)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    if !is_safe_filename(&job_id) || !is_safe_filename(&file) {
        return Err(ApiError::bad_request("Invalid thumbnail asset path"));
    }

    let path: PathBuf = state.paths.thumbs_dir.join(&job_id).join(&file);
    let data = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::not_found("Thumbnail asset not ready"))?;

    let (ct, cache_ctrl) = if file.ends_with(".vtt") {
        ("text/vtt; charset=utf-8", "no-cache")
    } else if file.ends_with(".jpg") {
        ("image/jpeg", "public, max-age=86400, immutable")
    } else {
        ("application/octet-stream", "public, max-age=86400")
    };

    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_ctrl));
    Ok(resp)
}

#[derive(Deserialize)]
struct FrameQuery {
    t: f64,
}

fn parse_safe_playlist_filename(raw: &str) -> Option<String> {
    let name = raw.trim();
    is_safe_filename(name).then(|| name.to_string())
}

fn parse_video_playlist_from_master(master: &str) -> Option<String> {
    let mut expect_uri = false;
    for line in master.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("#EXT-X-STREAM-INF:") {
            expect_uri = true;
            continue;
        }
        if expect_uri && !trimmed.starts_with('#') {
            return parse_safe_playlist_filename(trimmed);
        }
    }
    None
}

fn parse_completed_hls_segments(playlist: &str) -> (Option<String>, Vec<HlsSegmentInfo>, bool) {
    let mut init_file: Option<String> = None;
    let mut pending_dur: Option<f64> = None;
    let mut elapsed = 0.0_f64;
    let mut segments = Vec::new();
    let mut has_endlist = false;

    for line in playlist.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "#EXT-X-ENDLIST" {
            has_endlist = true;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#EXT-X-MAP:") {
            if let Some(idx) = rest.find("URI=\"") {
                let tail = &rest[idx + 5..];
                if let Some(end) = tail.find('"') {
                    init_file = parse_safe_playlist_filename(&tail[..end]);
                }
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#EXTINF:") {
            let num = rest.split(',').next().unwrap_or("");
            pending_dur = num
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|d| d.is_finite() && *d > 0.0);
            continue;
        }
        if !trimmed.starts_with('#')
            && let Some(dur) = pending_dur.take()
            && let Some(seg) = parse_safe_playlist_filename(trimmed)
        {
            segments.push(HlsSegmentInfo {
                filename: seg,
                start_secs: elapsed,
                end_secs: elapsed + dur,
            });
            elapsed += dur;
        }
    }

    if !has_endlist && !segments.is_empty() {
        segments.pop();
    }

    (init_file, segments, has_endlist)
}

fn find_local_hls_segment(playlist: &str, target_rel_secs: f64) -> Option<(String, String)> {
    let mut init_file: Option<String> = None;
    let mut pending_dur: Option<f64> = None;
    let mut elapsed = 0.0_f64;

    for line in playlist.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#EXT-X-MAP:") {
            if let Some(idx) = rest.find("URI=\"") {
                let tail = &rest[idx + 5..];
                if let Some(end) = tail.find('"') {
                    init_file = parse_safe_playlist_filename(&tail[..end]);
                }
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#EXTINF:") {
            let num = rest.split(',').next().unwrap_or("");
            pending_dur = num
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|d| d.is_finite() && *d > 0.0);
            continue;
        }
        if !trimmed.starts_with('#')
            && let Some(dur) = pending_dur.take()
        {
            if target_rel_secs >= elapsed && target_rel_secs < elapsed + dur {
                let seg = parse_safe_playlist_filename(trimmed)?;
                return init_file.map(|init| (init, seg));
            }
            elapsed += dur;
        }
    }
    None
}

fn build_scale_filter(opts: &FrameExtractOpts) -> String {
    if opts.pad_to_exact {
        format!(
            "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2,format=yuvj420p",
            opts.target_w, opts.target_h, opts.target_w, opts.target_h
        )
    } else {
        format!(
            "scale={}:{}:force_original_aspect_ratio=decrease,format=yuvj420p",
            opts.target_w, opts.target_h
        )
    }
}

async fn extract_frame_from_fmp4_bytes(
    out_path: &Path,
    init_bytes: Vec<u8>,
    seg_bytes: Vec<u8>,
) -> Result<Vec<u8>, String> {
    let opts = FrameExtractOpts {
        persist: true,
        target_w: PREVIEW_W,
        target_h: PREVIEW_H,
        pad_to_exact: false,
    };
    extract_frame_from_fmp4_bytes_sized(out_path, init_bytes, seg_bytes, &opts).await
}

async fn extract_frame_from_fmp4_bytes_sized(
    out_path: &Path,
    init_bytes: Vec<u8>,
    seg_bytes: Vec<u8>,
    opts: &FrameExtractOpts,
) -> Result<Vec<u8>, String> {
    if let Some(parent) = out_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Failed creating frame dir: {e}"))?;
    }

    let tmp_path = if opts.persist {
        make_temp_output_path(out_path)
    } else {
        out_path.to_path_buf()
    };
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let scale = build_scale_filter(opts);

    let mut cmd = Command::new("ffmpeg");
    cmd.kill_on_drop(true);
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "mp4",
        "-i",
        "pipe:0",
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-threads",
        "1",
        "-frames:v",
        "1",
        "-update",
        "1",
        "-vf",
        &scale,
        "-q:v",
        "5",
    ])
    .arg(&tmp_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning ffmpeg for local HLS frame: {e}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Failed opening ffmpeg stdin".to_string())?;

    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&init_bytes).await;
        let _ = stdin.write_all(&seg_bytes).await;
        let _ = stdin.shutdown().await;
    });

    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .map_err(|_| "Local HLS preview frame timed out".to_string())?
        .map_err(|e| format!("Failed waiting for local HLS preview frame: {e}"))?;
    let _ = writer.await;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg local HLS preview frame failed: {stderr}"));
    }

    let bytes = tokio::fs::read(&tmp_path)
        .await
        .map_err(|e| format!("Failed reading local HLS preview frame: {e}"))?;
    if bytes.is_empty() {
        return Err("Empty local HLS preview frame produced".to_string());
    }
    if opts.persist && tokio::fs::rename(&tmp_path, out_path).await.is_ok() {
        tmp_guard.disarm();
    }
    Ok(bytes)
}

async fn try_extract_local_hls_frame(
    state: &AppState,
    source_url: &str,
    bucket_secs: u64,
    out_path: &Path,
) -> Option<Vec<u8>> {
    let candidates: Vec<(PathBuf, f64)> = {
        let sessions = state.transcodes.read().await;
        sessions
            .values()
            .filter(|s| s.source_url == source_url)
            .map(|s| {
                let offset = s.start_offset_secs.lock().map(|g| *g).unwrap_or(0.0);
                (active_hls_dir(s), offset)
            })
            .collect()
    };

    for (gen_dir, start_offset) in candidates {
        let rel = (bucket_secs as f64) - start_offset;
        if rel < 0.0 {
            continue;
        }
        let Ok(master) = tokio::fs::read_to_string(gen_dir.join("master.m3u8")).await else {
            continue;
        };
        let Some(video_playlist_name) = parse_video_playlist_from_master(&master) else {
            continue;
        };
        let Ok(playlist) = tokio::fs::read_to_string(gen_dir.join(video_playlist_name)).await
        else {
            continue;
        };
        let Some((init_name, seg_name)) = find_local_hls_segment(&playlist, rel) else {
            continue;
        };
        let (Ok(init_bytes), Ok(seg_bytes)) = (
            tokio::fs::read(gen_dir.join(init_name)).await,
            tokio::fs::read(gen_dir.join(seg_name)).await,
        ) else {
            continue;
        };
        if let Ok(jpeg) = extract_frame_from_fmp4_bytes(out_path, init_bytes, seg_bytes).await {
            return Some(jpeg);
        }
    }
    None
}

async fn extract_single_frame_jpeg(
    out_path: &Path,
    source_url: &str,
    headers: &[(String, String)],
    bucket_secs: u64,
    timeout_secs: u64,
) -> Result<Vec<u8>, String> {
    let opts = FrameExtractOpts {
        persist: true,
        target_w: PREVIEW_W,
        target_h: PREVIEW_H,
        pad_to_exact: false,
    };
    extract_single_frame_jpeg_sized(
        out_path,
        source_url,
        headers,
        bucket_secs as f64,
        timeout_secs,
        &opts,
    )
    .await
}

async fn extract_single_frame_jpeg_sized(
    out_path: &Path,
    source_url: &str,
    headers: &[(String, String)],
    seek_secs: f64,
    timeout_secs: u64,
    opts: &FrameExtractOpts,
) -> Result<Vec<u8>, String> {
    if let Some(parent) = out_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Failed creating frame dir: {e}"))?;
    }

    let tmp_path = if opts.persist {
        make_temp_output_path(out_path)
    } else {
        out_path.to_path_buf()
    };
    let mut tmp_guard = TempFileGuard::new(tmp_path.clone());
    let mut cmd = Command::new("ffmpeg");
    cmd.kill_on_drop(true);
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-noaccurate_seek",
        "-probesize",
        "1000000",
        "-analyzeduration",
        "1000000",
    ]);
    if seek_secs > 0.0 {
        cmd.arg("-ss").arg(format!("{seek_secs:.2}"));
    }
    apply_input_headers(&mut cmd, source_url, headers);
    let scale = build_scale_filter(opts);
    cmd.args([
        "-i",
        source_url,
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-threads",
        "1",
        "-frames:v",
        "1",
        "-update",
        "1",
        "-vf",
        &scale,
        "-q:v",
        "5",
    ])
    .arg(&tmp_path);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    let output = run_ffmpeg_with_host_lease(source_url, cmd, Duration::from_secs(timeout_secs))
        .await
        .map_err(|e| format!("Preview frame extraction failed: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg preview frame failed: {stderr}"));
    }

    let bytes = tokio::fs::read(&tmp_path)
        .await
        .map_err(|e| format!("Failed reading extracted preview frame: {e}"))?;
    if bytes.is_empty() {
        return Err("Empty preview frame produced".to_string());
    }
    if opts.persist && tokio::fs::rename(&tmp_path, out_path).await.is_ok() {
        tmp_guard.disarm();
    }
    Ok(bytes)
}

async fn run_ffmpeg_with_host_lease(
    source_url: &str,
    mut cmd: Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    if !source_url.starts_with("http://") && !source_url.starts_with("https://") {
        return tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| "timed out".to_string())?
            .map_err(|e| format!("Failed spawning ffmpeg: {e}"));
    }

    let host_key = crate::host_broker::HostKey::from_url(source_url);
    let lease = crate::host_broker::HostBroker::global()
        .acquire(
            &host_key,
            crate::host_broker::FetchPriority::Thumbs,
            Duration::from_secs(10),
        )
        .await?;

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning ffmpeg: {e}"))?;
    let mut stderr = child.stderr.take();

    let wait_res = tokio::select! {
        _ = lease.cancel.cancelled() => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err("preempted by active playback".to_string());
        }
        res = tokio::time::timeout(timeout, child.wait()) => res,
    };

    let status = match wait_res {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(format!("Failed waiting on ffmpeg: {e}")),
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err("timed out".to_string());
        }
    };

    let mut stderr_buf = Vec::new();
    if let Some(ref mut err_io) = stderr {
        use tokio::io::AsyncReadExt;
        let _ = err_io.read_to_end(&mut stderr_buf).await;
    }

    Ok(std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: stderr_buf,
    })
}

async fn serve_thumb_frame(
    State(state): State<Arc<AppState>>,
    AxumPath(job_id): AxumPath<String>,
    Query(q): Query<FrameQuery>,
) -> Result<Response, ApiError> {
    if !is_safe_filename(&job_id) || !q.t.is_finite() {
        return Err(ApiError::bad_request("Invalid preview frame request"));
    }

    let bucket = ((q.t.max(0.0) / PREVIEW_BUCKET_SECS as f64).floor() as u64) * PREVIEW_BUCKET_SECS;
    let out_path = state
        .paths
        .thumbs_dir
        .join(&job_id)
        .join(format!("frame_{bucket}.jpg"));

    let jpeg = if let Ok(cached) = tokio::fs::read(&out_path).await
        && !cached.is_empty()
    {
        cached
    } else {
        let (source_url, headers, is_local_file) = state
            .thumb_sources
            .read()
            .await
            .get(&job_id)
            .map(|s| (s.source_url.clone(), s.headers.clone(), s.is_local_file))
            .ok_or_else(|| ApiError::not_found("Unknown thumbnail preview source"))?;

        // Gate both local HLS and remote frame extractions behind the shared semaphore
        // so concurrent timeline hovers never spawn unbounded FFmpeg processes.
        let _permit = tokio::time::timeout(
            Duration::from_secs(PREVIEW_SEMAPHORE_WAIT_SECS),
            Arc::clone(&state.thumb_frame_semaphore).acquire_owned(),
        )
        .await
        .map_err(|_| ApiError::upstream("Preview frame extractor busy"))?
        .map_err(|_| ApiError::internal("Preview semaphore closed"))?;

        if let Ok(cached) = tokio::fs::read(&out_path).await
            && !cached.is_empty()
        {
            cached
        } else if let Some(local_jpeg) =
            try_extract_local_hls_frame(&state, &source_url, bucket, &out_path).await
        {
            local_jpeg
        } else if !is_local_file && is_remote_preview_blocked(&source_url) {
            return Ok(Response::builder()
                .status(StatusCode::NO_CONTENT)
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::NO_CONTENT.into_response()));
        } else {
            let timeout_secs = if is_local_file {
                10
            } else {
                PREVIEW_REMOTE_TIMEOUT_SECS
            };
            extract_single_frame_jpeg(&out_path, &source_url, &headers, bucket, timeout_secs)
                .await
                .map_err(ApiError::upstream)?
        }
    };

    let mut resp = Response::new(Body::from(jpeg));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn generates_real_sprite_and_vtt_for_video() {
        let tmp = tempfile::tempdir().unwrap();
        let vid_path = tmp.path().join("clip.mp4");
        let status = Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=6:size=320x180:rate=10",
            ])
            .args(["-c:v", "libx264", "-preset", "ultrafast"])
            .arg(&vid_path)
            .status()
            .await
            .unwrap();
        assert!(status.success());

        let out_dir = tmp.path().join("thumbs");
        let (sprites, vtt_url, cue_count) = generate_sprites_and_vtt(
            "job1",
            &out_dir,
            vid_path.to_str().unwrap(),
            &[],
            Some(6.0),
        )
        .await
        .unwrap();
        assert_eq!(sprites, 1);
        assert_eq!(vtt_url, "/api/thumbs/job1/thumbnails.vtt");
        assert!(cue_count >= 1);
        let vtt = std::fs::read_to_string(out_dir.join("thumbnails.vtt")).unwrap();
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("/api/thumbs/job1/sprite_001.jpg#xywh=0,0,160,90"));
        assert!(out_dir.join("sprite_001.jpg").exists());

        let frame_path = out_dir.join("frame_0.jpg");
        let jpeg = extract_single_frame_jpeg(&frame_path, vid_path.to_str().unwrap(), &[], 0, 10)
            .await
            .unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(frame_path.exists());

        let frame2_path = out_dir.join("frame_2.jpg");
        let jpeg2 = extract_single_frame_jpeg(&frame2_path, vid_path.to_str().unwrap(), &[], 2, 10)
            .await
            .unwrap();
        assert!(jpeg2.starts_with(&[0xFF, 0xD8]));
        assert!(frame2_path.exists());

        let hls_dir = tmp.path().join("hls");
        std::fs::create_dir_all(&hls_dir).unwrap();
        let hls_status = Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
            .arg(&vid_path)
            .args([
                "-c:v",
                "copy",
                "-f",
                "hls",
                "-hls_time",
                "2",
                "-hls_segment_type",
                "fmp4",
                "-hls_fmp4_init_filename",
                "init_0.mp4",
                "-hls_flags",
                "independent_segments",
                "-master_pl_name",
                "master.m3u8",
                "-hls_segment_filename",
            ])
            .arg(hls_dir.join("seg_0_%05d.m4s"))
            .arg(hls_dir.join("stream_0.m3u8"))
            .status()
            .await
            .unwrap();
        assert!(hls_status.success());

        let master = std::fs::read_to_string(hls_dir.join("master.m3u8")).unwrap();
        let v_pl = parse_video_playlist_from_master(&master).unwrap();
        assert_eq!(v_pl, "stream_0.m3u8");
        let playlist = std::fs::read_to_string(hls_dir.join(v_pl)).unwrap();
        let (init_name, seg_name) = find_local_hls_segment(&playlist, 2.5).unwrap();
        let init_bytes = std::fs::read(hls_dir.join(init_name)).unwrap();
        let seg_bytes = std::fs::read(hls_dir.join(seg_name)).unwrap();
        let hls_frame_path = out_dir.join("frame_hls.jpg");
        let hls_jpeg = extract_frame_from_fmp4_bytes(&hls_frame_path, init_bytes, seg_bytes)
            .await
            .unwrap();
        assert!(hls_jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(hls_frame_path.exists());
    }

    #[test]
    fn packs_progressive_sprite_sheet_and_per_sheet_vtt_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let out_dir = tmp.path().join("prog");
        let mut packer = ProgressiveSpritePacker::new("jobprog".to_string(), out_dir.clone());

        let tile_a = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([220, 40, 40]));
        let tile_b = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([40, 180, 90]));
        assert!(packer.add_tile(0.0, 4.0, &tile_a).unwrap());
        assert!(packer.add_tile(4.0, 8.0, &tile_b).unwrap());
        assert!(!packer.add_tile(4.3, 8.3, &tile_b).unwrap());

        let (sprites, tiles, covered) = packer.flush().unwrap();
        assert_eq!(sprites, 1);
        assert_eq!(tiles, 2);
        assert!((covered - 8.0).abs() < 1e-6);

        let sheet_bytes = std::fs::read(out_dir.join("sprite_001.jpg")).unwrap();
        assert!(sheet_bytes.starts_with(&[0xFF, 0xD8]));
        let decoded = image::load_from_memory(&sheet_bytes).unwrap().to_rgb8();
        assert_eq!((decoded.width(), decoded.height()), (1600, 450));

        let vtt = std::fs::read_to_string(out_dir.join("thumbnails.vtt")).unwrap();
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("/api/thumbs/jobprog/sprite_001.jpg?v=2#xywh=0,0,160,90"));
        assert!(vtt.contains("/api/thumbs/jobprog/sprite_001.jpg?v=2#xywh=160,0,160,90"));

        for i in 2..=50 {
            let t = (i as f64) * 4.0;
            let tile = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([30, 80, 200]));
            assert!(packer.add_tile(t, t + 4.0, &tile).unwrap());
        }
        let (sprites2, tiles2, _) = packer.flush().unwrap();
        assert_eq!(sprites2, 2);
        assert_eq!(tiles2, 51);
        let sheet2_bytes = std::fs::read(out_dir.join("sprite_002.jpg")).unwrap();
        assert!(sheet2_bytes.starts_with(&[0xFF, 0xD8]));
        let decoded2 = image::load_from_memory(&sheet2_bytes).unwrap().to_rgb8();
        assert_eq!((decoded2.width(), decoded2.height()), (1600, 450));
        let vtt2 = std::fs::read_to_string(out_dir.join("thumbnails.vtt")).unwrap();
        // Per-sheet version keeps sprite_001 at ?v=50 while sprite_002 starts at ?v=1.
        assert!(vtt2.contains("/api/thumbs/jobprog/sprite_001.jpg?v=50#xywh=0,0,160,90"));
        assert!(vtt2.contains("/api/thumbs/jobprog/sprite_002.jpg?v=1#xywh=0,0,160,90"));
    }

    #[test]
    fn preserves_sparse_slots_and_skips_unreadable_sheets() {
        let tmp = tempfile::tempdir().unwrap();
        let out_dir = tmp.path().join("sparse");
        std::fs::create_dir_all(&out_dir).unwrap();

        let mut sheet = RgbImage::new(SHEET_W, SHEET_H);
        let red = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([220, 20, 20]));
        let green = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([20, 220, 20]));
        let yellow = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([230, 220, 20]));
        let blue = RgbImage::from_pixel(THUMB_W, THUMB_H, image::Rgb([20, 40, 230]));
        // Populate slots 0, 1, and 3; leave slot 2 empty.
        copy_tile_into_sheet(&mut sheet, 0, 0, &red);
        copy_tile_into_sheet(&mut sheet, 1, 0, &green);
        copy_tile_into_sheet(&mut sheet, 3, 0, &yellow);
        write_sheet_jpeg_atomic(&out_dir, 1, &sheet).unwrap();

        let vtt = "\
WEBVTT

00:00:00.000 --> 00:00:04.000
/api/thumbs/sparse/sprite_001.jpg?v=3#xywh=0,0,160,90

00:00:04.000 --> 00:00:08.000
/api/thumbs/sparse/sprite_001.jpg?v=3#xywh=160,0,160,90

00:00:12.000 --> 00:00:16.000
/api/thumbs/sparse/sprite_001.jpg?v=3#xywh=480,0,160,90
";
        std::fs::write(out_dir.join("thumbnails.vtt"), vtt).unwrap();

        let mut packer = ProgressiveSpritePacker::load_existing_or_new("sparse".to_string(), out_dir.clone());
        assert_eq!(packer.tile_count(), 3);
        assert!(packer.occupied_slots.contains(&0));
        assert!(packer.occupied_slots.contains(&1));
        assert!(!packer.occupied_slots.contains(&2));
        assert!(packer.occupied_slots.contains(&3));

        // Next tile must land in slot 2 (x=320, y=0), leaving slot 3 (x=480, y=0) intact.
        assert!(packer.add_tile(8.0, 12.0, &blue).unwrap());
        packer.flush().unwrap();

        let updated_vtt = std::fs::read_to_string(out_dir.join("thumbnails.vtt")).unwrap();
        assert!(updated_vtt.contains("00:00:08.000 --> 00:00:12.000\n/api/thumbs/sparse/sprite_001.jpg?v=4#xywh=320,0,160,90"));
        assert!(updated_vtt.contains("00:00:12.000 --> 00:00:16.000\n/api/thumbs/sparse/sprite_001.jpg?v=4#xywh=480,0,160,90"));

        let decoded = image::load_from_memory(&std::fs::read(out_dir.join("sprite_001.jpg")).unwrap())
            .unwrap()
            .to_rgb8();
        let slot2_px = decoded.get_pixel(320 + 80, 45);
        let slot3_px = decoded.get_pixel(480 + 80, 45);
        assert!(slot2_px[2] > 180 && slot2_px[0] < 60, "expected blue in slot 2, got {slot2_px:?}");
        assert!(slot3_px[0] > 180 && slot3_px[1] > 180 && slot3_px[2] < 60, "expected yellow preserved in slot 3, got {slot3_px:?}");

        // Corrupt sheet must not be overwritten; new tiles bump to sprite_002.jpg.
        let corrupt_dir = tmp.path().join("corrupt");
        std::fs::create_dir_all(&corrupt_dir).unwrap();
        let sentinel = b"not-a-valid-jpeg-sentinel";
        std::fs::write(corrupt_dir.join("sprite_001.jpg"), sentinel).unwrap();
        let mut c_packer = ProgressiveSpritePacker::new("corrupt".to_string(), corrupt_dir.clone());
        assert!(c_packer.add_tile(0.0, 4.0, &blue).unwrap());
        c_packer.flush().unwrap();
        assert_eq!(std::fs::read(corrupt_dir.join("sprite_001.jpg")).unwrap(), sentinel);
        assert!(corrupt_dir.join("sprite_002.jpg").exists());
    }

    #[test]
    fn hls_completion_requires_early_start_and_ninety_percent_coverage() {
        assert!(!is_hls_coverage_complete(true, 3600.0, Some(7200.0), 7200.0));
        assert!(!is_hls_coverage_complete(false, 0.0, Some(100.0), 100.0));
        assert!(!is_hls_coverage_complete(true, 0.0, None, 500.0));
        assert!(!is_hls_coverage_complete(true, 0.0, Some(100.0), 80.0));
        assert!(is_hls_coverage_complete(true, 10.0, Some(100.0), 91.0));
    }

    #[test]
    fn parses_live_and_finished_hls_segments_and_remote_timestamps() {
        let live_pl = "\
#EXTM3U
#EXT-X-MAP:URI=\"init_0.mp4\"
#EXTINF:2.000000,
seg_0_00000.m4s
#EXTINF:2.000000,
seg_0_00001.m4s
#EXTINF:2.000000,
seg_0_00002.m4s
";
        let (init, segs, ended) = parse_completed_hls_segments(live_pl);
        assert_eq!(init.as_deref(), Some("init_0.mp4"));
        assert!(!ended);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].filename, "seg_0_00000.m4s");
        assert_eq!(segs[1].filename, "seg_0_00001.m4s");

        let finished_pl = format!("{live_pl}#EXT-X-ENDLIST\n");
        let (_, finished_segs, finished) = parse_completed_hls_segments(&finished_pl);
        assert!(finished);
        assert_eq!(finished_segs.len(), 3);

        let ts = compute_remote_coarse_timestamps(3600.0);
        assert_eq!(ts.len(), REMOTE_COARSE_MAX_TILES);
        assert!(ts[0].0 >= 5.0);
        assert!((ts[0].0 - 108.0).abs() < 1e-6);
        assert!(ts.windows(2).all(|w| w[1].0 > w[0].0));
    }
}
