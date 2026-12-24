// Knot-style lightweight cross-device synchronization coordinator for Web.
// - Stable device_id & guest_user_id tracking for automatic guest -> account migration
// - Account-switch cache isolation (prevents leaking user A state into user B)
// - Coalesced revision check on login, focus, reconnect, and light background interval
// - Syncs player preferences (subtitle styles & video fit mode) immediately
import { api } from "../api/client";
import { applySyncedSubtitleStyles, getCurrentSubtitleStyles } from "../hooks/useSubtitleStyles";
import type { SyncStatusResponse, UserPrefs } from "../types/api";

const DEVICE_ID_KEY = "stream_device_id_v1";
const GUEST_USER_ID_KEY = "stream_guest_user_id_v1";
const ACTIVE_USER_KEY = "stream_active_user_id_v1";
const REVISIONS_KEY = "stream_sync_revisions_v1";
const PREFS_UPDATED_KEY = "stream_prefs_updated_at_ms_v1";
const VIDEO_FIT_KEY = "moviebox_video_fit_mode";

interface StoredRevisions {
  history: number;
  likes: number;
  lists: number;
  prefs: number;
}

const ZERO_REVS: StoredRevisions = { history: 0, likes: 0, lists: 0, prefs: 0 };

const PREFS_EXTRA_KEY = "stream_prefs_extra_v1";

interface ExtraPrefs {
  preferred_audio_lang: string | null;
  preferred_sub_lang: string | null;
  max_quality_height: number | null;
  active_provider: string | null;
}

const EMPTY_EXTRA: ExtraPrefs = {
  preferred_audio_lang: null,
  preferred_sub_lang: null,
  max_quality_height: null,
  active_provider: null,
};

let inFlightCheck: Promise<SyncStatusResponse | null> | null = null;
let lastStatus: SyncStatusResponse | null = null;
let prefsSyncTimer: number | null = null;

function readExtraPrefs(): ExtraPrefs {
  try {
    const raw = localStorage.getItem(PREFS_EXTRA_KEY);
    if (!raw) return EMPTY_EXTRA;
    const parsed = JSON.parse(raw) as Partial<ExtraPrefs>;
    return {
      preferred_audio_lang: typeof parsed.preferred_audio_lang === "string" ? parsed.preferred_audio_lang : null,
      preferred_sub_lang: typeof parsed.preferred_sub_lang === "string" ? parsed.preferred_sub_lang : null,
      max_quality_height: typeof parsed.max_quality_height === "number" ? parsed.max_quality_height : null,
      active_provider: typeof parsed.active_provider === "string" ? parsed.active_provider : null,
    };
  } catch {
    return EMPTY_EXTRA;
  }
}

function writeExtraPrefs(next: ExtraPrefs): void {
  try {
    localStorage.setItem(PREFS_EXTRA_KEY, JSON.stringify(next));
  } catch {
    // ignore storage errors
  }
}

export function getOrCreateDeviceId(): string {
  try {
    const existing = localStorage.getItem(DEVICE_ID_KEY);
    if (existing && existing.length >= 6) return existing;
    const fresh = `web_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
    localStorage.setItem(DEVICE_ID_KEY, fresh);
    return fresh;
  } catch {
    return `web_${Date.now().toString(36)}`;
  }
}

export function getStoredGuestUserId(): string | undefined {
  try {
    return localStorage.getItem(GUEST_USER_ID_KEY) || undefined;
  } catch {
    return undefined;
  }
}

export function setStoredGuestUserId(id: string | null): void {
  try {
    if (id) localStorage.setItem(GUEST_USER_ID_KEY, id);
    else localStorage.removeItem(GUEST_USER_ID_KEY);
  } catch {
    // ignore storage errors
  }
}

function readRevisions(): StoredRevisions {
  try {
    const raw = localStorage.getItem(REVISIONS_KEY);
    if (!raw) return ZERO_REVS;
    const parsed = JSON.parse(raw) as Partial<StoredRevisions>;
    return {
      history: Number(parsed.history) || 0,
      likes: Number(parsed.likes) || 0,
      lists: Number(parsed.lists) || 0,
      prefs: Number(parsed.prefs) || 0,
    };
  } catch {
    return ZERO_REVS;
  }
}

function writeRevisions(next: StoredRevisions): void {
  try {
    localStorage.setItem(REVISIONS_KEY, JSON.stringify(next));
  } catch {
    // ignore storage errors
  }
}

export function clearSyncSessionState(): void {
  lastStatus = null;
  if (prefsSyncTimer !== null) {
    window.clearTimeout(prefsSyncTimer);
    prefsSyncTimer = null;
  }
  try {
    localStorage.removeItem(REVISIONS_KEY);
    localStorage.removeItem(PREFS_UPDATED_KEY);
    localStorage.removeItem(PREFS_EXTRA_KEY);
    localStorage.removeItem(ACTIVE_USER_KEY);
  } catch {
    // ignore storage errors
  }
}

/**
 * Mirrors Knot's `prepareAccountSession`: clears stale revision markers when
 * switching between distinct real accounts so state never cross-pollinates.
 */
export function prepareAccountSession(userId: string | null | undefined, isGuest: boolean): boolean {
  if (!userId) return false;
  try {
    const prev = localStorage.getItem(ACTIVE_USER_KEY);
    const next = isGuest ? `guest_${userId}` : userId;
    const switchedReal = Boolean(prev) && !prev!.startsWith("guest_") && prev !== next;
    if (switchedReal) {
      clearSyncSessionState();
    }
    localStorage.setItem(ACTIVE_USER_KEY, next);
    setStoredGuestUserId(isGuest ? userId : null);
    return switchedReal;
  } catch {
    return false;
  }
}

function buildLocalPrefs(): UserPrefs {
  const styles = getCurrentSubtitleStyles();
  const extra = readExtraPrefs();
  let fit: "auto" | "fit" | "fill" = "auto";
  try {
    const rawFit = localStorage.getItem(VIDEO_FIT_KEY);
    if (rawFit === "auto" || rawFit === "fit" || rawFit === "fill") fit = rawFit;
  } catch {
    // ignore
  }
  let updatedAt = 0;
  try {
    updatedAt = Number(localStorage.getItem(PREFS_UPDATED_KEY)) || 0;
  } catch {
    // ignore
  }
  return {
    subtitle_styles: {
      font_size_px: styles.fontSizePx,
      vertical_align: styles.verticalAlign,
      vertical_offset_pct: styles.verticalOffsetPct,
      bg_opacity: styles.bgOpacity,
      text_color: styles.textColor,
      edge_style: styles.edgeStyle,
      sync_offset_secs: styles.syncOffsetSecs,
    },
    video_fit_mode: fit,
    preferred_audio_lang: extra.preferred_audio_lang,
    preferred_sub_lang: extra.preferred_sub_lang,
    max_quality_height: extra.max_quality_height,
    active_provider: extra.active_provider,
    updated_at_ms: updatedAt,
  };
}

function applyRemotePrefs(prefs: UserPrefs): void {
  applySyncedSubtitleStyles({
    fontSizePx: prefs.subtitle_styles.font_size_px,
    verticalAlign: prefs.subtitle_styles.vertical_align,
    verticalOffsetPct: prefs.subtitle_styles.vertical_offset_pct,
    bgOpacity: prefs.subtitle_styles.bg_opacity,
    textColor: prefs.subtitle_styles.text_color,
    edgeStyle: prefs.subtitle_styles.edge_style,
    syncOffsetSecs: prefs.subtitle_styles.sync_offset_secs,
  });
  writeExtraPrefs({
    preferred_audio_lang: prefs.preferred_audio_lang ?? null,
    preferred_sub_lang: prefs.preferred_sub_lang ?? null,
    max_quality_height: prefs.max_quality_height ?? null,
    active_provider: prefs.active_provider ?? null,
  });
  try {
    localStorage.setItem(VIDEO_FIT_KEY, prefs.video_fit_mode);
    localStorage.setItem(PREFS_UPDATED_KEY, String(prefs.updated_at_ms));
  } catch {
    // ignore
  }
}

export function markPrefsDirtyAndSync(): void {
  const now = Date.now();
  try {
    localStorage.setItem(PREFS_UPDATED_KEY, String(now));
  } catch {
    // ignore
  }
  const prefs = buildLocalPrefs();
  prefs.updated_at_ms = now;
  void api
    .syncPrefs(prefs)
    .then((res) => {
      const revs = readRevisions();
      revs.prefs = Math.max(revs.prefs, res.revision);
      writeRevisions(revs);
      if (res.prefs.updated_at_ms > prefs.updated_at_ms) {
        applyRemotePrefs(res.prefs);
        window.dispatchEvent(new CustomEvent("moviebox:synced", { detail: { prefs: res.prefs } }));
      }
    })
    .catch(() => undefined);
}

export function schedulePrefsSync(delayMs = 400): void {
  const now = Date.now();
  try {
    localStorage.setItem(PREFS_UPDATED_KEY, String(now));
  } catch {
    // ignore
  }
  if (prefsSyncTimer !== null) window.clearTimeout(prefsSyncTimer);
  prefsSyncTimer = window.setTimeout(() => {
    prefsSyncTimer = null;
    markPrefsDirtyAndSync();
  }, delayMs);
}

export function getLastSyncStatus(): SyncStatusResponse | null {
  return lastStatus;
}

export function checkAndSyncAll(force = false): Promise<SyncStatusResponse | null> {
  if (inFlightCheck) return inFlightCheck;
  inFlightCheck = (async () => {
    try {
      const status = await api.getSyncStatus();
      lastStatus = status;
      const local = readRevisions();
      const nextRevs = { ...local };
      let changed = false;

      if (force || status.prefs_revision > local.prefs) {
        const res = await api.syncPrefs(buildLocalPrefs());
        if (res.prefs.updated_at_ms > 0) {
          applyRemotePrefs(res.prefs);
        }
        nextRevs.prefs = Math.max(nextRevs.prefs, res.revision);
        changed = true;
      }

      if (force || status.history_revision > local.history) {
        nextRevs.history = Math.max(nextRevs.history, status.history_revision);
        changed = true;
      }
      if (force || status.likes_revision > local.likes) {
        nextRevs.likes = Math.max(nextRevs.likes, status.likes_revision);
        changed = true;
      }
      if (force || status.lists_revision > local.lists) {
        nextRevs.lists = Math.max(nextRevs.lists, status.lists_revision);
        changed = true;
      }

      writeRevisions(nextRevs);
      if (changed) {
        window.dispatchEvent(new CustomEvent("moviebox:synced", { detail: status }));
      }
      return status;
    } catch {
      return null;
    } finally {
      inFlightCheck = null;
    }
  })();
  return inFlightCheck;
}
