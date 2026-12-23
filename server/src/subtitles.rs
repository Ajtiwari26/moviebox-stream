use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;

use crate::relay::{extract_host_authority, should_forward_header};
use crate::security::{read_body_limited, sanitize_header_value, validate_outbound_url};
use crate::state::{ApiError, AppState};

const MAX_SUBTITLE_BYTES: usize = 4 * 1024 * 1024;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/subtitles/{file}", get(serve_subtitle))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Converts SubRip (`.srt`) or already-formatted WebVTT content into clean WebVTT (`WEBVTT`).
pub fn srt_to_vtt(input: &str) -> String {
    let cleaned = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if cleaned.trim_start().starts_with("WEBVTT") {
        return cleaned;
    }

    let mut out = String::from("WEBVTT\n\n");
    let mut block_lines: Vec<&str> = Vec::new();
    let flush_block = |lines: &mut Vec<&str>, out: &mut String| {
        if lines.is_empty() {
            return;
        }
        if let Some(ts_idx) = lines.iter().position(|l| l.contains("-->")) {
            let ts_line = convert_srt_timestamp_line(lines[ts_idx]);
            let body_lines: Vec<String> = lines[(ts_idx + 1)..]
                .iter()
                .map(|l| clean_caption_markup(l))
                .filter(|l| !l.trim().is_empty())
                .collect();
            if !body_lines.is_empty() {
                out.push_str(&ts_line);
                out.push('\n');
                for line in body_lines {
                    out.push_str(&line);
                    out.push('\n');
                }
                out.push('\n');
            }
        }
        lines.clear();
    };
    for line in cleaned.lines() {
        if line.trim().is_empty() {
            flush_block(&mut block_lines, &mut out);
        } else {
            block_lines.push(line.trim_end());
        }
    }
    flush_block(&mut block_lines, &mut out);
    out
}

/// Converts SubStation Alpha (`.ass` / `.ssa`) `[Events]` Dialogue lines into WebVTT.
pub fn ass_to_vtt(input: &str) -> String {
    let cleaned = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut in_events = false;
    let mut start_col = 1usize;
    let mut end_col = 2usize;
    let mut text_col = 9usize;
    let mut num_cols = 10usize;
    let mut cues: Vec<(u64, u64, String)> = Vec::new();

    for raw_line in cleaned.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(fmt) = strip_prefix_ignore_case(line, "Format:") {
            let cols: Vec<String> = fmt
                .split(',')
                .map(|c| c.trim().to_ascii_lowercase())
                .collect();
            num_cols = cols.len();
            if let Some(i) = cols.iter().position(|c| c == "start") {
                start_col = i;
            }
            if let Some(i) = cols.iter().position(|c| c == "end") {
                end_col = i;
            }
            if let Some(i) = cols.iter().position(|c| c == "text") {
                text_col = i;
            }
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_case(line, "Dialogue:") {
            let fields = split_ass_fields(rest, num_cols);
            if fields.len() <= text_col || fields.len() <= start_col || fields.len() <= end_col {
                continue;
            }
            let Some(start_ms) = parse_ass_time_ms(fields[start_col].trim()) else {
                continue;
            };
            let Some(end_ms) = parse_ass_time_ms(fields[end_col].trim()) else {
                continue;
            };
            let text = strip_ass_override_tags(fields[text_col]);
            if !text.trim().is_empty() && end_ms >= start_ms {
                cues.push((start_ms, end_ms, text));
            }
        }
    }

    cues.sort_by_key(|(s, e, _)| (*s, *e));
    let mut out = String::from("WEBVTT\n\n");
    for (start_ms, end_ms, text) in cues {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_ms(start_ms),
            format_vtt_ms(end_ms),
            text
        ));
    }
    out
}

pub fn normalize_to_vtt(raw: &str, ext_hint: &str) -> String {
    let trimmed = raw.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("WEBVTT") {
        srt_to_vtt(raw)
    } else if ext_hint.eq_ignore_ascii_case("ass")
        || ext_hint.eq_ignore_ascii_case("ssa")
        || trimmed.contains("[Script Info]")
        || trimmed.contains("[Events]")
    {
        ass_to_vtt(raw)
    } else {
        srt_to_vtt(raw)
    }
}

fn convert_srt_timestamp_line(line: &str) -> String {
    let Some((left, right_all)) = line.split_once("-->") else {
        return line.to_string();
    };
    let left_vtt = normalize_vtt_timestamp(left.trim());
    let mut right_parts = right_all.trim().splitn(2, char::is_whitespace);
    let end_ts = right_parts.next().unwrap_or("");
    let settings = right_parts.next().unwrap_or("").trim();
    let right_vtt = normalize_vtt_timestamp(end_ts);
    if settings.is_empty() {
        format!("{left_vtt} --> {right_vtt}")
    } else {
        format!("{left_vtt} --> {right_vtt} {settings}")
    }
}

fn normalize_vtt_timestamp(raw: &str) -> String {
    let dot_fixed = raw.replace(',', ".");
    let colon_count = dot_fixed.chars().filter(|&c| c == ':').count();
    if colon_count == 1 {
        format!("00:{dot_fixed}")
    } else {
        dot_fixed
    }
}

fn clean_caption_markup(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' && chars.peek() == Some(&'\\') {
            for inner in chars.by_ref() {
                if inner == '}' {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn strip_prefix_ignore_case<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let head = line.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        line.get(prefix.len()..)
    } else {
        None
    }
}

fn split_ass_fields(line: &str, max_cols: usize) -> Vec<&str> {
    let mut fields = Vec::with_capacity(max_cols);
    let mut rest = line.trim_start();
    for _ in 0..max_cols.saturating_sub(1) {
        match rest.split_once(',') {
            Some((head, tail)) => {
                fields.push(head);
                rest = tail;
            }
            None => break,
        }
    }
    fields.push(rest);
    fields
}

fn parse_ass_time_ms(raw: &str) -> Option<u64> {
    let mut parts = raw.split(':');
    let hours: u64 = parts.next()?.trim().parse().ok()?;
    let mins: u64 = parts.next()?.trim().parse().ok()?;
    let sec_part = parts.next()?.trim();
    let (secs_str, frac_str) = sec_part.split_once('.').unwrap_or((sec_part, "0"));
    let secs: u64 = secs_str.parse().ok()?;
    let frac_trimmed = frac_str.trim();
    if !frac_trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac_padded = match frac_trimmed.len() {
        0 => 0,
        1 => frac_trimmed.parse::<u64>().ok()? * 100,
        2 => frac_trimmed.parse::<u64>().ok()? * 10,
        _ => frac_trimmed.get(..3)?.parse::<u64>().ok()?,
    };
    hours
        .checked_mul(3600)?
        .checked_add(mins.checked_mul(60)?)?
        .checked_add(secs)?
        .checked_mul(1000)?
        .checked_add(frac_padded)
}

fn format_vtt_ms(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let mins = (ms % 3_600_000) / 60_000;
    let secs = (ms % 60_000) / 1000;
    let millis = ms % 1000;
    format!("{hours:02}:{mins:02}:{secs:02}.{millis:03}")
}

fn strip_ass_override_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_brace = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            in_brace = true;
            continue;
        }
        if c == '}' && in_brace {
            in_brace = false;
            continue;
        }
        if in_brace {
            continue;
        }
        if c == '\\' {
            match chars.peek().copied() {
                Some('N') | Some('n') => {
                    chars.next();
                    out.push('\n');
                    continue;
                }
                Some('h') => {
                    chars.next();
                    out.push(' ');
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out.trim().to_string()
}

pub async fn fetch_subtitle_raw(
    state: &AppState,
    url: &str,
    headers: &[(String, String)],
) -> Result<String, ApiError> {
    if let Some(local_path) = url.strip_prefix("local://") {
        let meta = tokio::fs::metadata(local_path)
            .await
            .map_err(|e| ApiError::not_found(format!("Failed to read subtitle file: {e}")))?;
        if meta.len() > MAX_SUBTITLE_BYTES as u64 {
            return Err(ApiError::bad_request("Subtitle file exceeds size limit"));
        }
        let raw = tokio::fs::read(local_path)
            .await
            .map_err(|e| ApiError::not_found(format!("Failed to read subtitle file: {e}")))?;
        return Ok(String::from_utf8_lossy(&raw).into_owned());
    }

    validate_outbound_url(url, state.allow_private_net)
        .await
        .map_err(ApiError::bad_request)?;

    let sub_host = extract_host_authority(url);
    let referer_host = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
        .and_then(|(_, v)| extract_host_authority(v));
    let same_host = sub_host.is_some() && sub_host == referer_host;

    let mut req = state.http.get(url);
    for (k, v) in headers {
        if should_forward_header(same_host, k) {
            req = req.header(sanitize_header_value(k), sanitize_header_value(v));
        }
    }

    let resp = req
        .send()
        .await
        .map_err(|e| ApiError::upstream(format!("Subtitle download failed: {e}")))?;

    validate_outbound_url(resp.url().as_str(), state.allow_private_net)
        .await
        .map_err(ApiError::bad_request)?;

    if !resp.status().is_success() {
        return Err(ApiError::upstream(format!(
            "Subtitle upstream returned HTTP {}",
            resp.status()
        )));
    }
    let bytes = read_body_limited(resp, MAX_SUBTITLE_BYTES)
        .await
        .map_err(|e| ApiError::upstream(format!("Subtitle body rejected: {e}")))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn serve_subtitle(
    State(state): State<Arc<AppState>>,
    Path(file): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let (id, want_raw_ass) = if let Some(stem) = file.strip_suffix(".vtt") {
        (stem, false)
    } else if let Some(stem) = file.strip_suffix(".ass") {
        (stem, true)
    } else if let Some(stem) = file.strip_suffix(".ssa") {
        (stem, true)
    } else {
        (file.as_str(), false)
    };

    let entry = state
        .subtitle_registry
        .get(id)
        .await
        .ok_or_else(|| ApiError::not_found("Unknown subtitle track"))?;

    let (raw_text, vtt_text) = match (&entry.raw_content, &entry.vtt_content) {
        (Some(raw), Some(vtt)) => (raw.clone(), vtt.clone()),
        _ => {
            let fetched = if let Some(sub_index) = entry.embedded_sub_index {
                crate::ffmpeg::extract_embedded_subtitle(
                    &entry.url,
                    &entry.headers,
                    sub_index,
                    &entry.format,
                )
                .await?
            } else {
                fetch_subtitle_raw(&state, &entry.url, &entry.headers).await?
            };
            let vtt = normalize_to_vtt(&fetched, &entry.format);
            state
                .subtitle_registry
                .cache_converted(id, fetched.clone(), vtt.clone())
                .await;
            (fetched, vtt)
        }
    };

    if want_raw_ass {
        return Ok((
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/x-ssa; charset=utf-8"),
            )],
            raw_text,
        ));
    }

    Ok((
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/vtt; charset=utf-8"),
        )],
        vtt_text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srt_to_webvtt() {
        let srt = "\u{feff}1\r\n00:00:01,250 --> 00:00:04,500\r\n<i>Hello</i> world!\r\n\r\n2\r\n01:02:03,000 --> 01:02:05,750\r\nSecond line\r\n";
        let vtt = srt_to_vtt(srt);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.250 --> 00:00:04.500\n<i>Hello</i> world!"));
        assert!(vtt.contains("01:02:03.000 --> 01:02:05.750\nSecond line"));
        assert!(!vtt.contains("\n1\n"));
    }

    #[test]
    fn converts_ass_dialogue_and_strips_tags() {
        let ass = r#"[Script Info]
Title: Test
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:02.50,0:00:05.75,Default,,0,0,0,,{\pos(320,240)\fad(100,100)}Line one\NLine two
"#;
        let vtt = ass_to_vtt(ass);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:02.500 --> 00:00:05.750\nLine one\nLine two"));
    }

    #[test]
    fn handles_malformed_multibyte_utf8_ass_without_panicking() {
        let ass = "[Events]\n\
éééééééééé\n\
日本語テスト文字列\n\
Dialogue: 0,0:00:01.2é,0:00:02.5é,Default,,0,0,0,,Bad frac\n\
Dialogue: 0,999999999999999999:00:00.00,999999999999999999:00:01.00,Default,,0,0,0,,Overflow\n\
Dialogue: 0,0:00:03.2509,0:00:04.50,Default,,0,0,0,,Valid line\n";
        let vtt = ass_to_vtt(ass);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(!vtt.contains("Bad frac"));
        assert!(!vtt.contains("Overflow"));
        assert!(vtt.contains("00:00:03.250 --> 00:00:04.500\nValid line"));
        assert_eq!(strip_prefix_ignore_case("éééééééé", "Dialogue:"), None);
        assert_eq!(parse_ass_time_ms("0:00:01.2é"), None);
        assert_eq!(parse_ass_time_ms("0:00:01.250é"), None);
    }
}
