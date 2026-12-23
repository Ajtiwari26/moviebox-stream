export function formatTime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "0:00";
  const whole = Math.floor(seconds);
  const h = Math.floor(whole / 3600);
  const m = Math.floor((whole % 3600) / 60);
  const s = whole % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }
  return `${m}:${String(s).padStart(2, "0")}`;
}

export function formatBytes(bytes: number | null | undefined): string {
  if (!bytes || bytes <= 0) return "";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx++;
  }
  return `${val.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export const PROVIDERS = [
  { id: "moviebox", label: "MovieBox" },
  { id: "fourkhdhub", label: "4KHDHub" },
  { id: "dramachi", label: "Dramachi" },
  { id: "addons", label: "Addons" },
] as const;

export function normalizeProviderKey(key: string): string {
  const lower = key.trim().toLowerCase();
  if (lower === "4khdhub" || lower === "four_k_hd_hub") {
    return "fourkhdhub";
  }
  return lower;
}

export function providerLabel(key: string): string {
  const normalized = normalizeProviderKey(key);
  const found = PROVIDERS.find((p) => p.id === normalized);
  if (found) return found.label;
  if (normalized === "bdix_circleftp") return "CircleFTP";
  if (normalized === "bdix_dhakaflix") return "DhakaFlix";
  if (normalized === "local") return "Offline";
  return key.toUpperCase();
}
