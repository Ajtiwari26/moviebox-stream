import test from "node:test";
import assert from "node:assert/strict";
import {
  getAudioTrackCompositeKey,
  isDuplicateSubtitleTrack,
  resolveShakaAudioTrack,
} from "../src/components/player/trackUtils.ts";

test("isDuplicateSubtitleTrack avoids false substring collisions", () => {
  const existing = [{ name: "Indonesian" }, { name: "French" }, { name: "Hindi" }];
  assert.equal(isDuplicateSubtitleTrack(existing, { language: "es", label: "Spanish" }), false);
  assert.equal(isDuplicateSubtitleTrack(existing, { language: "en", label: "English" }), false);
  assert.equal(isDuplicateSubtitleTrack(existing, { language: "in", label: "Indonesian" }), true);
  assert.equal(isDuplicateSubtitleTrack(existing, { language: "id", label: "" }), true);
  assert.equal(isDuplicateSubtitleTrack(existing, { language: "hi", label: "Hindi" }), true);
  assert.equal(isDuplicateSubtitleTrack([{ name: "English (in Latin)" }], { language: "in", label: "" }), false);
});

test("isDuplicateSubtitleTrack matches aliases and keeps SDH/Forced variants distinct", () => {
  assert.equal(
    isDuplicateSubtitleTrack([{ name: "English" }], { language: "eng", label: "" }),
    true,
  );
  assert.equal(
    isDuplicateSubtitleTrack([{ name: "English" }], { language: "en", label: "English Forced" }),
    false,
  );
  assert.equal(
    isDuplicateSubtitleTrack([{ name: "English SDH" }], { language: "en", label: "English Forced" }),
    false,
  );
  assert.equal(
    isDuplicateSubtitleTrack([{ name: "English SDH" }], { language: "en", label: "English CC" }),
    true,
  );
});

test("resolveShakaAudioTrack matches composite key even when tracks reorder", () => {
  const en = { language: "en", label: "English", roles: ["main"], channelsCount: 2, active: true };
  const hi = { language: "hi", label: "Hindi", roles: ["dub"], channelsCount: 6, active: false };
  const reordered = [hi, en];

  const hiKey = getAudioTrackCompositeKey(hi);
  assert.equal(resolveShakaAudioTrack(reordered, { trackKey: hiKey, trackIndex: 1 }), hi);

  const enKey = getAudioTrackCompositeKey(en);
  assert.equal(resolveShakaAudioTrack(reordered, { trackKey: enKey, trackIndex: 0 }), en);

  assert.equal(resolveShakaAudioTrack(reordered, { trackIndex: 0 }), hi);
  assert.equal(resolveShakaAudioTrack(reordered, { id: "shaka-1-en" }), en);
  assert.equal(resolveShakaAudioTrack([], { trackIndex: 0 }), undefined);
});
