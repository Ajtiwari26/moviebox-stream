use moviebox_tui::models::{ProviderKind, Release};

use crate::host_broker::{HostBroker, HostKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostTier {
    R2OrFslV2,
    FastDirectCdn,
    PixelDrain,
    SlowOther,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityPref {
    Auto,
    MaxQuality,
}

impl QualityPref {
    pub fn from_mode(mode: Option<&str>) -> Self {
        if mode.is_some_and(|m| m.eq_ignore_ascii_case("original")) {
            Self::MaxQuality
        } else {
            Self::Auto
        }
    }
}

pub fn classify_host_tier(host_hint: &str) -> HostTier {
    let lower = host_hint.to_ascii_lowercase();
    if lower.contains("r2.cloudflarestorage") || lower.contains("fsl") {
        HostTier::R2OrFslV2
    } else if lower.contains("hakunaymatata") || lower.contains("aoneroom") || lower.contains("hubcdn") {
        HostTier::FastDirectCdn
    } else if lower.contains("pixeldrain") {
        HostTier::PixelDrain
    } else {
        HostTier::SlowOther
    }
}

pub fn host_key_for_release(rel: &Release, cached_url: Option<&str>) -> HostKey {
    if let Some(url) = cached_url {
        return HostKey::from_url(url);
    }
    let label = rel.source_label();
    if !label.trim().is_empty() {
        let key = HostKey::from_host_or_hint(label);
        if key.0 != "unknown" {
            return key;
        }
    }
    if let Some(m) = rel.mirrors.first() {
        let hint = format!("{} {}", m.label, m.resolver_url);
        let key = HostKey::from_host_or_hint(&hint);
        if key.0 != "unknown" {
            return key;
        }
        return HostKey::from_url(&m.resolver_url);
    }
    HostKey("unknown".to_string())
}

fn default_host_bps(tier: HostTier) -> u64 {
    match tier {
        HostTier::R2OrFslV2 => 150_000_000,   // Proven 4.6x RT on 13.5 GiB REMUX
        HostTier::FastDirectCdn => 45_000_000,
        HostTier::PixelDrain => 11_000_000,   // Conservative OCI Mumbai baseline (9.4-17.1 Mbps)
        HostTier::SlowOther => 12_000_000,
    }
}

fn is_remux_filename(filename: &str) -> bool {
    filename.to_ascii_lowercase().contains("remux")
}

fn is_sample_filename(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.contains("sample") || lower.contains("trailer") || lower.contains("preview")
}

/// Score a release candidate for Auto playback ordering. Higher scores are preferred.
pub fn score_release(
    rel: &Release,
    cached_url: Option<&str>,
    cached_host_label: Option<&str>,
    duration_secs: Option<u64>,
    pref: QualityPref,
    broker: &HostBroker,
) -> i32 {
    if is_sample_filename(&rel.filename) {
        return -10_000;
    }

    let hint = cached_url
        .or(cached_host_label)
        .map(str::to_string)
        .unwrap_or_else(|| {
            let mirror_labels = rel
                .mirrors
                .iter()
                .map(|m| format!("{} {}", m.label, m.resolver_url))
                .collect::<Vec<_>>()
                .join(" ");
            format!("{} {}", rel.source_label(), mirror_labels)
        });
    let tier = classify_host_tier(&hint);
    let hk = host_key_for_release(rel, cached_url);

    let mut score: i32 = match tier {
        HostTier::R2OrFslV2 => 500,
        HostTier::FastDirectCdn => 350,
        HostTier::PixelDrain => 100,
        HostTier::SlowOther => 50,
    };

    // Bitrate feasibility check: penalize multi-GB REMUX files on throttled hosts (e.g. PixelDrain).
    let is_movie = rel.season.unwrap_or(0) == 0 && rel.episode.unwrap_or(0) == 0;
    let est_dur = duration_secs.unwrap_or(if is_movie { 6600 } else { 2700 }).max(600);
    if let Some(size_bytes) = rel.size_bytes {
        let req_bps = size_bytes.saturating_mul(8) / est_dur;
        let host_cap_bps = broker
            .ewma_bps(&hk)
            .unwrap_or_else(|| default_host_bps(tier));
        if req_bps > (host_cap_bps * 80 / 100) {
            score -= 600;
        } else if req_bps <= (host_cap_bps * 50 / 100) {
            score += 120;
        }
    }

    let height = rel.resolution_u64();
    let remux = is_remux_filename(&rel.filename);
    score += match (height, remux, pref) {
        (1080, false, QualityPref::Auto) => 220,
        (1080, true, QualityPref::Auto) => 160,
        (2160, _, QualityPref::Auto) => 120,
        (720, false, QualityPref::Auto) => 140,
        (h, _, QualityPref::MaxQuality) => (h as i32) / 5,
        _ => 80,
    };

    // Prefer native H.264 slightly when otherwise tied (cheaper decode/copy).
    let codec_lower = format!("{} {}", rel.codec.as_deref().unwrap_or(""), rel.filename)
        .to_ascii_lowercase();
    if codec_lower.contains("h.264")
        || codec_lower.contains("h264")
        || codec_lower.contains("x264")
        || codec_lower.contains("avc")
    {
        score += 20;
    }

    // Recent host throttle penalty.
    let throttles = broker.recent_throttles(&hk);
    if throttles > 0 {
        score -= (throttles.min(5) as i32) * 80;
    }

    // Slight bump for already-resolved non-4KHDHub direct CDN URLs.
    if rel.provider == ProviderKind::MovieBox {
        score += 50;
    }

    score
}

#[cfg(test)]
mod tests {
    use super::*;
    use moviebox_tui::models::SourceMirror;

    fn make_rel(filename: &str, size_mib: u64, quality: &str, mirror_label: &str, url: &str) -> Release {
        Release {
            provider: ProviderKind::FourKHdHub,
            filename: filename.to_string(),
            quality: Some(quality.to_string()),
            size_bytes: Some(size_mib * 1024 * 1024),
            codec: Some("H.264".to_string()),
            language: None,
            season: Some(1),
            episode: Some(2),
            mirrors: vec![SourceMirror {
                label: mirror_label.to_string(),
                resolver_url: url.to_string(),
                headers: Vec::new(),
                direct_file: true,
            }],
            resource_id: None,
        }
    }

    #[test]
    fn auto_ranking_deprioritizes_pixeldrain_remux_below_webdl_and_r2() {
        let broker = HostBroker::new();
        let pd_remux = make_rel(
            "A.Knight.S01E02.1080p.BluRay.REMUX.AVC.x264-LUMiX.mkv",
            8731,
            "1080p",
            "PixelDrain",
            "https://pixeldrain.dev/api/file/lumix",
        );
        let pd_webdl = make_rel(
            "A.Knight.S01E02.1080p.AMZN.WEB-DL.H.264.mkv",
            2206,
            "1080p",
            "PixelDrain",
            "https://pixeldrain.dev/api/file/webdl",
        );
        let r2_remux = make_rel(
            "A.Knight.S01E02.1080p.BluRay.REMUX.AVC.x264-LUMiX.mkv",
            8731,
            "1080p",
            "Download [FSLv2 Server]",
            "https://abc.r2.cloudflarestorage.com/ep2.mkv",
        );

        let s_pd_remux = score_release(&pd_remux, None, None, Some(2400), QualityPref::Auto, &broker);
        let s_pd_webdl = score_release(&pd_webdl, None, None, Some(2400), QualityPref::Auto, &broker);
        let s_r2_remux = score_release(&r2_remux, None, None, Some(2400), QualityPref::Auto, &broker);

        assert!(s_r2_remux > s_pd_webdl, "R2 REMUX ({s_r2_remux}) should beat PixelDrain WEB-DL ({s_pd_webdl})");
        assert!(s_pd_webdl > s_pd_remux, "PixelDrain WEB-DL ({s_pd_webdl}) should beat PixelDrain REMUX ({s_pd_remux})");
    }
}
