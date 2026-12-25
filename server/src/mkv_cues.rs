use serde::{Deserialize, Serialize};

const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POSITION: u32 = 0x53AC;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMECODE_SCALE: u32 = 0x002A_D7B1;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;

const MAX_CUES_POINTS: usize = 20_000;
const UNKNOWN_SIZE: u64 = u64::MAX;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MkvCuesIndex {
    pub timecode_scale_ns: u64,
    pub segment_data_offset: u64,
    /// Sorted by `pts_ms`: `(pts_ms, absolute_file_byte_offset)`.
    pub points: Vec<(u32, u64)>,
}

impl MkvCuesIndex {
    /// Binary search for the latest keyframe cluster at or before `target_ms`.
    pub fn lookup_offset(&self, target_ms: u32) -> Option<(u32, u64)> {
        if self.points.is_empty() {
            return None;
        }
        let idx = self.points.partition_point(|&(t, _)| t <= target_ms);
        if idx == 0 {
            self.points.first().copied()
        } else {
            Some(self.points[idx - 1])
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MkvHeaderMeta {
    pub segment_data_offset: u64,
    pub timecode_scale_ns: u64,
    /// Absolute byte offset in the file where the `Cues` EBML element starts.
    pub cues_abs_offset: Option<u64>,
}

fn read_vint(buf: &[u8], pos: usize, strip_marker: bool) -> Option<(u64, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > buf.len() {
        return None;
    }
    let mask = if len == 8 { 0 } else { 0xFFu8 >> len };
    let mut val = if strip_marker {
        (first & mask) as u64
    } else {
        first as u64
    };
    let mut all_ones = strip_marker && (first & mask) == mask;
    for &b in &buf[pos + 1..pos + len] {
        val = (val << 8) | b as u64;
        if b != 0xFF {
            all_ones = false;
        }
    }
    if strip_marker && all_ones {
        return Some((UNKNOWN_SIZE, len));
    }
    Some((val, len))
}

fn read_uint(buf: &[u8]) -> Option<u64> {
    if buf.is_empty() || buf.len() > 8 {
        return None;
    }
    let mut val = 0u64;
    for &b in buf {
        val = (val << 8) | b as u64;
    }
    Some(val)
}

fn find_segment_data_offset(head: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos < head.len() {
        let (id, id_len) = read_vint(head, pos, false)?;
        let (size, sz_len) = read_vint(head, pos + id_len, true)?;
        let payload_start = pos + id_len + sz_len;
        if id as u32 == ID_SEGMENT {
            return Some(payload_start as u64);
        }
        if size == UNKNOWN_SIZE {
            return None;
        }
        let next = payload_start.checked_add(size as usize)?;
        if next > head.len() {
            return None;
        }
        pos = next;
    }
    None
}

/// Inspect the pinned header bytes (`0..4 MiB`) for `Segment`, `TimecodeScale`, and `SeekHead -> Cues`.
pub fn parse_mkv_header(head: &[u8]) -> Option<MkvHeaderMeta> {
    let seg_data_off = find_segment_data_offset(head)? as usize;
    let mut timecode_scale_ns = 1_000_000u64; // Matroska default: 1ms
    let mut cues_rel_offset: Option<u64> = None;

    let mut pos = seg_data_off;
    let limit = head.len();
    while pos < limit {
        let Some((id, id_len)) = read_vint(head, pos, false) else {
            break;
        };
        let Some((size, sz_len)) = read_vint(head, pos + id_len, true) else {
            break;
        };
        let payload_start = pos + id_len + sz_len;
        if size == UNKNOWN_SIZE {
            break;
        }
        let Some(payload_end) = payload_start.checked_add(size as usize) else {
            break;
        };
        if payload_end > limit {
            break;
        }
        let slice = &head[payload_start..payload_end];
        match id as u32 {
            ID_SEEK_HEAD => {
                if let Some(off) = parse_seek_head_for_cues(slice) {
                    cues_rel_offset = Some(off);
                }
            }
            ID_INFO => {
                if let Some(scale) = parse_info_timecode_scale(slice) {
                    timecode_scale_ns = scale;
                }
            }
            ID_CUES => {
                cues_rel_offset = Some((pos - seg_data_off) as u64);
                break;
            }
            _ => {}
        }
        pos = payload_end;
    }

    Some(MkvHeaderMeta {
        segment_data_offset: seg_data_off as u64,
        timecode_scale_ns,
        cues_abs_offset: cues_rel_offset.and_then(|rel| (seg_data_off as u64).checked_add(rel)),
    })
}

/// Build a minimal valid Matroska stream prefix (`EBML` + unknown-size `Segment` + `Info` + `Tracks`)
/// from the opening bytes of an MKV file so a single `Cluster` chunk can be piped to FFmpeg locally
/// without downloading fonts/attachments or triggering remote seeks.
pub fn build_mkv_stream_prefix(head: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 0usize;
    let mut ebml_slice: Option<&[u8]> = None;
    let mut seg_data_off: Option<usize> = None;
    while pos < head.len() {
        let (id, id_len) = read_vint(head, pos, false)?;
        let (size, sz_len) = read_vint(head, pos + id_len, true)?;
        let payload_start = pos + id_len + sz_len;
        if id as u32 == ID_SEGMENT {
            seg_data_off = Some(payload_start);
            break;
        }
        if size == UNKNOWN_SIZE {
            return None;
        }
        let next = payload_start.checked_add(size as usize)?;
        if next > head.len() {
            return None;
        }
        if ebml_slice.is_none() {
            ebml_slice = Some(&head[pos..next]);
        }
        pos = next;
    }

    let ebml = ebml_slice?;
    let mut out = Vec::with_capacity(64 * 1024);
    out.extend_from_slice(ebml);
    out.extend_from_slice(&ID_SEGMENT.to_be_bytes());
    out.extend_from_slice(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);

    let mut cur = seg_data_off?;
    let mut saw_info = false;
    let mut saw_tracks = false;
    while cur < head.len() {
        let Some((id, id_len)) = read_vint(head, cur, false) else {
            break;
        };
        let Some((size, sz_len)) = read_vint(head, cur + id_len, true) else {
            break;
        };
        if id as u32 == ID_CLUSTER || id as u32 == ID_CUES {
            break;
        }
        let payload_start = cur + id_len + sz_len;
        if size == UNKNOWN_SIZE {
            break;
        }
        let Some(payload_end) = payload_start.checked_add(size as usize) else {
            break;
        };
        if payload_end > head.len() {
            break;
        }
        match id as u32 {
            ID_INFO => {
                out.extend_from_slice(&head[cur..payload_end]);
                saw_info = true;
            }
            ID_TRACKS => {
                out.extend_from_slice(&head[cur..payload_end]);
                saw_tracks = true;
            }
            _ => {
                // Skip SeekHead, Attachments (fonts), Void, Chapters, Tags to keep prefix tiny.
            }
        }
        cur = payload_end;
        if saw_info && saw_tracks {
            break;
        }
    }

    (saw_info && saw_tracks).then_some(out)
}

fn parse_seek_head_for_cues(buf: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos < buf.len() {
        let (id, id_len) = read_vint(buf, pos, false)?;
        let (size, sz_len) = read_vint(buf, pos + id_len, true)?;
        let start = pos + id_len + sz_len;
        if size == UNKNOWN_SIZE {
            return None;
        }
        let end = start.checked_add(size as usize)?;
        if end > buf.len() {
            return None;
        }
        if id as u32 == ID_SEEK {
            let mut s_pos = start;
            let mut target_id: Option<u64> = None;
            let mut seek_pos: Option<u64> = None;
            while s_pos < end {
                let (sid, sid_len) = read_vint(buf, s_pos, false)?;
                let (ssz, ssz_len) = read_vint(buf, s_pos + sid_len, true)?;
                let sstart = s_pos + sid_len + ssz_len;
                if ssz == UNKNOWN_SIZE {
                    break;
                }
                let send = sstart.checked_add(ssz as usize)?;
                if send > end {
                    break;
                }
                match sid as u32 {
                    ID_SEEK_ID => target_id = read_uint(&buf[sstart..send]),
                    ID_SEEK_POSITION => seek_pos = read_uint(&buf[sstart..send]),
                    _ => {}
                }
                s_pos = send;
            }
            if target_id == Some(ID_CUES as u64)
                && let Some(p) = seek_pos
            {
                return Some(p);
            }
        }
        pos = end;
    }
    None
}

fn parse_info_timecode_scale(buf: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos < buf.len() {
        let (id, id_len) = read_vint(buf, pos, false)?;
        let (size, sz_len) = read_vint(buf, pos + id_len, true)?;
        let start = pos + id_len + sz_len;
        if size == UNKNOWN_SIZE {
            return None;
        }
        let end = start.checked_add(size as usize)?;
        if end > buf.len() {
            return None;
        }
        if id as u32 == ID_TIMECODE_SCALE {
            return read_uint(&buf[start..end]);
        }
        pos = end;
    }
    None
}

/// Parse an EBML `Cues` element starting at byte 0 of `cues_buf`.
pub fn parse_cues(meta: MkvHeaderMeta, cues_buf: &[u8]) -> Option<MkvCuesIndex> {
    let (id, id_len) = read_vint(cues_buf, 0, false)?;
    if id as u32 != ID_CUES {
        return None;
    }
    let (size, sz_len) = read_vint(cues_buf, id_len, true)?;
    let start = id_len + sz_len;
    let end = if size == UNKNOWN_SIZE {
        cues_buf.len()
    } else {
        start.checked_add(size as usize)?.min(cues_buf.len())
    };

    let mut points = Vec::new();
    let mut pos = start;
    while pos < end && points.len() < MAX_CUES_POINTS {
        let Some((pid, pid_len)) = read_vint(cues_buf, pos, false) else {
            break;
        };
        let Some((psz, psz_len)) = read_vint(cues_buf, pos + pid_len, true) else {
            break;
        };
        let pstart = pos + pid_len + psz_len;
        if psz == UNKNOWN_SIZE {
            break;
        }
        let Some(pend) = pstart.checked_add(psz as usize) else {
            break;
        };
        if pend > end {
            break;
        }
        if pid as u32 == ID_CUE_POINT {
            let mut cpos = pstart;
            let mut cue_time: Option<u64> = None;
            let mut cluster_rel: Option<u64> = None;
            while cpos < pend {
                let Some((cid, cid_len)) = read_vint(cues_buf, cpos, false) else {
                    break;
                };
                let Some((csz, csz_len)) = read_vint(cues_buf, cpos + cid_len, true) else {
                    break;
                };
                let cstart = cpos + cid_len + csz_len;
                if csz == UNKNOWN_SIZE {
                    break;
                }
                let Some(cend) = cstart.checked_add(csz as usize) else {
                    break;
                };
                if cend > pend {
                    break;
                }
                match cid as u32 {
                    ID_CUE_TIME => cue_time = read_uint(&cues_buf[cstart..cend]),
                    ID_CUE_TRACK_POSITIONS if cluster_rel.is_none() => {
                        cluster_rel = parse_cue_cluster_pos(&cues_buf[cstart..cend]);
                    }
                    _ => {}
                }
                cpos = cend;
            }
            if let (Some(t), Some(rel)) = (cue_time, cluster_rel) {
                let pts_ms = ((t.saturating_mul(meta.timecode_scale_ns)) / 1_000_000) as u32;
                let abs_off = meta.segment_data_offset.saturating_add(rel);
                points.push((pts_ms, abs_off));
            }
        }
        pos = pend;
    }

    if points.is_empty() {
        return None;
    }
    points.sort_by_key(|&(t, _)| t);
    points.dedup_by_key(|p| p.0);
    Some(MkvCuesIndex {
        timecode_scale_ns: meta.timecode_scale_ns,
        segment_data_offset: meta.segment_data_offset,
        points,
    })
}

fn parse_cue_cluster_pos(buf: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos < buf.len() {
        let (id, id_len) = read_vint(buf, pos, false)?;
        let (size, sz_len) = read_vint(buf, pos + id_len, true)?;
        let start = pos + id_len + sz_len;
        if size == UNKNOWN_SIZE {
            return None;
        }
        let end = start.checked_add(size as usize)?;
        if end > buf.len() {
            return None;
        }
        if id as u32 == ID_CUE_CLUSTER_POSITION {
            return read_uint(&buf[start..end]);
        }
        pos = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::from(id);
        assert!(payload.len() < 127);
        out.push(0x80 | payload.len() as u8);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn parses_seekhead_info_cues_and_binary_searches_keyframe() {
        let ebml_hdr = elem(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x86, 0x81, 0x01]);
        let info = elem(&[0x15, 0x49, 0xA9, 0x66], &elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()));

        let seek_id = elem(&[0x53, 0xAB], &[0x1C, 0x53, 0xBB, 0x6B]);
        let seek_pos = elem(&[0x53, 0xAC], &[0x40]); // relative 64 inside Segment
        let seek = elem(&[0x4D, 0xBB], &[seek_id, seek_pos].concat());
        let seek_head = elem(&[0x11, 0x4D, 0x9B, 0x74], &seek);

        let mut seg_payload = Vec::new();
        seg_payload.extend_from_slice(&seek_head);
        seg_payload.extend_from_slice(&info);
        let segment = elem(&[0x18, 0x53, 0x80, 0x67], &seg_payload);

        let mut file_head = ebml_hdr;
        let expected_seg_data = file_head.len() + 5; // 4-byte ID + 1-byte size
        file_head.extend_from_slice(&segment);

        let meta = parse_mkv_header(&file_head).expect("parsed mkv header");
        assert_eq!(meta.segment_data_offset, expected_seg_data as u64);
        assert_eq!(meta.timecode_scale_ns, 1_000_000);
        assert_eq!(meta.cues_abs_offset, Some(expected_seg_data as u64 + 64));

        // Build synthetic Cues with 2 keyframe entries: 0ms -> +100, 10000ms -> +5000
        let cp1 = elem(
            &[0xBB],
            &[
                elem(&[0xB3], &[0]),
                elem(&[0xB7], &elem(&[0xF1], &[100])),
            ]
            .concat(),
        );
        let cp2 = elem(
            &[0xBB],
            &[
                elem(&[0xB3], &10_000u16.to_be_bytes()),
                elem(&[0xB7], &elem(&[0xF1], &5_000u16.to_be_bytes())),
            ]
            .concat(),
        );
        let cues = elem(&[0x1C, 0x53, 0xBB, 0x6B], &[cp1, cp2].concat());
        let idx = parse_cues(meta, &cues).expect("parsed cues");

        assert_eq!(idx.lookup_offset(0), Some((0, meta.segment_data_offset + 100)));
        assert_eq!(idx.lookup_offset(9_999), Some((0, meta.segment_data_offset + 100)));
        assert_eq!(
            idx.lookup_offset(12_500),
            Some((10_000, meta.segment_data_offset + 5_000))
        );
    }

    #[test]
    fn builds_minimal_mkv_stream_prefix_skipping_seekhead_and_attachments() {
        let ebml_hdr = elem(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x86, 0x81, 0x01]);
        let seek_head = elem(&[0x11, 0x4D, 0x9B, 0x74], &[0xAA, 0xBB]);
        let info = elem(
            &[0x15, 0x49, 0xA9, 0x66],
            &elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()),
        );
        let attachments = elem(&[0x19, 0x41, 0xA4, 0x69], &[0x42; 32]);
        let tracks = elem(&[0x16, 0x54, 0xAE, 0x6B], &[0xAE, 0x81, 0x01]);
        let cluster = elem(&[0x1F, 0x43, 0xB6, 0x75], &[0xE7, 0x81, 0x00]);

        let seg_payload = [seek_head, info.clone(), attachments, tracks.clone(), cluster].concat();
        let segment = elem(&[0x18, 0x53, 0x80, 0x67], &seg_payload);
        let file = [ebml_hdr.clone(), segment].concat();

        let prefix = build_mkv_stream_prefix(&file).expect("valid prefix");
        assert!(prefix.starts_with(&ebml_hdr));
        assert!(prefix.windows(4).any(|w| w == [0x15, 0x49, 0xA9, 0x66]));
        assert!(prefix.windows(4).any(|w| w == [0x16, 0x54, 0xAE, 0x6B]));
        // SeekHead, Attachments, and Cluster must be omitted.
        assert!(!prefix.windows(4).any(|w| w == [0x11, 0x4D, 0x9B, 0x74]));
        assert!(!prefix.windows(4).any(|w| w == [0x19, 0x41, 0xA4, 0x69]));
        assert!(!prefix.windows(4).any(|w| w == [0x1F, 0x43, 0xB6, 0x75]));
        // Segment size is rewritten to 8-byte unknown size.
        let seg_hdr = &prefix[ebml_hdr.len()..ebml_hdr.len() + 12];
        assert_eq!(&seg_hdr[0..4], &ID_SEGMENT.to_be_bytes());
        assert_eq!(&seg_hdr[4..12], &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    }
}
