import test from "node:test";
import assert from "node:assert/strict";
import {
  bufferedAhead,
  nextCeiling,
  resolvedReloadCeiling,
  shouldClearBufferForSwitch,
  shouldResetStabilityOnWaiting,
} from "../src/components/player/playbackPolicy.ts";

test("only contiguous buffered seconds count", () => {
  const ranges = {length: 2, start: i => [0, 60][i], end: i => [5, 100][i]};
  assert.equal(bufferedAhead(ranges, 4), 1);
  assert.equal(bufferedAhead(ranges, 50), 0);
  assert.equal(bufferedAhead(ranges, 70), 30);
});

test("starts low, steps up, and respects the selected ceiling after a stall", () => {
  const heights = [1080, 360, 720, 480];
  const step = (current, ahead, stable) => nextCeiling(heights, current, 720, ahead, stable);
  assert.equal(step(1080, 10, 0), 360);
  assert.equal(step(360, 4, 3), 360);
  assert.equal(step(360, 6, 2), 480);
  assert.equal(step(480, 6, 3), 720);
  assert.equal(step(720, 20, 12), 720);
  assert.equal(step(720, 3, 15), 720);
  assert.equal(step(720, 1, 16), 360);
  assert.equal(step(360, 6, 1), 360);
  assert.equal(step(360, 8, 2), 480);
  assert.equal(nextCeiling(heights, 720, null, 10, 10), 1080);
});

test("ramps above 720p up to 1080p and 2160p", () => {
  const heights = [2160, 1080, 720, 360];
  assert.equal(nextCeiling(heights, 360, null, 10, 3), 720);
  assert.equal(nextCeiling(heights, 720, null, 10, 3), 1080);
  assert.equal(nextCeiling(heights, 1080, null, 10, 3), 2160);
  assert.equal(nextCeiling(heights, 2160, 1080, 10, 3), 1080);
  assert.equal(nextCeiling(heights, 2160, 1080, 1, 3), 360);
  assert.equal(nextCeiling([2160], 360, 720, 10, 3), 2160);
});

test("waiting during a seek or healthy buffer keeps ABR stability", () => {
  assert.equal(shouldResetStabilityOnWaiting(true, 0), false);
  assert.equal(shouldResetStabilityOnWaiting(true, 40), false);
  assert.equal(shouldResetStabilityOnWaiting(false, 2), false);
  assert.equal(shouldResetStabilityOnWaiting(false, 50), false);
  assert.equal(shouldResetStabilityOnWaiting(false, 1.5), true);
  assert.equal(shouldResetStabilityOnWaiting(false, 0), true);
});

test("only clears forward buffer on upgrades with headroom, never on downgrades", () => {
  assert.equal(shouldClearBufferForSwitch(1080, 360, true, 50), false);
  assert.equal(shouldClearBufferForSwitch(1080, 360, false, 50), false);
  assert.equal(shouldClearBufferForSwitch(360, 1080, false, 50), false);
  assert.equal(shouldClearBufferForSwitch(360, 1080, true, 3), false);
  assert.equal(shouldClearBufferForSwitch(360, 1080, true, 5), true);
});

test("preserves stable ABR ceiling on same-session reloads while keeping cold starts low", () => {
  assert.equal(resolvedReloadCeiling(false, 360, 1080), 360);
  assert.equal(resolvedReloadCeiling(true, 360, null), 360);
  assert.equal(resolvedReloadCeiling(true, 360, 1080), 1080);
  assert.equal(resolvedReloadCeiling(true, 720, 360), 720);
  assert.equal(resolvedReloadCeiling(true, Infinity, 1080), Infinity);
});
