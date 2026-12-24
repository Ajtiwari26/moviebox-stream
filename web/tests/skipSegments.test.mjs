import test from "node:test";
import assert from "node:assert/strict";
import {
  activeSkipSegment,
  detectSubtitleSkipSegments,
  mergeSkipSegments,
} from "../src/components/player/skipSegments.ts";

test("detects opening theme gap after a cold open while ignoring music cues", () => {
  const cues = [
    { startSecs: 5, endSecs: 8, text: "Hello there." },
    { startSecs: 30, endSecs: 34, text: "We need to talk." },
    { startSecs: 40, endSecs: 48, text: "♪ [opening theme music] ♪" },
    { startSecs: 112, endSecs: 116, text: "Three days later." },
    { startSecs: 1800, endSecs: 1803, text: "Goodbye." },
  ];
  const segs = detectSubtitleSkipSegments(cues, 1890, true);
  assert.equal(segs.length, 2);
  assert.equal(segs[0].kind, "intro");
  assert.ok(segs[0].start_secs > 34 && segs[0].end_secs < 112);
  assert.equal(segs[1].kind, "outro");
  assert.equal(activeSkipSegment(segs, 60)?.kind, "intro");
  assert.equal(activeSkipSegment(segs, 200), null);
});

test("Stage 1 IntroDB and Chapters override Stage 2 subtitle gap heuristic", () => {
  const stage1 = [{ kind: "intro", start_secs: 45, end_secs: 132, source: "introdb" }];
  const stage2 = [
    { kind: "intro", start_secs: 34, end_secs: 111, source: "subtitle_gap" },
    { kind: "outro", start_secs: 1801, end_secs: 1890, source: "subtitle_gap" },
  ];
  const merged = mergeSkipSegments(stage1, stage2);
  assert.equal(merged.length, 2);
  assert.equal(merged[0].source, "introdb");
  assert.equal(merged[0].end_secs, 132);
  assert.equal(merged[1].source, "subtitle_gap");
});
