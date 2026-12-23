export interface VttCue {
  startSecs: number;
  endSecs: number;
  text: string;
}

export interface ThumbnailCue {
  startSecs: number;
  endSecs: number;
  imageUrl: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export function parseVttTimestamp(raw: string): number | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const clean = trimmed.split(/\s+/)[0].replace(",", ".");
  const parts = clean.split(":");
  if (parts.length < 2 || parts.length > 3) return null;
  let hours = 0;
  let mins = 0;
  let secs = 0;
  if (parts.length === 3) {
    hours = Number(parts[0]);
    mins = Number(parts[1]);
    secs = Number(parts[2]);
  } else {
    mins = Number(parts[0]);
    secs = Number(parts[1]);
  }
  if ([hours, mins, secs].some((n) => !Number.isFinite(n) || n < 0)) return null;
  return hours * 3600 + mins * 60 + secs;
}

export function parseWebVttCues(rawText: string): VttCue[] {
  if (typeof rawText !== "string" || !rawText) return [];
  const normalized = rawText.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const blocks = normalized.split(/\n{2,}/);
  const cues: VttCue[] = [];

  for (const block of blocks) {
    const lines = block.split("\n").map((l) => l.trimEnd());
    const tsIndex = lines.findIndex((l) => l.includes("-->"));
    if (tsIndex === -1) continue;
    const [left = "", right = ""] = lines[tsIndex].split("-->");
    const startSecs = parseVttTimestamp(left);
    const endSecs = parseVttTimestamp(right);
    if (startSecs === null || endSecs === null || endSecs < startSecs) continue;

    const text = lines
      .slice(tsIndex + 1)
      .join("\n")
      .replace(/<\/?(c|v|lang)[^>]*>/gi, "")
      .trim();
    if (!text) continue;
    cues.push({ startSecs, endSecs, text });
  }
  cues.sort((a, b) => a.startSecs - b.startSecs);
  return cues;
}

export function parseThumbnailSpritesVtt(rawText: string): ThumbnailCue[] {
  if (typeof rawText !== "string" || !rawText) return [];
  const normalized = rawText.replace(/^\uFEFF/, "").replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const blocks = normalized.split(/\n{2,}/);
  const thumbs: ThumbnailCue[] = [];

  for (const block of blocks) {
    const lines = block.split("\n").map((l) => l.trim());
    const tsIndex = lines.findIndex((l) => l.includes("-->"));
    if (tsIndex === -1) continue;
    const [left = "", right = ""] = lines[tsIndex].split("-->");
    const startSecs = parseVttTimestamp(left);
    const endSecs = parseVttTimestamp(right);
    const payloadLine = lines[tsIndex + 1] ?? "";
    if (startSecs === null || endSecs === null || endSecs < startSecs || !payloadLine) continue;

    const [imgPart = "", frag = ""] = payloadLine.split("#xywh=");
    if (!imgPart || !frag) continue;
    const nums = frag.split(",").map((n) => Number(n.trim()));
    if (nums.length !== 4 || nums.some((n) => !Number.isFinite(n))) continue;
    if (nums[2] <= 0 || nums[3] <= 0) continue;
    thumbs.push({
      startSecs,
      endSecs,
      imageUrl: imgPart,
      x: nums[0],
      y: nums[1],
      w: nums[2],
      h: nums[3],
    });
  }
  thumbs.sort((a, b) => a.startSecs - b.startSecs);
  return thumbs;
}

export function findThumbnailAtTime(cues: ThumbnailCue[], timeSecs: number): ThumbnailCue | null {
  if (!Array.isArray(cues) || !cues.length || !Number.isFinite(timeSecs)) return null;
  let lo = 0;
  let hi = cues.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const c = cues[mid];
    if (timeSecs >= c.startSecs && timeSecs < c.endSecs) {
      return c;
    }
    if (timeSecs < c.startSecs) {
      hi = mid - 1;
    } else {
      lo = mid + 1;
    }
  }
  return null;
}

export function findNearestThumbnail(
  cues: ThumbnailCue[],
  timeSecs: number,
  maxDeltaSecs = 12,
): ThumbnailCue | null {
  if (
    !Array.isArray(cues) ||
    !cues.length ||
    !Number.isFinite(timeSecs) ||
    !Number.isFinite(maxDeltaSecs) ||
    maxDeltaSecs < 0
  ) {
    return null;
  }

  let bestCue: ThumbnailCue | null = null;
  let bestDist = Infinity;

  for (const cue of cues) {
    if (timeSecs >= cue.startSecs && timeSecs < cue.endSecs) {
      return cue;
    }
    const dist =
      timeSecs < cue.startSecs
        ? cue.startSecs - timeSecs
        : timeSecs > cue.endSecs
          ? timeSecs - cue.endSecs
          : 0;
    if (dist < bestDist) {
      bestDist = dist;
      bestCue = cue;
    }
  }

  return bestDist <= maxDeltaSecs ? bestCue : null;
}
