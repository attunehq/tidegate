import {
  type Alert,
  type AlertSet,
  SHORTEST_ALERTED_WINDOW_MS,
  type WindowLength,
} from "./model.ts";

// Budget alerts' rules as the pages need them, kept to the server's own
// (`crates/domain/src/rules/alerts.rs`): which budgets may have alerts, how a set of them is
// ordered, and how far through its window a budget is, which a pace alert watches against.

/**
 * Whether a budget whose windows are `length` long may have alerts: a window of calendar months,
 * or one of a day or longer. A shorter window resets before anyone reads a mail about it.
 */
export function allowsAlerts(length: WindowLength): boolean {
  return length._tag === "Months" || length.milliseconds >= SHORTEST_ALERTED_WINDOW_MS;
}

/** Spent before pace, each by percent, as the server keeps a budget's alerts. */
export function byKindThenPercent(a: Alert, b: Alert): number {
  if (a.kind !== b.kind) return a.kind === "spent" ? -1 : 1;
  return a.percent - b.percent;
}

/**
 * `alerts` as the set the server keeps: each once, spent before pace, each by percent. The server
 * refuses a list that repeats one, so a form drops the repeat rather than send it.
 */
export function alertSet(alerts: readonly Alert[]): AlertSet {
  const sorted = alerts.toSorted(byKindThenPercent);
  return sorted.filter((alert, index) => {
    const before = sorted[index - 1];
    return before === undefined || byKindThenPercent(before, alert) !== 0;
  });
}

/**
 * How far `now` is through `window`, as a share from 0 to 1, for a budget's pace on its gauge:
 * spend over this share of its limit is on pace to pass the limit before the window ends, which
 * is what a pace alert at 100% watches for. Null before a tenth of the window has passed,
 * as the server's pace alerts wait too (`check` in `crates/domain/src/rules/alerts.rs`): earlier,
 * a burst in the window's first minutes would sit far past the mark.
 */
export function windowElapsed(
  window: { readonly start: number; readonly end: number },
  now: number,
): number | null {
  const length = window.end - window.start;
  const elapsed = Math.min(now, window.end) - window.start;
  if (length <= 0 || elapsed <= 0 || elapsed * 10 < length) return null;
  return elapsed / length;
}
