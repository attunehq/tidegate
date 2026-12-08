import type { Window, WindowLength } from "./model.ts";

/**
 * The window that holds `at`, of the windows that repeat back to back in both directions from
 * `anchor`. Month windows count whole months from the anchor in UTC and clamp to each month's
 * last day, so a January 31 anchor starts windows on February 28 (or 29), then March 31.
 */
export function windowAt(length: WindowLength, anchor: number, at: number): Window {
  switch (length._tag) {
    case "Duration": {
      const start = anchor + Math.floor((at - anchor) / length.milliseconds) * length.milliseconds;
      return { start, end: start + length.milliseconds };
    }
    case "Months": {
      const from = new Date(anchor);
      const to = new Date(at);
      const months =
        (to.getUTCFullYear() - from.getUTCFullYear()) * 12 +
        (to.getUTCMonth() - from.getUTCMonth());
      // The window starting in `at`'s month, or the closest one before it. It may start later
      // in that month than `at` does, and then the window before holds `at`.
      let index = Math.floor(months / length.count);
      if (monthsAfter(anchor, index * length.count) > at) index -= 1;
      return {
        start: monthsAfter(anchor, index * length.count),
        end: monthsAfter(anchor, (index + 1) * length.count),
      };
    }
  }
}

/**
 * Whether windows of `length` repeating from `a` are the very windows that repeat from `b`: for
 * a duration, when the anchors lie a whole number of windows apart; for months, when they also
 * share a day of the month and a time of day, since each window starts on its anchor's day,
 * clamped. Anchors on other days never agree: the later day starts a window of its own anchor's
 * that the other clamps or doesn't reach.
 */
export function sameWindows(length: WindowLength, a: number, b: number): boolean {
  switch (length._tag) {
    case "Duration":
      return (a - b) % length.milliseconds === 0;
    case "Months": {
      const x = new Date(a);
      const y = new Date(b);
      const months =
        (x.getUTCFullYear() - y.getUTCFullYear()) * 12 + (x.getUTCMonth() - y.getUTCMonth());
      return (
        months % length.count === 0 &&
        x.getUTCDate() === y.getUTCDate() &&
        x.getUTCHours() === y.getUTCHours() &&
        x.getUTCMinutes() === y.getUTCMinutes() &&
        x.getUTCSeconds() === y.getUTCSeconds() &&
        x.getUTCMilliseconds() === y.getUTCMilliseconds()
      );
    }
  }
}

/** `months` calendar months after `anchor` in UTC, clamped to the last day of the month. */
function monthsAfter(anchor: number, months: number): number {
  const from = new Date(anchor);
  const year = from.getUTCFullYear();
  const month = from.getUTCMonth() + months;
  const lastDay = new Date(Date.UTC(year, month + 1, 0)).getUTCDate();
  return Date.UTC(
    year,
    month,
    Math.min(from.getUTCDate(), lastDay),
    from.getUTCHours(),
    from.getUTCMinutes(),
    from.getUTCSeconds(),
    from.getUTCMilliseconds(),
  );
}
