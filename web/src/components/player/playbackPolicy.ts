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
