import test from "node:test";
import assert from "node:assert/strict";
import { pickExactTitleMatches } from "../src/components/player/sourceFallback.ts";

test("matches exact title, media type, and rejects conflicting remake years", () => {
  const items = [
    { id: "41304", provider: "dramachi", title: "Suits", year: "2018", media_type: "series" },
    { id: "62853", provider: "dramachi", title: "Suits LA", year: "2025", media_type: "series" },
    { id: "2724", provider: "dramachi", title: "Suits", year: null, media_type: "series" },
    { id: "999", provider: "dramachi", title: "Suits", year: "2011", media_type: "movie" },
  ];
  const matched = pickExactTitleMatches(items, "Suits", "2011", true);
  assert.deepEqual(matched.map((i) => i.id), ["2724"]);

  const fkItems = [
    { id: "/suits-la-series-113/", provider: "fourkhdhub", title: "Suits LA", year: "2025", media_type: "series" },
    { id: "/suits-series-585/", provider: "fourkhdhub", title: "Suits", year: "2011", media_type: "series" },
  ];
  assert.deepEqual(
    pickExactTitleMatches(fkItems, "Suits", "2011", true).map((i) => i.id),
    ["/suits-series-585/"],
  );
});

test("ranks exact year match before unknown year", () => {
  const items = [
    { id: "unknown", provider: "dramachi", title: "Arrival", year: null, media_type: "movie" },
    { id: "exact", provider: "dramachi", title: "Arrival", year: "2016", media_type: "movie" },
  ];
  assert.deepEqual(
    pickExactTitleMatches(items, "Arrival", "2016", false).map((i) => i.id),
    ["exact", "unknown"],
  );
});
