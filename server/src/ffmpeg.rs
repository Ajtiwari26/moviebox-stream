use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::OnceCell;

use crate::security::{is_safe_filename, sanitize_header_value};
use crate::state::{
    ApiError, AppState, TranscodeAudioTrack, TranscodeSession, TranscodeSubtitleTrack,
};

const SESSION_IDLE_TIMEOUT_SECS: u64 = 600;
const MAX_CONCURRENT_TRANSCODES: usize = 6;
const OLD_GEN_CLEANUP_DELAY_SECS: u64 = 10;

static SUPPORTS_RECONNECT_MAX_RETRIES: OnceCell<bool> = OnceCell::const_new();
static LATEST_SEEK_EPOCH: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Copy)]
enum InputProfile {
    Initial,
    FastRemoteMkvSeek,
    ConservativeRetry,
}

pub struct SeekOutcome {
    pub session: Arc<TranscodeSession>,
    pub generation: u64,
    pub effective_start_secs: f64,
    pub generated_until_secs: f64,
    pub target_relative_secs: f64,
    pub action: &'static str,
}

fn record_seek_epoch(session_id: &str, epoch: u64) {
    if let Ok(mut map) = LATEST_SEEK_EPOCH.lock() {
        let entry = map.entry(session_id.to_string()).or_insert(0);
        if epoch > *entry {
            *entry = epoch;
        }
    }
}

fn is_seek_superseded(session_id: &str, epoch: Option<u64>) -> bool {
    let Some(my_epoch) = epoch else {
        return false;
    };
    LATEST_SEEK_EPOCH
        .lock()
        .ok()
        .and_then(|map| map.get(session_id).copied())
        .is_some_and(|latest| latest > my_epoch)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub duration_secs: Option<f64>,
    pub format_name: String,
    pub video_codec: String,
    pub audio_tracks: Vec<ProbeAudioTrack>,
    pub subtitle_tracks: Vec<ProbeSubtitleTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeAudioTrack {
    pub audio_index: usize,
    pub stream_index: usize,
    pub codec: String,
    pub channels: u32,
    pub language: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeSubtitleTrack {
    pub sub_index: usize,
    pub stream_index: usize,
    pub codec: String,
    pub language: String,
    pub title: String,
}

#[derive(Deserialize)]
struct FfprobeJson {
    #[serde(default)]
    format: Option<FfprobeFormat>,
    #[serde(default)]
    streams: Vec<FfprobeStream>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    #[serde(default)]
    format_name: String,
    #[serde(default)]
    duration: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    codec_type: String,
    #[serde(default)]
    codec_name: String,
    #[serde(default)]
    channels: Option<u32>,
    #[serde(default)]
    tags: Option<std::collections::HashMap<String, String>>,
}

#[derive(Deserialize)]
struct SegmentProbeJson {
    #[serde(default)]
    format: Option<SegmentProbeTime>,
    #[serde(default)]
    streams: Vec<SegmentProbeTime>,
}

#[derive(Deserialize)]
struct SegmentProbeTime {
    #[serde(default)]
    start_time: Option<String>,
}

pub fn hls_gen_dir(work_dir: &Path, generation: u64) -> PathBuf {
    work_dir.join(format!("g{generation}"))
}

pub fn active_generation(session: &TranscodeSession) -> u64 {
    session.current_generation.load(Ordering::Acquire)
}

pub fn active_hls_dir(session: &TranscodeSession) -> PathBuf {
    hls_gen_dir(&session.work_dir, active_generation(session))
}

pub fn master_url_for(sid: &str, generation: u64) -> String {
    format!("/api/player/{sid}/g{generation}/master.m3u8")
}

/// Removes abandoned `hls_sessions/*` directories left behind from prior server runs.
pub fn sweep_stale_hls_dirs(cache_dir: &Path) {
    let sessions_root = cache_dir.join("hls_sessions");
    let Ok(entries) = std::fs::read_dir(&sessions_root) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let res = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = res {
            log::warn!("Failed sweeping stale HLS path {}: {err}", path.display());
        }
    }
}

pub fn format_ffmpeg_headers(headers: &[(String, String)]) -> Option<String> {
    if headers.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("user-agent") {
            continue;
        }
        let clean_k = sanitize_header_value(k);
        let clean_v = sanitize_header_value(v);
        if !clean_k.is_empty() {
            out.push_str(&format!("{clean_k}: {clean_v}\r\n"));
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

pub fn extract_user_agent(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| sanitize_header_value(v))
        .filter(|v| !v.is_empty())
}

pub fn apply_input_headers(cmd: &mut Command, url_or_path: &str, headers: &[(String, String)]) {
    if url_or_path.starts_with("http://") || url_or_path.starts_with("https://") {
        if let Some(ua) = extract_user_agent(headers) {
            cmd.arg("-user_agent").arg(ua);
        }
        if let Some(hdrs) = format_ffmpeg_headers(headers) {
            cmd.arg("-headers").arg(hdrs);
        }
    }
}

async fn supports_reconnect_max_retries() -> bool {
    *SUPPORTS_RECONNECT_MAX_RETRIES
        .get_or_init(|| async {
            let mut cmd = Command::new("ffmpeg");
            cmd.kill_on_drop(true);
            cmd.args(["-hide_banner", "-h", "protocol=http"]);
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
                Ok(Ok(out)) => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    stdout.contains("reconnect_max_retries")
                        || stderr.contains("reconnect_max_retries")
                }
                _ => false,
            }
        })
        .await
}

fn apply_streaming_resilience(
    cmd: &mut Command,
    url_or_path: &str,
    use_reconnect_max_retries: bool,
) {
    if url_or_path.starts_with("http://") || url_or_path.starts_with("https://") {
        cmd.args([
            "-rw_timeout",
            "15000000",
            "-reconnect",
            "1",
            "-reconnect_on_network_error",
            "1",
            "-reconnect_delay_max",
            "5",
        ]);
        if use_reconnect_max_retries {
            cmd.args(["-reconnect_max_retries", "5"]);
        }
    }
}

fn redact_sensitive_error(raw: &str) -> String {
    let mut out = Vec::new();
    for line in raw.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("authorization:")
            || lower.contains("cookie:")
            || lower.contains("x-api-token:")
        {
            if let Some((prefix, _)) = line.split_once(':') {
                out.push(format!("{prefix}: <redacted>"));
            } else {
                out.push("<redacted>".to_string());
            }
            continue;
        }
        let redacted_tokens: Vec<String> = line
            .split_whitespace()
            .map(redact_url_token)
            .collect();
        out.push(redacted_tokens.join(" "));
    }
    out.join("\n")
}

fn redact_url_token(token: &str) -> String {
    if !(token.contains("http://") || token.contains("https://")) {
        return token.to_string();
    }
    let prefix_pos = token
        .find("https://")
        .or_else(|| token.find("http://"))
        .unwrap_or(0);
    let (lead, url_part) = token.split_at(prefix_pos);
    let stripped = url_part
        .trim_end_matches([',', ';', ':', ')', ']', '"', '\''])
        .to_string();
    let suffix = &url_part[stripped.len()..];
    let sanitized = moviebox_tui::logging::sanitize_url(&stripped);
    let final_url = match sanitized.split_once('?') {
        Some((base, _)) => format!("{base}?<redacted>"),
        None => sanitized,
    };
    format!("{lead}{final_url}{suffix}")
}

fn parse_video_playlist_uri(master: &str) -> Option<String> {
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
            return is_safe_filename(trimmed).then(|| trimmed.to_string());
        }
    }
    None
}

fn parse_default_audio_playlist_uri(master: &str) -> Option<String> {
    let mut first_audio: Option<String> = None;
    for line in master.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("#EXT-X-MEDIA:") || !trimmed.contains("TYPE=AUDIO") {
            continue;
        }
        let Some(uri_idx) = trimmed.find("URI=\"") else {
            continue;
        };
        let after = &trimmed[uri_idx + 5..];
        let Some(end_idx) = after.find('"') else {
            continue;
        };
        let candidate = &after[..end_idx];
        if !is_safe_filename(candidate) {
            continue;
        }
        if trimmed.contains("DEFAULT=YES") {
            return Some(candidate.to_string());
        }
        if first_audio.is_none() {
            first_audio = Some(candidate.to_string());
        }
    }
    first_audio
}

fn parse_playlist_init_and_first_seg(playlist: &str) -> (Option<String>, Option<String>) {
    let mut init_uri: Option<String> = None;
    let mut first_seg: Option<String> = None;
    for line in playlist.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#EXT-X-MAP:") {
            if let Some(idx) = rest.find("URI=\"") {
                let tail = &rest[idx + 5..];
                if let Some(end) = tail.find('"') {
                    let candidate = &tail[..end];
                    if is_safe_filename(candidate) {
                        init_uri = Some(candidate.to_string());
                    }
                }
            }
            continue;
        }
        if !trimmed.starts_with('#') && trimmed.ends_with(".m4s") && is_safe_filename(trimmed) {
            first_seg = Some(trimmed.to_string());
            break;
        }
    }
    (init_uri, first_seg)
}

async fn playlist_has_ready_init_and_segment(gen_dir: &Path, pl_name: &str) -> bool {
    if !is_safe_filename(pl_name) {
        return false;
    }
    let Ok(playlist) = tokio::fs::read_to_string(gen_dir.join(pl_name)).await else {
        return false;
    };
    let (Some(init_name), Some(seg_name)) = parse_playlist_init_and_first_seg(&playlist) else {
        return false;
    };
    let (init_ok, seg_ok) = tokio::join!(
        tokio::fs::metadata(gen_dir.join(init_name)),
        tokio::fs::metadata(gen_dir.join(seg_name)),
    );
    init_ok.map(|m| m.len() > 0).unwrap_or(false)
        && seg_ok.map(|m| m.len() > 0).unwrap_or(false)
}

pub async fn session_generated_until_secs(
    session: &TranscodeSession,
) -> (u64, f64, f64, bool, bool) {
    let generation = active_generation(session);
    let gen_dir = hls_gen_dir(&session.work_dir, generation);
    let start_offset = session.start_offset_secs.lock().map(|g| *g).unwrap_or(0.0);
    let child_exited = match session.child.lock() {
        Ok(mut lock) => match lock.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            None => true,
        },
        Err(_) => true,
    };

    let master = match tokio::fs::read_to_string(gen_dir.join("master.m3u8")).await {
        Ok(m) => m,
        Err(_) => return (generation, start_offset, start_offset, false, child_exited),
    };
    let Some(pl_name) = parse_video_playlist_uri(&master) else {
        return (generation, start_offset, start_offset, false, child_exited);
    };
    let playlist = match tokio::fs::read_to_string(gen_dir.join(pl_name)).await {
        Ok(p) => p,
        Err(_) => return (generation, start_offset, start_offset, false, child_exited),
    };
    let mut total_dur = 0.0f64;
    let mut finished = false;
    for line in playlist.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#EXTINF:")
            && let Some(secs_str) = rest.split(',').next()
            && let Ok(d) = secs_str.trim().parse::<f64>()
            && d.is_finite()
            && d > 0.0
        {
            total_dur += d;
        } else if trimmed == "#EXT-X-ENDLIST" {
            finished = true;
        }
    }
    (
        generation,
        start_offset,
        start_offset + total_dur,
        finished,
        child_exited,
    )
}

async fn probe_media_with_limits(
    url_or_path: &str,
    headers: &[(String, String)],
    probesize: &str,
    analyzeduration: &str,
    timeout_secs: u64,
) -> Option<ProbeInfo> {
    let mut cmd = Command::new("ffprobe");
    cmd.kill_on_drop(true);
    cmd.args([
        "-v",
        "quiet",
        "-probesize",
        probesize,
        "-analyzeduration",
        analyzeduration,
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]);
    apply_input_headers(&mut cmd, url_or_path, headers);
    cmd.arg(url_or_path);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());

    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let parsed: FfprobeJson = serde_json::from_slice(&output.stdout).ok()?;
    let format_name = parsed
        .format
        .as_ref()
        .map(|f| f.format_name.clone())
        .unwrap_or_default();
    let duration_secs = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0);

    let mut video_codec = String::new();
    let mut audio_tracks = Vec::new();
    let mut subtitle_tracks = Vec::new();
    let mut raw_sub_index = 0usize;

    for stream in parsed.streams {
        let tags = stream.tags.unwrap_or_default();
        let lang = tags
            .get("language")
            .or_else(|| tags.get("LANGUAGE"))
            .cloned()
            .unwrap_or_else(|| "und".to_string());
        let title = tags
            .get("title")
            .or_else(|| tags.get("TITLE"))
            .cloned()
            .unwrap_or_else(|| format!("Track {}", audio_tracks.len() + 1));

        match stream.codec_type.as_str() {
            "video" if video_codec.is_empty() => {
                video_codec = stream.codec_name.to_ascii_lowercase();
            }
            "audio" => {
                let audio_index = audio_tracks.len();
                audio_tracks.push(ProbeAudioTrack {
                    audio_index,
                    stream_index: stream.index,
                    codec: stream.codec_name.to_ascii_lowercase(),
                    channels: stream.channels.unwrap_or(2),
                    language: lang,
                    title,
                });
            }
            "subtitle" => {
                let codec_lower = stream.codec_name.to_ascii_lowercase();
                let current_sub_index = raw_sub_index;
                raw_sub_index += 1;
                if matches!(
                    codec_lower.as_str(),
                    "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "mov_text" | "text"
                ) {
                    let label = tags
                        .get("title")
                        .or_else(|| tags.get("TITLE"))
                        .cloned()
                        .unwrap_or_else(|| {
                            format!("Embedded {} ({lang})", subtitle_tracks.len() + 1)
                        });
                    subtitle_tracks.push(ProbeSubtitleTrack {
                        sub_index: current_sub_index,
                        stream_index: stream.index,
                        codec: codec_lower,
                        language: lang,
                        title: label,
                    });
                }
            }
            _ => {}
        }
    }

    Some(ProbeInfo {
        duration_secs,
        format_name,
        video_codec,
        audio_tracks,
        subtitle_tracks,
    })
}

pub async fn probe_media(url_or_path: &str, headers: &[(String, String)]) -> Option<ProbeInfo> {
    probe_media_with_limits(url_or_path, headers, "5000000", "5000000", 20).await
}

/// Probes the first generated video fMP4 segment's `start_time` after a copy-mode seek.
/// Falls back to `requested_start` whenever PTS cannot be read or FFmpeg normalized segment
/// timestamps back to 0.
async fn probe_effective_start_secs(gen_dir: &Path, requested_start: f64) -> f64 {
    let Ok(master) = tokio::fs::read_to_string(gen_dir.join("master.m3u8")).await else {
        return requested_start;
    };
    let Some(video_pl) = parse_video_playlist_uri(&master) else {
        return requested_start;
    };
    let Ok(playlist) = tokio::fs::read_to_string(gen_dir.join(video_pl)).await else {
        return requested_start;
    };
    let (Some(init_name), Some(seg_name)) = parse_playlist_init_and_first_seg(&playlist) else {
        return requested_start;
    };
    let (Ok(init_bytes), Ok(seg_bytes)) = (
        tokio::fs::read(gen_dir.join(init_name)).await,
        tokio::fs::read(gen_dir.join(seg_name)).await,
    ) else {
        return requested_start;
    };

    let mut cmd = Command::new("ffprobe");
    cmd.kill_on_drop(true);
    cmd.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_entries",
        "stream=start_time:format=start_time",
        "-f",
        "mp4",
        "-i",
        "pipe:0",
    ]);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let Ok(mut child) = cmd.spawn() else {
        return requested_start;
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.start_kill();
        return requested_start;
    };
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&init_bytes).await;
        let _ = stdin.write_all(&seg_bytes).await;
        let _ = stdin.shutdown().await;
    });

    let out = match tokio::time::timeout(Duration::from_secs(2), child.wait_with_output()).await {
        Ok(Ok(o)) if o.status.success() => o,
        _ => {
            writer.abort();
            return requested_start;
        }
    };
    let _ = writer.await;

    let Ok(parsed) = serde_json::from_slice::<SegmentProbeJson>(&out.stdout) else {
        return requested_start;
    };
    let pts = parsed
        .streams
        .iter()
        .find_map(|s| s.start_time.as_deref()?.parse::<f64>().ok())
        .or_else(|| parsed.format?.start_time?.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);

    match pts {
        Some(actual) if actual >= requested_start - 30.0 && actual <= requested_start + 10.0 => {
            actual
        }
        _ => requested_start,
    }
}

pub fn is_transcode_container(url_or_filename: &str) -> bool {
    let lower = url_or_filename
        .split(['?', '#'])
        .next()
        .unwrap_or(url_or_filename)
        .to_ascii_lowercase();
    lower.ends_with(".mkv")
        || lower.ends_with(".avi")
        || lower.ends_with(".flv")
        || lower.ends_with(".ts")
}

pub fn needs_ffmpeg_hls(
    source_url: &str,
    stream_filename: Option<&str>,
    probe: Option<&ProbeInfo>,
) -> bool {
    let lower = source_url
        .split(['?', '#'])
        .next()
        .unwrap_or(source_url)
        .to_ascii_lowercase();

    if lower.ends_with(".mpd") || lower.ends_with(".m3u8") {
        return false;
    }

    if is_transcode_container(source_url) || stream_filename.is_some_and(is_transcode_container) {
        return true;
    }

    let Some(info) = probe else {
        return false;
    };

    if info.format_name.contains("matroska") || info.format_name.contains("avi") {
        return true;
    }

    if info.audio_tracks.len() > 1 {
        return true;
    }

    let has_incompatible_audio = info.audio_tracks.iter().any(|a| {
        matches!(
            a.codec.as_str(),
            "ac3" | "eac3" | "dts" | "dca" | "truehd" | "mlp" | "mp2" | "pcm_s16le"
        )
    });
    if has_incompatible_audio {
        return true;
    }

    !matches!(info.video_codec.as_str(), "" | "h264" | "vp8" | "vp9" | "av1")
}

fn should_retry_video_only(err: &ApiError) -> bool {
    let lower = err.message.to_ascii_lowercase();
    lower.contains("matches no streams")
        || lower.contains("stream map")
        || lower.contains("a:0")
        || lower.contains("no audio")
        || lower.contains("var_stream_map")
}

pub async fn create_or_restart_session(
    state: &AppState,
    session_id: String,
    source_url: String,
    headers: Vec<(String, String)>,
    mut probe: Option<ProbeInfo>,
    start_secs: f64,
    is_live_tv: bool,
) -> Result<Arc<TranscodeSession>, ApiError> {
    if !is_safe_filename(&session_id) {
        return Err(ApiError::bad_request("Invalid transcode session id"));
    }

    {
        let existing_map = state.transcodes.read().await;
        if !existing_map.contains_key(&session_id)
            && existing_map.len() >= MAX_CONCURRENT_TRANSCODES
        {
            return Err(ApiError::upstream(
                "Transcoder busy (max concurrent streams reached)",
            ));
        }
    }

    // Acquire a startup permit so concurrent FFmpeg initializations stay bounded.
    let _startup_permit = tokio::time::timeout(
        Duration::from_secs(10),
        Arc::clone(&state.transcode_semaphore).acquire_owned(),
    )
    .await
    .map_err(|_| ApiError::upstream("Transcoder busy (max concurrent streams reached)"))?
    .map_err(|_| ApiError::internal("Transcoder semaphore closed"))?;

    let old_session = state.transcodes.write().await.remove(&session_id);
    if let Some(old) = old_session {
        kill_session_and_wait(&old).await;
    }

    if probe.is_none() && !is_live_tv {
        probe = probe_media_with_limits(&source_url, &headers, "10000000", "10000000", 25).await;
    }

    let work_dir = state.paths.cache_dir.join("hls_sessions").join(&session_id);
    if work_dir.exists() {
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
    }
    let initial_gen = 1u64;
    let gen_dir = hls_gen_dir(&work_dir, initial_gen);
    tokio::fs::create_dir_all(&gen_dir)
        .await
        .map_err(|e| ApiError::internal(format!("Failed creating HLS session dir: {e}")))?;

    let video_codec = probe
        .as_ref()
        .map(|p| p.video_codec.clone())
        .unwrap_or_else(|| "h264".to_string());
    let can_copy_video = video_codec == "h264";
    let processing_mode: &'static str = if can_copy_video { "copy" } else { "transcode" };
    let duration_secs = probe.as_ref().and_then(|p| p.duration_secs);

    let mut used_titles = HashSet::new();
    let mut audio_tracks: Vec<TranscodeAudioTrack> = probe
        .as_ref()
        .map(|p| {
            p.audio_tracks
                .iter()
                .map(|a| TranscodeAudioTrack {
                    index: a.audio_index,
                    codec: a.codec.clone(),
                    channels: a.channels,
                    language: sanitize_hls_attr(&a.language, "und"),
                    title: unique_hls_attr(
                        &a.title,
                        &format!("Audio{}", a.audio_index + 1),
                        &mut used_titles,
                    ),
                })
                .collect()
        })
        .unwrap_or_default();

    let subtitle_tracks: Vec<TranscodeSubtitleTrack> = if is_live_tv {
        Vec::new()
    } else {
        probe
            .as_ref()
            .map(|p| {
                p.subtitle_tracks
                    .iter()
                    .map(|s| TranscodeSubtitleTrack {
                        index: s.sub_index,
                        codec: s.codec.clone(),
                        language: s.language.clone(),
                        title: s.title.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    let requested_start = if is_live_tv { 0.0 } else { start_secs.max(0.0) };
    let mut fallback_audio = probe.is_none() && audio_tracks.is_empty();
    crate::thumbs::mark_playback_priority(&source_url, 25);

    let (mut child, stderr_tail) = spawn_hls_ffmpeg(
        &source_url,
        &headers,
        &gen_dir,
        can_copy_video,
        &audio_tracks,
        &subtitle_tracks,
        requested_start,
        is_live_tv,
        fallback_audio,
        InputProfile::Initial,
    )
    .await?;

    let expect_audio = !audio_tracks.is_empty() || fallback_audio;
    let ready_res = wait_for_hls_ready(
        &gen_dir,
        &mut child,
        &stderr_tail,
        Duration::from_secs(45),
        expect_audio,
        None,
        None,
    )
    .await;

    let child = match ready_res {
        Ok(()) => {
            if fallback_audio {
                audio_tracks.push(TranscodeAudioTrack {
                    index: 0,
                    codec: "aac".to_string(),
                    channels: 2,
                    language: "und".to_string(),
                    title: "Audio 1".to_string(),
                });
            }
            child
        }
        Err(first_err) if fallback_audio && should_retry_video_only(&first_err) => {
            let _ = child.kill().await;
            let _ = tokio::fs::remove_dir_all(&gen_dir).await;
            tokio::fs::create_dir_all(&gen_dir)
                .await
                .map_err(|e| ApiError::internal(format!("Failed resetting HLS dir: {e}")))?;
            fallback_audio = false;
            let (mut retry_child, retry_stderr) = spawn_hls_ffmpeg(
                &source_url,
                &headers,
                &gen_dir,
                can_copy_video,
                &audio_tracks,
                &subtitle_tracks,
                requested_start,
                is_live_tv,
                fallback_audio,
                InputProfile::ConservativeRetry,
            )
            .await?;
            if let Err(err) = wait_for_hls_ready(
                &gen_dir,
                &mut retry_child,
                &retry_stderr,
                Duration::from_secs(45),
                false,
                None,
                None,
            )
            .await
            {
                let _ = retry_child.kill().await;
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                return Err(err);
            }
            retry_child
        }
        Err(err) => {
            let _ = child.kill().await;
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return Err(err);
        }
    };

    let effective_start = if can_copy_video && requested_start > 0.5 && !is_live_tv {
        probe_effective_start_secs(&gen_dir, requested_start).await
    } else {
        requested_start
    };

    let session = Arc::new(TranscodeSession {
        id: session_id.clone(),
        source_url,
        headers,
        work_dir,
        duration_secs,
        video_codec,
        can_copy_video,
        audio_tracks,
        subtitle_tracks,
        start_offset_secs: Mutex::new(effective_start),
        last_access: Mutex::new(Instant::now()),
        child: Mutex::new(Some(child)),
        seek_lock: tokio::sync::Mutex::new(()),
        current_generation: AtomicU64::new(initial_gen),
        is_live_tv,
        processing_mode,
    });

    {
        let mut map = state.transcodes.write().await;
        if let Some(old) = map.insert(session_id, Arc::clone(&session)) {
            kill_session(&old);
        }
    }

    Ok(session)
}

async fn has_ready_hls_files(gen_dir: &Path, expect_audio: bool) -> bool {
    let Ok(master) = tokio::fs::read_to_string(gen_dir.join("master.m3u8")).await else {
        return false;
    };
    if master.len() <= 20 || !master.contains("#EXTM3U") {
        return false;
    }

    let Some(video_pl) = parse_video_playlist_uri(&master) else {
        return false;
    };
    if expect_audio {
        let Some(audio_pl) = parse_default_audio_playlist_uri(&master) else {
            return false;
        };
        let (v_ok, a_ok) = tokio::join!(
            playlist_has_ready_init_and_segment(gen_dir, &video_pl),
            playlist_has_ready_init_and_segment(gen_dir, &audio_pl),
        );
        v_ok && a_ok
    } else {
        playlist_has_ready_init_and_segment(gen_dir, &video_pl).await
    }
}

async fn wait_for_hls_ready(
    gen_dir: &Path,
    child: &mut tokio::process::Child,
    stderr_tail: &Mutex<String>,
    max_wait: Duration,
    expect_audio: bool,
    session_id: Option<&str>,
    seek_epoch: Option<u64>,
) -> Result<(), ApiError> {
    let deadline = Instant::now() + max_wait;
    loop {
        if let Some(sid) = session_id
            && is_seek_superseded(sid, seek_epoch)
        {
            return Err(ApiError {
                status: axum::http::StatusCode::CONFLICT,
                code: "SEEK_SUPERSEDED",
                message: "Seek superseded by newer request".to_string(),
            });
        }
        if has_ready_hls_files(gen_dir, expect_audio).await {
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                tokio::time::sleep(Duration::from_millis(40)).await;
                let detail = stderr_tail
                    .lock()
                    .map(|s| redact_sensitive_error(s.trim()))
                    .unwrap_or_default();
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                return Err(ApiError::upstream(format!(
                    "FFmpeg transcode exited ({status}){suffix}"
                )));
            }
            Ok(None) => {}
            Err(err) => {
                return Err(ApiError::internal(format!(
                    "FFmpeg process wait failed: {err}"
                )));
            }
        }
        if Instant::now() >= deadline {
            let detail = stderr_tail
                .lock()
                .map(|s| redact_sensitive_error(s.trim()))
                .unwrap_or_default();
            let suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            };
            return Err(ApiError::upstream(format!(
                "FFmpeg timed out initializing HLS stream{suffix}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub async fn seek_session(
    state: &AppState,
    session_id: &str,
    seconds: f64,
    seek_epoch: Option<u64>,
) -> Result<SeekOutcome, ApiError> {
    let existing = {
        let map = state.transcodes.read().await;
        map.get(session_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("Unknown transcode session"))?
    };

    if existing.is_live_tv {
        return Err(ApiError::bad_request("Seeking is disabled for live TV streams"));
    }

    if let Some(ep) = seek_epoch {
        record_seek_epoch(session_id, ep);
    }

    let _seek_guard = existing.seek_lock.lock().await;

    if is_seek_superseded(session_id, seek_epoch) {
        return Err(ApiError {
            status: axum::http::StatusCode::CONFLICT,
            code: "SEEK_SUPERSEDED",
            message: "Seek superseded by newer request".to_string(),
        });
    }

    let start = seconds.max(0.0);

    // Authoritative local coverage check before killing FFmpeg (eliminates wasted status RTT & restarts).
    let (cur_gen, cur_start, cur_until, _cur_fin, cur_exited) =
        session_generated_until_secs(&existing).await;
    if !cur_exited && start >= cur_start && start <= (cur_until - 1.5).max(cur_start) {
        existing.touch();
        return Ok(SeekOutcome {
            session: Arc::clone(&existing),
            generation: cur_gen,
            effective_start_secs: cur_start,
            generated_until_secs: cur_until,
            target_relative_secs: (start - cur_start).max(0.0),
            action: "local",
        });
    }

    let current_gen = active_generation(&existing);
    let next_gen = current_gen.saturating_add(1);
    let old_dir = hls_gen_dir(&existing.work_dir, current_gen);
    let next_dir = hls_gen_dir(&existing.work_dir, next_gen);

    if next_dir.exists() {
        let _ = tokio::fs::remove_dir_all(&next_dir).await;
    }
    tokio::fs::create_dir_all(&next_dir)
        .await
        .map_err(|e| ApiError::internal(format!("Failed creating next HLS generation dir: {e}")))?;

    crate::thumbs::mark_playback_priority(&existing.source_url, 25);

    // Terminate and reap the prior worker before spawning the new one so rate-limited CDNs
    // never see overlapping connections, while keeping `old_dir` intact on disk for in-flight reads.
    kill_session_and_wait(&existing).await;

    let is_remote_mkv = (existing.source_url.starts_with("http://")
        || existing.source_url.starts_with("https://"))
        && is_transcode_container(&existing.source_url)
        && existing
            .source_url
            .split(['?', '#'])
            .next()
            .unwrap_or(&existing.source_url)
            .to_ascii_lowercase()
            .ends_with(".mkv");
    let primary_profile = if is_remote_mkv {
        InputProfile::FastRemoteMkvSeek
    } else {
        InputProfile::Initial
    };

    let expect_audio = !existing.audio_tracks.is_empty();
    let deadline_start = Instant::now();
    let total_budget = Duration::from_secs(45);

    let (mut new_child, stderr_tail) = match spawn_hls_ffmpeg(
        &existing.source_url,
        &existing.headers,
        &next_dir,
        existing.can_copy_video,
        &existing.audio_tracks,
        &existing.subtitle_tracks,
        start,
        false,
        false,
        primary_profile,
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&next_dir).await;
            return Err(err);
        }
    };

    let ready_res = wait_for_hls_ready(
        &next_dir,
        &mut new_child,
        &stderr_tail,
        total_budget,
        expect_audio,
        Some(session_id),
        seek_epoch,
    )
    .await;

    let new_child = match ready_res {
        Ok(()) => new_child,
        Err(first_err)
            if matches!(primary_profile, InputProfile::FastRemoteMkvSeek)
                && first_err.code != "SEEK_SUPERSEDED"
                && first_err.code != "TIMEOUT"
                && !first_err.message.contains("timed out")
                && total_budget.saturating_sub(deadline_start.elapsed()) >= Duration::from_secs(5) =>
        {
            let _ = new_child.kill().await;
            let _ = tokio::fs::remove_dir_all(&next_dir).await;
            tokio::fs::create_dir_all(&next_dir).await.map_err(|e| {
                ApiError::internal(format!("Failed resetting HLS generation dir: {e}"))
            })?;
            let (mut retry_child, retry_stderr) = spawn_hls_ffmpeg(
                &existing.source_url,
                &existing.headers,
                &next_dir,
                existing.can_copy_video,
                &existing.audio_tracks,
                &existing.subtitle_tracks,
                start,
                false,
                false,
                InputProfile::ConservativeRetry,
            )
            .await?;
            let remaining = total_budget.saturating_sub(deadline_start.elapsed());
            if let Err(err) = wait_for_hls_ready(
                &next_dir,
                &mut retry_child,
                &retry_stderr,
                remaining,
                expect_audio,
                Some(session_id),
                seek_epoch,
            )
            .await
            {
                let _ = retry_child.kill().await;
                let _ = tokio::fs::remove_dir_all(&next_dir).await;
                return Err(err);
            }
            retry_child
        }
        Err(err) => {
            let _ = new_child.kill().await;
            let _ = tokio::fs::remove_dir_all(&next_dir).await;
            return Err(err);
        }
    };

    let effective_start = if existing.can_copy_video && start > 0.5 {
        probe_effective_start_secs(&next_dir, start).await
    } else {
        start
    };

    if let Ok(mut off) = existing.start_offset_secs.lock() {
        *off = effective_start;
    }
    if let Ok(mut ch) = existing.child.lock() {
        *ch = Some(new_child);
    }
    existing
        .current_generation
        .store(next_gen, Ordering::Release);
    existing.touch();

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(OLD_GEN_CLEANUP_DELAY_SECS)).await;
        let _ = tokio::fs::remove_dir_all(old_dir).await;
    });

    drop(_seek_guard);
    Ok(SeekOutcome {
        session: existing,
        generation: next_gen,
        effective_start_secs: effective_start,
        generated_until_secs: effective_start + 1.0,
        target_relative_secs: 0.0,
        action: "restart",
    })
}

async fn kill_session_and_wait(session: &TranscodeSession) {
    let taken = session.child.lock().ok().and_then(|mut lock| lock.take());
    if let Some(mut child) = taken {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
}

pub fn kill_session(session: &TranscodeSession) {
    if let Ok(mut lock) = session.child.lock()
        && let Some(mut child) = lock.take()
    {
        let _ = child.start_kill();
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn spawn_hls_ffmpeg(
    source_url: &str,
    headers: &[(String, String)],
    gen_dir: &Path,
    can_copy_video: bool,
    audio_tracks: &[TranscodeAudioTrack],
    subtitle_tracks: &[TranscodeSubtitleTrack],
    start_secs: f64,
    is_live_tv: bool,
    fallback_audio: bool,
    profile: InputProfile,
) -> Result<(tokio::process::Child, Arc<Mutex<String>>), ApiError> {
    let use_max_retries = supports_reconnect_max_retries().await;
    let mut cmd = Command::new("ffmpeg");
    cmd.kill_on_drop(true);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);

    if matches!(profile, InputProfile::FastRemoteMkvSeek) {
        cmd.args([
            "-f",
            "matroska",
            "-probesize",
            "262144",
            "-analyzeduration",
            "300000",
            "-fpsprobesize",
            "4",
        ]);
    }

    if !is_live_tv && start_secs > 0.5 {
        cmd.arg("-ss").arg(format!("{start_secs:.3}"));
    }

    apply_input_headers(&mut cmd, source_url, headers);
    apply_streaming_resilience(&mut cmd, source_url, use_max_retries);
    cmd.arg("-i").arg(source_url);

    let low_latency_transcode = !can_copy_video && !is_live_tv;
    if low_latency_transcode {
        // Dual-rendition ABR ladder (360p fast-start/seek + 720p HD) from one HTTP input:
        // uses ~7x fewer pixels than encoding 4K and lets Shaka start on 360p and ramp to 720p.
        cmd.args([
            "-filter_complex",
            "[0:v:0]split=2[v0][v1];[v0]scale=-2:'min(360,ih)'[v0o];[v1]scale=-2:'min(720,ih)'[v1o]",
            "-map",
            "[v0o]",
            "-map",
            "[v1o]",
        ]);
    } else {
        cmd.args(["-map", "0:v:0"]);
    }
    if !audio_tracks.is_empty() {
        for track in audio_tracks {
            cmd.arg("-map").arg(format!("0:a:{}", track.index));
        }
    } else if fallback_audio {
        cmd.args(["-map", "0:a:0?"]);
    }

    if can_copy_video {
        cmd.args(["-c:v", "copy"]);
    } else if low_latency_transcode {
        if cfg!(target_os = "macos") {
            cmd.args([
                "-c:v",
                "h264_videotoolbox",
                "-pix_fmt",
                "yuv420p",
                "-realtime",
                "1",
                "-bf",
                "0",
                "-allow_sw",
                "0",
                "-g",
                "60",
                "-force_key_frames",
                "expr:gte(t,n_forced*1)",
                "-b:v:0",
                "600k",
                "-maxrate:v:0",
                "800k",
                "-bufsize:v:0",
                "1200k",
                "-b:v:1",
                "2200k",
                "-maxrate:v:1",
                "2800k",
                "-bufsize:v:1",
                "4400k",
            ]);
        } else {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
                "-pix_fmt",
                "yuv420p",
                "-bf",
                "0",
                "-g",
                "60",
                "-sc_threshold",
                "0",
                "-forced-idr",
                "1",
                "-force_key_frames",
                "expr:gte(t,n_forced*1)",
                "-b:v:0",
                "600k",
                "-maxrate:v:0",
                "800k",
                "-bufsize:v:0",
                "1200k",
                "-b:v:1",
                "2200k",
                "-maxrate:v:1",
                "2800k",
                "-bufsize:v:1",
                "4400k",
            ]);
        }
    } else if cfg!(target_os = "macos") {
        cmd.args([
            "-c:v",
            "h264_videotoolbox",
            "-b:v",
            "4500k",
            "-pix_fmt",
            "yuv420p",
            "-realtime",
            "1",
            "-bf",
            "0",
            "-allow_sw",
            "0",
            "-g",
            "60",
            "-force_key_frames",
            "expr:gte(t,n_forced*1)",
        ]);
    } else {
        cmd.args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
            "-crf",
            "22",
            "-pix_fmt",
            "yuv420p",
            "-bf",
            "0",
            "-g",
            "60",
            "-sc_threshold",
            "0",
            "-forced-idr",
            "1",
            "-force_key_frames",
            "expr:gte(t,n_forced*1)",
        ]);
    }

    if !audio_tracks.is_empty() {
        for (i, track) in audio_tracks.iter().enumerate() {
            if track.codec == "aac" && track.channels <= 2 {
                cmd.arg(format!("-c:a:{i}")).arg("copy");
            } else {
                cmd.arg(format!("-c:a:{i}"))
                    .arg("aac")
                    .arg(format!("-b:a:{i}"))
                    .arg("192k")
                    .arg(format!("-ac:a:{i}"))
                    .arg("2");
            }
        }
    } else if fallback_audio {
        cmd.args(["-c:a:0", "aac", "-b:a:0", "192k", "-ac:a:0", "2"]);
    }

    let var_map = if !audio_tracks.is_empty() {
        let mut parts: Vec<String> = audio_tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let def = if i == 0 { ",default:yes" } else { ",default:no" };
                format!("a:{i},agroup:aud,language:{},name:audio_{i}{def}", t.language)
            })
            .collect();
        if low_latency_transcode {
            parts.push("v:0,agroup:aud,name:v360".to_string());
            parts.push("v:1,agroup:aud,name:v720".to_string());
        } else {
            parts.push("v:0,agroup:aud".to_string());
        }
        parts.join(" ")
    } else if fallback_audio {
        if low_latency_transcode {
            "a:0,agroup:aud,language:und,name:audio_0,default:yes v:0,agroup:aud,name:v360 v:1,agroup:aud,name:v720"
                .to_string()
        } else {
            "a:0,agroup:aud,language:und,name:audio_0,default:yes v:0,agroup:aud".to_string()
        }
    } else if low_latency_transcode {
        "v:0,name:v360 v:1,name:v720".to_string()
    } else {
        "v:0".to_string()
    };

    let seg_pattern = gen_dir.join("seg_%v_%05d.m4s");
    let playlist_pattern = gen_dir.join("stream_%v.m3u8");

    cmd.args(["-f", "hls", "-hls_time", if low_latency_transcode { "1" } else { "2" }]);
    if is_live_tv {
        cmd.args([
            "-hls_list_size",
            "10",
            "-hls_flags",
            "independent_segments+temp_file+delete_segments",
        ]);
    } else {
        cmd.args([
            "-hls_list_size",
            "0",
            "-hls_playlist_type",
            "event",
            "-hls_flags",
            "independent_segments+temp_file",
        ]);
    }
    cmd.args([
        "-hls_segment_type",
        "fmp4",
        "-hls_fmp4_init_filename",
        "init_%v.mp4",
        "-master_pl_name",
        "master.m3u8",
        "-var_stream_map",
        &var_map,
        "-hls_segment_filename",
        &seg_pattern.to_string_lossy(),
        &playlist_pattern.to_string_lossy(),
    ]);

    if !is_live_tv {
        for sub in subtitle_tracks.iter().take(12) {
            let sub_out = gen_dir.join(format!("sub_{}.vtt", sub.index));
            cmd.args([
                "-map",
                &format!("0:s:{}?", sub.index),
                "-c:s",
                "webvtt",
                "-f",
                "webvtt",
                "-flush_packets",
                "1",
            ])
            .arg(sub_out);
        }
    }

    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| ApiError::internal(format!("Failed spawning ffmpeg: {e}")))?;
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let tail = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]);
                        if let Ok(mut lock) = tail.lock() {
                            lock.push_str(&chunk);
                            if lock.len() > 2048 {
                                let drop_len = lock.len() - 1024;
                                let start = lock
                                    .char_indices()
                                    .find(|(idx, _)| *idx >= drop_len)
                                    .map(|(idx, _)| idx)
                                    .unwrap_or(0);
                                *lock = lock[start..].to_string();
                            }
                        }
                    }
                }
            }
        });
    }
    Ok((child, stderr_tail))
}

pub async fn extract_embedded_subtitle(
    source_url: &str,
    headers: &[(String, String)],
    sub_index: usize,
    format: &str,
) -> Result<String, ApiError> {
    let use_max_retries = supports_reconnect_max_retries().await;
    let mut cmd = Command::new("ffmpeg");
    cmd.kill_on_drop(true);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    apply_input_headers(&mut cmd, source_url, headers);
    apply_streaming_resilience(&mut cmd, source_url, use_max_retries);
    cmd.arg("-i").arg(source_url);
    cmd.arg("-map").arg(format!("0:s:{sub_index}"));
    let out_fmt = if matches!(format, "ass" | "ssa") {
        "ass"
    } else {
        "webvtt"
    };
    cmd.args(["-f", out_fmt, "pipe:1"]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let output = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .map_err(|_| ApiError::upstream("Timed out extracting embedded subtitle"))?
        .map_err(|e| ApiError::internal(format!("ffmpeg subtitle extract failed: {e}")))?;

    if !output.status.success() {
        let err = redact_sensitive_error(&String::from_utf8_lossy(&output.stderr));
        return Err(ApiError::upstream(format!("ffmpeg subtitle error: {err}")));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub async fn extract_embedded_subtitle_vtt(
    source_url: &str,
    headers: &[(String, String)],
    sub_index: usize,
) -> Result<String, ApiError> {
    extract_embedded_subtitle(source_url, headers, sub_index, "webvtt").await
}

pub fn spawn_session_reaper(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            let now = Instant::now();
            let mut expired_ids = Vec::new();
            {
                let map = state.transcodes.read().await;
                for (id, sess) in map.iter() {
                    let idle = sess
                        .last_access
                        .lock()
                        .map(|t| now.duration_since(*t).as_secs() > SESSION_IDLE_TIMEOUT_SECS)
                        .unwrap_or(false);
                    if idle {
                        expired_ids.push(id.clone());
                    }
                }
            }
            if !expired_ids.is_empty() {
                let mut map = state.transcodes.write().await;
                for id in expired_ids {
                    if let Some(sess) = map.remove(&id) {
                        kill_session(&sess);
                        let dir: PathBuf = sess.work_dir.clone();
                        tokio::spawn(async move {
                            let _ = tokio::fs::remove_dir_all(dir).await;
                        });
                    }
                }
            }
        }
    });
}

fn sanitize_hls_attr(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean
    }
}

fn unique_hls_attr(raw: &str, fallback: &str, used: &mut HashSet<String>) -> String {
    let base = sanitize_hls_attr(raw, fallback);
    if used.insert(base.clone()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let tag = format!("_{suffix}");
        let prefix_len = 24usize.saturating_sub(tag.len());
        let prefix: String = base.chars().take(prefix_len).collect();
        let candidate = format!("{prefix}{tag}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_headers_and_redacts_urls() {
        assert_eq!(
            extract_user_agent(&[("User-Agent".into(), "Bot\r\nEvil: 1\0".into())]).as_deref(),
            Some("BotEvil: 1")
        );
        let redacted = redact_sensitive_error(
            "https://cdn.example.com/file.mkv?token=supersecret&sig=abc: 403 Forbidden\nAuthorization: Bearer topsecret",
        );
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains("topsecret"));
        assert!(redacted.contains("Authorization: <redacted>"));
    }

    #[test]
    fn sweeps_stale_hls_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let stale = tmp.path().join("hls_sessions").join("old-sid").join("g1");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("master.m3u8"), "#EXTM3U").unwrap();
        sweep_stale_hls_dirs(tmp.path());
        assert!(!tmp.path().join("hls_sessions").join("old-sid").exists());
    }

    #[tokio::test]
    async fn probes_and_transmuxes_multi_audio_mkv_into_hls() {
        let tmp = tempfile::tempdir().unwrap();
        let mkv_path = tmp.path().join("sample_dual_audio.mkv");

        let srt_path = tmp.path().join("sub.srt");
        std::fs::write(
            &srt_path,
            "1\n00:00:00,200 --> 00:00:02,500\nHello Dual Audio\n",
        )
        .unwrap();

        let status = Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=3:size=320x180:rate=24",
            ])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
            .args(["-f", "lavfi", "-i", "sine=frequency=880:duration=3"])
            .arg("-i")
            .arg(&srt_path)
            .args([
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-map",
                "3:s",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a:0",
                "aac",
                "-c:a:1",
                "ac3",
                "-c:s",
                "srt",
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:0",
                "title=Original",
                "-metadata:s:a:1",
                "language=hin",
                "-metadata:s:a:1",
                "title=Hindi",
                "-metadata:s:s:0",
                "language=eng",
                "-metadata:s:s:0",
                "title=English",
            ])
            .arg(&mkv_path)
            .status()
            .await
            .expect("ffmpeg must run");
        assert!(status.success(), "fixture generation failed");

        let src = mkv_path.to_string_lossy().to_string();
        let probe = probe_media(&src, &[]).await.expect("ffprobe must succeed");
        assert_eq!(probe.audio_tracks.len(), 2);
        assert_eq!(probe.audio_tracks[0].language, "eng");
        assert_eq!(probe.audio_tracks[1].language, "hin");
        assert_eq!(probe.subtitle_tracks.len(), 1);
        assert!(needs_ffmpeg_hls(&src, None, Some(&probe)));
        assert!(needs_ffmpeg_hls(
            "https://pixeldrain.dev/api/file/abc?download",
            Some("Arrival.2016.1080p.mkv"),
            None,
        ));

        let gen_dir = hls_gen_dir(&tmp.path().join("hls"), 1);
        std::fs::create_dir_all(&gen_dir).unwrap();
        let tracks: Vec<TranscodeAudioTrack> = probe
            .audio_tracks
            .iter()
            .map(|a| TranscodeAudioTrack {
                index: a.audio_index,
                codec: a.codec.clone(),
                channels: a.channels,
                language: sanitize_hls_attr(&a.language, "und"),
                title: sanitize_hls_attr(&a.title, "Audio"),
            })
            .collect();

        let sub_tracks: Vec<TranscodeSubtitleTrack> = probe
            .subtitle_tracks
            .iter()
            .map(|s| TranscodeSubtitleTrack {
                index: s.sub_index,
                codec: s.codec.clone(),
                language: s.language.clone(),
                title: s.title.clone(),
            })
            .collect();

        let (mut child, _stderr_tail) = spawn_hls_ffmpeg(
            &src,
            &[],
            &gen_dir,
            true,
            &tracks,
            &sub_tracks,
            0.0,
            false,
            false,
            InputProfile::Initial,
        )
        .await
        .expect("hls spawn");
        let exit = child.wait().await.unwrap();
        assert!(exit.success());

        assert!(has_ready_hls_files(&gen_dir, true).await);

        let master = std::fs::read_to_string(gen_dir.join("master.m3u8")).unwrap();
        assert!(master.contains("#EXT-X-MEDIA:TYPE=AUDIO"));
        assert!(master.contains("LANGUAGE=\"eng\""));
        assert!(master.contains("LANGUAGE=\"hin\""));
        assert!(master.contains("NAME=\"audio_0\""));
        assert!(master.contains("NAME=\"audio_1\""));

        let live_vtt = std::fs::read_to_string(gen_dir.join("sub_0.vtt")).unwrap();
        assert!(live_vtt.contains("WEBVTT"));
        assert!(live_vtt.contains("Hello Dual Audio"));

        let vtt = extract_embedded_subtitle_vtt(&src, &[], 0).await.unwrap();
        assert!(vtt.contains("WEBVTT"));
        assert!(vtt.contains("Hello Dual Audio"));
    }
}
