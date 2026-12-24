const LANG_ALIASES: Record<string, string[]> = {
  en: ["en", "eng", "english"],
  hi: ["hi", "hin", "hindi"],
  es: ["es", "spa", "spanish", "espanol", "castellano"],
  fr: ["fr", "fra", "fre", "french", "francais"],
  de: ["de", "deu", "ger", "german", "deutsch"],
  it: ["it", "ita", "italian", "italiano"],
  ja: ["ja", "jpn", "japanese"],
  ko: ["ko", "kor", "korean"],
  zh: ["zh", "zho", "chi", "chinese", "mandarin", "cantonese"],
  pt: ["pt", "por", "portuguese", "portugues"],
  ru: ["ru", "rus", "russian"],
  ar: ["ar", "ara", "arabic"],
  tr: ["tr", "tur", "turkish"],
  bn: ["bn", "ben", "bengali", "bangla"],
  ta: ["ta", "tam", "tamil"],
  te: ["te", "tel", "telugu"],
  ml: ["ml", "mal", "malayalam"],
  kn: ["kn", "kan", "kannada"],
  mr: ["mr", "mar", "marathi"],
  pa: ["pa", "pan", "punjabi"],
  id: ["id", "ind", "indonesian"],
  th: ["th", "tha", "thai"],
  vi: ["vi", "vie", "vietnamese"],
  nl: ["nl", "nld", "dut", "dutch"],
  pl: ["pl", "pol", "polish"],
};

const ALIAS_TO_CANON = new Map<string, string>();
for (const [canon, aliases] of Object.entries(LANG_ALIASES)) {
  for (const a of aliases) {
    ALIAS_TO_CANON.set(a, canon);
  }
}

export function normalizeLangCode(raw: string | null | undefined, allowLegacyIn = false): string {
  if (!raw) return "";
  const cleaned = raw.trim().toLowerCase().split(/[-_]/)[0];
  if (!cleaned || cleaned === "und") return "";
  if (allowLegacyIn && cleaned === "in") return "id";
  return ALIAS_TO_CANON.get(cleaned) ?? cleaned;
}

function tokenizeName(raw: string): string[] {
  return raw
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean);
}

function trackDescriptorKind(s: string): string {
  const lower = s.toLowerCase();
  if (/\bforced\b/.test(lower)) return "forced";
  if (/\b(sdh|cc)\b/.test(lower)) return "sdh";
  if (/\bcommentary\b/.test(lower)) return "commentary";
  if (/\bsigns\b/.test(lower)) return "signs";
  return "standard";
}

export interface MinimalSubtitleLike {
  name: string;
}

export interface MinimalTextTrackLike {
  id?: number;
  label?: string | null;
  language?: string | null;
}

/**
 * Checks whether an embedded Shaka text track duplicates an already listed subtitle
 * without false substring collisions (e.g. "es" inside "Indonesian" or "en" inside "French").
 */
export function isDuplicateSubtitleTrack(
  existingSubs: MinimalSubtitleLike[],
  track: MinimalTextTrackLike,
): boolean {
  const label = (track.label ?? "").trim().toLowerCase();
  const trackLangCanon = normalizeLangCode(track.language, true);
  const trackKind = trackDescriptorKind(label);

  for (const sub of existingSubs) {
    const subNorm = sub.name.trim().toLowerCase();
    if (label && subNorm === label) return true;
    if (!trackLangCanon) continue;
    const tokens = tokenizeName(subNorm);
    const subLangMatched = tokens.some((tok) => normalizeLangCode(tok) === trackLangCanon);
    if (subLangMatched) {
      // Keep distinct variants (e.g. "English", "English SDH", "English Forced").
      if (trackDescriptorKind(subNorm) !== trackKind) {
        continue;
      }
      return true;
    }
  }
  return false;
}

export interface MinimalAudioTrackLike {
  language: string;
  label?: string | null;
  roles?: string[] | null;
  channelsCount?: number | null;
  active?: boolean;
}

export function getAudioTrackCompositeKey(t: MinimalAudioTrackLike): string {
  return `${t.language}|${t.label ?? ""}|${(t.roles ?? []).join(",")}|${t.channelsCount ?? 0}`;
}

export function resolveShakaAudioTrack<T extends MinimalAudioTrackLike>(
  tracks: T[],
  target: { trackKey?: string; trackIndex?: number; id?: string },
): T | undefined {
  if (!tracks.length) return undefined;
  if (target.trackKey) {
    const exact = tracks.find((t) => getAudioTrackCompositeKey(t) === target.trackKey);
    if (exact) return exact;
  }
  if (typeof target.trackIndex === "number" && target.trackIndex >= 0 && target.trackIndex < tracks.length) {
    return tracks[target.trackIndex];
  }
  if (target.id?.startsWith("shaka-")) {
    const parsedIdx = Number(target.id.split("-")[1]);
    if (Number.isInteger(parsedIdx) && parsedIdx >= 0 && parsedIdx < tracks.length) {
      return tracks[parsedIdx];
    }
  }
  return undefined;
}
