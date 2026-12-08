// Calendar periods for spend reports. A report takes the boundaries of its periods, so the
// calendar and time zone are the caller's: the pages cut periods in the reader's own time zone,
// and the MCP server in UTC.

/** How long each period lasts: the whole range at once, or calendar days, weeks, or months. */
export type Granularity = "total" | "day" | "week" | "month";

/** Whose clock periods start by: UTC's, or the time zone this code runs in. */
export type Zone = "utc" | "local";

/**
 * The boundaries of the periods that cover `from` up to `to`: `from`, each calendar day, week, or
 * month that starts after it and before `to`, then `to`. The first and last periods may be part
 * of one. Weeks start on Monday. Undefined when there would be more than `most` periods, which
 * it stops counting at, so a long range at a short granularity costs no more than `most`.
 */
export function boundaries(
  from: number,
  to: number,
  granularity: Granularity,
  zone: Zone,
  most: number,
): number[] | undefined {
  const result = [from];
  if (granularity !== "total") {
    for (let at = nextStart(from, granularity, zone); at < to;) {
      if (result.length >= most) return undefined;
      result.push(at);
      at = nextStart(at, granularity, zone);
    }
  }
  result.push(to);
  return result;
}

/** When the first day, week, or month after the one holding `at` starts. */
function nextStart(at: number, granularity: Exclude<Granularity, "total">, zone: Zone): number {
  const date = new Date(at);
  const utc = zone === "utc";
  const year = utc ? date.getUTCFullYear() : date.getFullYear();
  const month = utc ? date.getUTCMonth() : date.getMonth();
  const day = utc ? date.getUTCDate() : date.getDate();
  // Dates past the end of a month roll over into the next, as `Date` does.
  const midnight = (days: number, months = 0) =>
    utc ? Date.UTC(year, month + months, days) : new Date(year, month + months, days).getTime();
  switch (granularity) {
    case "day":
      return midnight(day + 1);
    case "week": {
      // Days from Sunday, 0, so a Monday is 1 and the next is 7 days on.
      const weekday = utc ? date.getUTCDay() : date.getDay();
      return midnight(day + ((8 - weekday) % 7 || 7));
    }
    case "month":
      return midnight(1, 1);
  }
}
