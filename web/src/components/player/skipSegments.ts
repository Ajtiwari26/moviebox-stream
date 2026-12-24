export type SkipKind = "intro" | "recap" | "outro" | "post_credits";

export interface SkipSegment {
  kind: SkipKind | string;
  start_secs: number;
  end_secs: number;
  source: "chapters" | "introdb" | "subtitle_gap" | string;
}

export interface SimpleCue {
  startSecs: number;
  endSecs: number;
  text: string;
}

const NON_DIALOGUE_RE =
  /^(\s*\[.*?\]\s*|\s*\(.*?\)\s*|♪+|♫+|music|theme music|intro music|opening theme|credits|end credits|instrumental)+$/i;

/**
 * Direct port of Knot's Stage 1 LRC gap formula to movie/series subtitle cues.
 * Detects opening non-dialogue intro gaps (>= 25s inside the first 5 min) and
 * closing credits gaps (last 5 min) when Chapters/IntroDB returned no marker.
 */
export function detectSubtitleSkipSegments(
  cues: SimpleCue[],
  durationSecs: number,
  isSeries: boolean,
): SkipSegment[] {
  if (!isSeries || cues.length < 3 || !Number.isFinite(durationSecs) || durationSecs < 300) {
    return [];
  }

  const dialogue = cues
    .filter((c) => {
      if (!Number.isFinite(c.startSecs) || !Number.isFinite(c.endSecs) || c.endSecs <= c.startSecs) {
        return false;
      }
      const clean = c.text.replace(/<[^>]*>/g, "").replace(/\s+/g, " ").trim();
      return clean.length > 0 && !NON_DIALOGUE_RE.test(clean);
    })
    .sort((a, b) => a.startSecs - b.startSecs);

  if (dialogue.length < 3) return [];

  const found: SkipSegment[] = [];

  // Leading intro before first spoken line (e.g., cold-open-less opening credits)
  const first = dialogue[0];
  if (first.startSecs >= 28 && first.startSecs <= 210) {
    found.push({
      kind: "intro",
      start_secs: 0,
      end_secs: Math.max(0, first.startSecs - 0.5),
      source: "subtitle_gap",
    });
  } else {
    // Mid-opening theme gap inside the first 5 minutes (after a cold open)
    for (let i = 0; i < dialogue.length - 1; i++) {
      const cur = dialogue[i];
      const next = dialogue[i + 1];
      if (cur.endSecs > 240) break;
      const gap = next.startSecs - cur.endSecs;
      if (gap >= 25 && gap <= 165 && next.startSecs <= 330) {
        found.push({
          kind: "intro",
          start_secs: cur.endSecs + 0.5,
          end_secs: next.startSecs - 0.5,
          source: "subtitle_gap",
        });
        break;
      }
    }
  }

  // Closing credits gap after final spoken line
  const last = dialogue[dialogue.length - 1];
  const trailing = durationSecs - last.endSecs;
  if (trailing >= 25 && trailing <= 300) {
    found.push({
      kind: "outro",
      start_secs: last.endSecs + 1.0,
      end_secs: durationSecs,
      source: "subtitle_gap",
    });
  }

  return found;
}

/**
 * Merges Stage 1 (chapters / IntroDB) with Stage 2 (subtitle gap fallback),
 * letting Stage 1 always win for a given segment kind.
 */
export function mergeSkipSegments(
  primary: SkipSegment[],
  fallback: SkipSegment[],
): SkipSegment[] {
  const byKind = new Map<string, SkipSegment>();
  const rank = (source: string) =>
    source === "introdb" ? 3 : source === "chapters" ? 2 : 1;

  for (const seg of [...primary, ...fallback]) {
    if (!Number.isFinite(seg.start_secs) || !Number.isFinite(seg.end_secs) || seg.end_secs <= seg.start_secs + 3) {
      continue;
    }
    const existing = byKind.get(seg.kind);
    if (!existing || rank(seg.source) > rank(existing.source)) {
      byKind.set(seg.kind, seg);
    }
  }

  return Array.from(byKind.values()).sort((a, b) => a.start_secs - b.start_secs);
}

export function activeSkipSegment(
  segments: SkipSegment[],
  currentTime: number,
): SkipSegment | null {
  for (const seg of segments) {
    if (currentTime >= seg.start_secs && currentTime < seg.end_secs - 1.5) {
      return seg;
    }
  }
  return null;
}

export function skipLabel(kind: SkipKind | string): string {
  switch (kind) {
    case "recap":
      return "Skip Recap";
    case "outro":
      return "Next Episode";
    case "post_credits":
      return "Skip to Post-Credits";
    default:
      return "Skip Intro";
  }
}
