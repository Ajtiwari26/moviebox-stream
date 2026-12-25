// Only count data contiguous with the playhead. A previously visited range
// further down the timeline cannot protect playback from a stall here.
export function bufferedAhead(ranges: TimeRanges, time: number): number {
  for (let i = 0; i < ranges.length; i++) {
    if (ranges.start(i) <= time + 0.05 && ranges.end(i) > time) {
      return ranges.end(i) - time;
    }
  }
  return 0;
}

// This is a ceiling on Shaka's throughput-based choice. Different thresholds
// for upgrading and recovering prevent oscillation on marginal connections.
export function nextCeiling(heights: number[], current: number, requested: number | null,
  ahead: number, stableSeconds: number) {
  const choices = heights.filter(h => !requested || h <= requested).sort((a, b) => a - b);
  const lowest = choices[0] ?? Math.min(...heights);
  if (ahead < 2 || stableSeconds < 1) return lowest;
  const limit = choices.at(-1) ?? lowest;
  if (current >= limit) return limit;
  if (ahead < 5 || stableSeconds < 2) return Math.max(lowest, current);
  return choices.find(h => h > current) ?? limit;
}

// Momentary waiting events during a seek or while plenty of buffer remains
// should not reset ABR stability and force a drop to the lowest rung.
export function shouldResetStabilityOnWaiting(seeking: boolean, ahead: number): boolean {
  return !seeking && ahead < 2;
}

// Only clear forward buffered segments when actively upgrading with enough
// headroom. Never wipe a healthy higher-quality buffer on a downgrade.
export function shouldClearBufferForSwitch(
  currentHeight: number,
  targetHeight: number,
  canUpgrade: boolean,
  ahead: number,
): boolean {
  return targetHeight > currentHeight && canUpgrade && ahead > 4;
}

// Preserve the last stable ABR ceiling across same-session seek reloads while
// keeping cold starts capped at the lowest rung for fast first-frame startup.
export function resolvedReloadCeiling(
  isSameSession: boolean,
  initialMaxHeight: number,
  preservedCeiling: number | null,
): number {
  if (
    !isSameSession ||
    !Number.isFinite(initialMaxHeight) ||
    preservedCeiling === null ||
    !Number.isFinite(preservedCeiling)
  ) {
    return initialMaxHeight;
  }
  return Math.max(initialMaxHeight, preservedCeiling);
}
