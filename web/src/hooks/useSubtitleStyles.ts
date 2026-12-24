import { useSyncExternalStore } from "react";
import type { EdgeStyle, SubtitleStyleSettings, VerticalAlign } from "../types/api";

const STORAGE_KEY = "moviebox_web_subtitle_styles_v1";

export const DEFAULT_SUBTITLE_STYLES: SubtitleStyleSettings = {
  fontSizePx: 28,
  verticalAlign: "bottom",
  verticalOffsetPct: 8,
  bgOpacity: 0.6,
  textColor: "#FFFFFF",
  edgeStyle: "drop-shadow",
  syncOffsetSecs: 0,
};

const VALID_ALIGNS = new Set<VerticalAlign>(["bottom", "center", "top"]);
const VALID_EDGES = new Set<EdgeStyle>(["drop-shadow", "outline", "none"]);

function clampNumber(value: unknown, min: number, max: number, fallback: number): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, value));
}

function sanitizeStyles(raw: unknown): SubtitleStyleSettings {
  if (!raw || typeof raw !== "object") return DEFAULT_SUBTITLE_STYLES;
  const obj = raw as Record<string, unknown>;
  const verticalAlign =
    typeof obj.verticalAlign === "string" && VALID_ALIGNS.has(obj.verticalAlign as VerticalAlign)
      ? (obj.verticalAlign as VerticalAlign)
      : DEFAULT_SUBTITLE_STYLES.verticalAlign;
  const edgeStyle =
    typeof obj.edgeStyle === "string" && VALID_EDGES.has(obj.edgeStyle as EdgeStyle)
      ? (obj.edgeStyle as EdgeStyle)
      : DEFAULT_SUBTITLE_STYLES.edgeStyle;
  const textColor =
    typeof obj.textColor === "string" && /^#[0-9a-fA-F]{3,8}$/.test(obj.textColor)
      ? obj.textColor
      : DEFAULT_SUBTITLE_STYLES.textColor;

  return {
    fontSizePx: clampNumber(obj.fontSizePx, 12, 72, DEFAULT_SUBTITLE_STYLES.fontSizePx),
    verticalAlign,
    verticalOffsetPct: clampNumber(
      obj.verticalOffsetPct,
      0,
      45,
      DEFAULT_SUBTITLE_STYLES.verticalOffsetPct,
    ),
    bgOpacity: clampNumber(obj.bgOpacity, 0, 1, DEFAULT_SUBTITLE_STYLES.bgOpacity),
    textColor,
    edgeStyle,
    syncOffsetSecs: clampNumber(obj.syncOffsetSecs, -30, 30, DEFAULT_SUBTITLE_STYLES.syncOffsetSecs),
  };
}

function readFromStorage(): SubtitleStyleSettings {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (!saved) return DEFAULT_SUBTITLE_STYLES;
    return sanitizeStyles(JSON.parse(saved));
  } catch {
    return DEFAULT_SUBTITLE_STYLES;
  }
}

function writeToStorage(next: SubtitleStyleSettings): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // ignore storage errors
  }
}

const listeners = new Set<() => void>();
let currentStyles: SubtitleStyleSettings =
  typeof window !== "undefined" ? readFromStorage() : DEFAULT_SUBTITLE_STYLES;
let storageListenerAttached = false;

function emitChange(): void {
  for (const listener of listeners) {
    listener();
  }
}

function handleStorageEvent(ev: StorageEvent): void {
  if (ev.key !== STORAGE_KEY) return;
  currentStyles = readFromStorage();
  emitChange();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (!storageListenerAttached && typeof window !== "undefined") {
    window.addEventListener("storage", handleStorageEvent);
    storageListenerAttached = true;
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && storageListenerAttached && typeof window !== "undefined") {
      window.removeEventListener("storage", handleStorageEvent);
      storageListenerAttached = false;
    }
  };
}

function getSnapshot(): SubtitleStyleSettings {
  return currentStyles;
}

function getServerSnapshot(): SubtitleStyleSettings {
  return DEFAULT_SUBTITLE_STYLES;
}

function updateStyle<K extends keyof SubtitleStyleSettings>(
  key: K,
  value: SubtitleStyleSettings[K],
): void {
  const next = sanitizeStyles({ ...currentStyles, [key]: value });
  currentStyles = next;
  writeToStorage(next);
  emitChange();
}

function resetStyles(): void {
  currentStyles = DEFAULT_SUBTITLE_STYLES;
  writeToStorage(DEFAULT_SUBTITLE_STYLES);
  emitChange();
}

export function applySyncedSubtitleStyles(raw: unknown): void {
  const next = sanitizeStyles(raw);
  currentStyles = next;
  writeToStorage(next);
  emitChange();
}

export function getCurrentSubtitleStyles(): SubtitleStyleSettings {
  return currentStyles;
}

export function useSubtitleStyles() {
  const styles = useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
  return { styles, updateStyle, resetStyles };
}
