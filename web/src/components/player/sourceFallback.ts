import type { CatalogCard } from "../../types/api";

export function normalizeTitleForMatch(raw: string): string {
  return raw
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, " ")
    .trim();
}

export function extractYear(raw?: string | null): number | null {
  if (!raw) return null;
  const m = raw.match(/\b(19|20)\d{2}\b/);
  return m ? Number(m[0]) : null;
}

/**
 * Returns strictly matching catalog candidates ordered by confidence:
 * exact normalized title + matching media_type, prioritizing exact year match,
 * then unknown year, rejecting entries whose release year clearly conflicts
 * (e.g. a 2018 remake when looking for the 2011 series).
 */
export function pickExactTitleMatches(
  items: CatalogCard[],
  targetTitle: string,
  targetYear: string | null | undefined,
  isSeries: boolean,
): CatalogCard[] {
  const normTarget = normalizeTitleForMatch(targetTitle);
  if (!normTarget) return [];
  const expectedType = isSeries ? "series" : "movie";
  const expectedYear = extractYear(targetYear);

  const scored: Array<{ item: CatalogCard; score: number }> = [];
  for (const item of items) {
    if (normalizeTitleForMatch(item.title) !== normTarget) continue;
    const itemType = item.media_type.toLowerCase() === "series" ? "series" : "movie";
    if (itemType !== expectedType) continue;

    const candYear = extractYear(item.year);
    if (expectedYear !== null && candYear !== null && Math.abs(candYear - expectedYear) > 1) {
      continue;
    }

    const score =
      expectedYear !== null && candYear !== null
        ? candYear === expectedYear
          ? 0
          : 1
        : candYear === null
          ? 2
          : 3;
    scored.push({ item, score });
  }

  scored.sort((a, b) => a.score - b.score);
  return scored.map((entry) => entry.item);
}
