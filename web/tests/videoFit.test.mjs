import test from "node:test";
import assert from "node:assert/strict";
import {
  computeVideoScale,
  detectFrameMargins,
  nextVideoFitMode,
} from "../src/components/player/videoFit.ts";

function makeFrame(w, h, fillRgb, margins = { top: 0, bottom: 0, left: 0, right: 0 }) {
  const buf = new Uint8Array(w * h * 4);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const i = (y * w + x) * 4;
      const inBar =
        y < margins.top ||
        y >= h - margins.bottom ||
        x < margins.left ||
        x >= w - margins.right;
      const rgb = inBar ? [0, 0, 0] : fillRgb;
      buf[i] = rgb[0];
      buf[i + 1] = rgb[1];
      buf[i + 2] = rgb[2];
      buf[i + 3] = 255;
    }
  }
  return buf;
}

test("detects symmetric baked-in letterbox bars and ignores dark scenes", () => {
  const letterboxed = makeFrame(160, 90, [110, 100, 90], {
    top: 11,
    bottom: 11,
    left: 0,
    right: 0,
  });
  const m = detectFrameMargins(letterboxed, 160, 90);
  assert.ok(m);
  assert.ok(Math.abs(m.top - 11 / 90) < 0.01);
  assert.ok(Math.abs(m.bottom - 11 / 90) < 0.01);
  assert.equal(m.left, 0);
  assert.equal(m.right, 0);

  const darkScene = makeFrame(160, 90, [10, 10, 10]);
  assert.equal(detectFrameMargins(darkScene, 160, 90), null);
});

test("computes Smart Fit without cropping real pixels and Fill edge-to-edge on 20:9 phone", () => {
  // 1600x720 (20:9) phone playing 1280x720 (16:9) video with baked-in 2.34:1 bars (86px top & bottom).
  const margins = { top: 86 / 720, bottom: 86 / 720, left: 0, right: 0, meanLuma: 90 };

  assert.equal(computeVideoScale(1600, 720, 1280, 720, margins, "fit"), 1);

  const smartScale = computeVideoScale(1600, 720, 1280, 720, margins, "auto");
  assert.ok(Math.abs(smartScale - 1.25) < 0.005, `expected ~1.25, got ${smartScale}`);

  const fillScale = computeVideoScale(1600, 720, 1280, 720, margins, "fill");
  assert.ok(Math.abs(fillScale - 720 / 548) < 0.005, `expected ~1.314, got ${fillScale}`);

  // Standard 16:9 video with no bars stays 1.0 in Smart mode and covers in Fill mode.
  assert.equal(computeVideoScale(1600, 720, 1280, 720, null, "auto"), 1);
  assert.ok(Math.abs(computeVideoScale(1600, 720, 1280, 720, null, "fill") - 1.25) < 0.005);

  assert.equal(nextVideoFitMode("auto"), "fill");
  assert.equal(nextVideoFitMode("fill"), "fit");
  assert.equal(nextVideoFitMode("fit"), "auto");
});
