// A fuzzy match for a search box over short names, such as New budget's meters: the query's
// characters in order, not necessarily together, so "gpt5in" finds `gpt-5-input`. Each word of
// the query must match one of the names given for an item, and the better the matches, the higher
// the item's score.

/**
 * Text as the search compares it: lowercase, in one form for characters Unicode spells two ways,
 * and with Greek's final sigma as any other, which lowercases apart (`ΟΣ` is `ος`, but `ΟΣΑ`
 * is `οσα`).
 */
function fold(text: string): string {
  return text.normalize("NFKC").toLowerCase().replaceAll("ς", "σ");
}

/** Where a word may start in a name: after a separator, or at a change from letters to digits. */
function isBoundary(text: string, at: number): boolean {
  if (at === 0) return true;
  const before = text[at - 1] ?? "";
  const here = text[at] ?? "";
  return /[^a-z0-9]/.test(before) || /[a-z]/.test(before) !== /[a-z]/.test(here);
}

/**
 * How well `word` matches `text`, both lowercase, or null where its characters aren't all in
 * `text` in order. Each character scores more for following the last one directly and for
 * starting a word, and a match at the very start, or of the whole text, more again. Of two that
 * match as well, the shorter text scores a little more, so `gpt-5-input` comes before
 * `gpt-5-cached-input`.
 */
function wordScore(word: string, text: string): number | null {
  const score = matchScore(word, text);
  return score === null ? null : score - text.length / 1000;
}

function matchScore(word: string, text: string): number | null {
  // The plain substring is often the best match, and the greedy walk below can miss it. Where it
  // appears more than once, the best place counts: `tokens` starts a word in `xtokens-tokens`.
  let start = -1;
  for (let at = text.indexOf(word); at !== -1; at = text.indexOf(word, at + 1)) {
    start = Math.max(start, at === 0 ? 2 : isBoundary(text, at) ? 1 : 0);
  }
  if (start !== -1) return 3 * word.length + (word.length === text.length ? 4 : 0) + start;
  let score = 0;
  let last = -2;
  let from = 0;
  for (const char of word) {
    const found = text.indexOf(char, from);
    if (found === -1) return null;
    score += 1 + (found === last + 1 ? 1 : 0) + (isBoundary(text, found) ? 1 : 0);
    last = found;
    from = found + 1;
  }
  return score;
}

/**
 * How well `query` matches an item known by `names`, such as a meter's id, vendor, and the
 * vendor's name for it: null where some word of the query matches none of them, else the sum of
 * each word's best. An empty query matches everything, scoring 0.
 */
export function fuzzyScore(query: string, names: readonly string[]): number | null {
  const lower = names.map(fold);
  let total = 0;
  for (const word of fold(query)
    .split(/\s+/)
    .filter((each) => each !== "")) {
    let best: number | null = null;
    for (const name of lower) {
      const score = wordScore(word, name);
      if (score !== null && (best === null || score > best)) best = score;
    }
    if (best === null) return null;
    total += best;
  }
  return total;
}

/**
 * The items `query` matches, the best first, those that match as well in their given order. An
 * empty query keeps them all, in order.
 */
export function fuzzyFilter<T>(
  items: readonly T[],
  query: string,
  names: (item: T) => readonly string[],
): T[] {
  return items
    .map((item, index) => ({ item, index, score: fuzzyScore(query, names(item)) }))
    .filter((each): each is { item: T; index: number; score: number } => each.score !== null)
    .sort((a, b) => b.score - a.score || a.index - b.index)
    .map((each) => each.item);
}
