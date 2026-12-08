import { boundaries, type Granularity } from "../../src/calendar.ts";
import { MAX_PERIODS, sameGroupBy, type SpendGroupBy, type SpendReport } from "../../src/model.ts";
import { quantity } from "./format.ts";

// How the Spend page reads a spend report: the range and periods it asks for, in the reader's
// own time zone, and the series its chart draws from the rows that come back.

/** The ranges the page offers, each ending with today, in the order it offers them. */
export const PRESET_KEYS = ["7d", "30d", "90d", "month", "last-month", "12m"] as const;
export type Preset = (typeof PRESET_KEYS)[number];

export const PRESETS: Readonly<Record<Preset, string>> = {
  "7d": "Last 7 days",
  "30d": "Last 30 days",
  "90d": "Last 90 days",
  month: "This month",
  "last-month": "Last month",
  "12m": "Last 12 months",
};

/** A range of whole local days: from the start of `from` up to the start of `to`. */
export interface Span {
  readonly from: number;
  readonly to: number;
}

/**
 * The span a preset covers as of `now`: whole days, through the end of today, so it holds still
 * all day, and the page asks for the same report until midnight.
 */
export function presetSpan(preset: Preset, now: number): Span {
  const today = new Date(now);
  const year = today.getFullYear();
  const month = today.getMonth();
  const date = today.getDate();
  const midnight = (days: number, months = 0) => new Date(year, month + months, days).getTime();
  const tomorrow = midnight(date + 1);
  switch (preset) {
    case "7d":
      return { from: midnight(date - 6), to: tomorrow };
    case "30d":
      return { from: midnight(date - 29), to: tomorrow };
    case "90d":
      return { from: midnight(date - 89), to: tomorrow };
    case "month":
      return { from: midnight(1), to: tomorrow };
    case "last-month":
      return { from: midnight(1, -1), to: midnight(1) };
    case "12m":
      return { from: midnight(1, -11), to: tomorrow };
  }
}

/** A local date as a `date` input spells it, `2026-11-20`. */
export function dateInput(at: number): string {
  const date = new Date(at);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** The span of the days from `from` through `to`, both `2026-11-20`, or undefined if it's none. */
export function customSpan(from: string, to: string): Span | undefined {
  const start = localDate(from);
  const end = localDate(to);
  if (start === undefined || end === undefined || end < start) return undefined;
  const last = new Date(end);
  return {
    from: start,
    to: new Date(last.getFullYear(), last.getMonth(), last.getDate() + 1).getTime(),
  };
}

function localDate(value: string): number | undefined {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (match === null) return undefined;
  const [year, month, day] = [Number(match[1]), Number(match[2]) - 1, Number(match[3])];
  const date = new Date(year, month, day);
  // `Date` rolls an impossible date, such as February 30, over into the next month.
  return date.getMonth() === month && date.getDate() === day ? date.getTime() : undefined;
}

/** The span the page compares a range with, and what to call it in a sentence. */
export interface Earlier {
  readonly span: Span;
  /** "the 30 days before", "the same days last month": what follows "from $1,080.00". */
  readonly name: string;
}

/**
 * The span before a range to compare it with, of the same length in local days. A month to date
 * is held against the same days of last month, cut short at its end, since against all of last
 * month it would read as a fall every month; last month, against the month before; and twelve
 * months to date, against the same days a year before, for the same reason as a month to date.
 * Every other range, a run of days, against as many days ending where it starts.
 */
export function earlier(range: Preset | "custom", span: Span): Earlier {
  const start = new Date(span.from);
  const [year, month, date] = [start.getFullYear(), start.getMonth(), start.getDate()];
  // Dates past the end of a month roll over into the next, as `Date` does.
  const midnight = (y: number, m: number, d: number) => new Date(y, m, d).getTime();
  switch (range) {
    case "month": {
      const from = midnight(year, month - 1, 1);
      const to = Math.min(midnight(year, month - 1, 1 + days(span)), span.from);
      return {
        span: { from, to },
        name: to === span.from ? "last month" : "the same days last month",
      };
    }
    case "last-month":
      return {
        span: { from: midnight(year, month - 1, 1), to: span.from },
        name: "the prior month",
      };
    case "12m": {
      // Through the same last day a year before, the next midnight after it: February 29 a year
      // before a February 28 isn't one of the same days, and a February 29 is February 28.
      const last = new Date(span.to);
      last.setDate(last.getDate() - 1);
      const lastMonth = last.getMonth();
      const length = new Date(last.getFullYear() - 1, lastMonth + 1, 0).getDate();
      return {
        span: {
          from: midnight(year - 1, month, date),
          to: midnight(last.getFullYear() - 1, lastMonth, Math.min(last.getDate(), length) + 1),
        },
        name: "the prior year",
      };
    }
    case "7d":
    case "30d":
    case "90d":
    case "custom": {
      const count = days(span);
      return {
        span: { from: midnight(year, month, date - count), to: span.from },
        name: count === 1 ? "the prior day" : `the prior ${quantity(count)} days`,
      };
    }
  }
}

/**
 * How many local days a span of whole ones holds. Their calendar dates, counted on UTC's clock,
 * which has no daylight saving time, so a day of 23 or 25 hours counts as one.
 */
function days(span: Span): number {
  const utc = (at: number) => {
    const date = new Date(at);
    return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
  };
  return Math.round((utc(span.to) - utc(span.from)) / 86_400_000);
}

/**
 * The line under a total that holds it against an earlier one, both in the page's measure, as
 * `amount` writes it: "↑ 15% from $1,080.00 the 30 days before". `unpricedBefore` says the
 * earlier span had units with no price but no dollars, which isn't nothing spent.
 */
export function comparison(
  now: number,
  before: number,
  earlierName: string,
  amount: (value: number) => string,
  unpricedBefore = false,
): string {
  const prep = earlierName === "last month" ? "" : "in ";
  if (before === 0) {
    return unpricedBefore
      ? `No priced spend ${prep}${earlierName}`
      : `No spend ${prep}${earlierName}`;
  }
  if (now === before) return `Unchanged from ${amount(before)} ${prep}${earlierName}`;
  // Cut off rather than rounded, as the page's amounts are, so a change never reads as more than
  // it is, nor a fall to a little as a fall to nothing.
  const change = percentChange(now, before);
  const percent = change === 0 ? "less than 1%" : `${quantity(change)}%`;
  return `${now > before ? "↑" : "↓"} ${percent} from ${amount(before)} ${prep}${earlierName}`;
}

/**
 * How much `now` differs from `before`, in whole percent, cut off. In integers where both are,
 * which every amount the API reports is, so 100 to 129 is 29%, never the 28.999… floating point
 * would make it.
 */
function percentChange(now: number, before: number): number {
  const difference = Math.abs(now - before);
  if (Number.isSafeInteger(difference) && Number.isSafeInteger(before)) {
    return Number((BigInt(difference) * 100n) / BigInt(before));
  }
  return Math.trunc((difference / before) * 100);
}

/**
 * Why there's no comparison when the earlier span reaches back before `keptSince`, where its
 * spend was deleted: against what's left, the total would look like more than it was.
 */
export function notKept(earlierName: string, span: Span, keptSince: number): string {
  return keptSince >= span.to
    ? `No comparison — spend history doesn't cover ${earlierName}.`
    : `No comparison — spend history doesn't cover all of ${earlierName}.`;
}

/** Whether an organization that keeps spend from `keptSince` on still has all of a span's. */
export function kept(span: Span, keptSince: number | null): boolean {
  return keptSince === null || keptSince <= span.from;
}

/** The periods a span is cut into, as the page offers them. */
export type Period = Exclude<Granularity, "total">;

export const PERIOD_KEYS = ["day", "week", "month"] as const satisfies readonly Period[];

export const PERIODS: Readonly<Record<Period, string>> = {
  day: "Day",
  week: "Week",
  month: "Month",
};

/** The boundaries of a span's periods in the local time zone, or undefined if too many. */
export function cut(span: Span, period: Period): number[] | undefined {
  return boundaries(span.from, span.to, period, "local", MAX_PERIODS);
}

/** The periods a span reads best in: days for up to about three months, then months. */
export function naturalPeriod(span: Span): Period {
  const days = (cut(span, "day")?.length ?? Infinity) - 1;
  return days <= 92 ? "day" : "month";
}

/**
 * The most facets the page groups by at once. The API takes more, but past two the chart's five
 * colors cover a sliver of the spend; a reader breaks a row down further instead, which filters to
 * it and groups by the next facet.
 */
export const PAGE_FACETS = 2;

/**
 * The page's spelling of what it groups by, in its address: `none`, `app`, `environment`,
 * `label:member`, or two of them, `app,label:member`. A label key never holds a comma.
 */
export function groupParam(groupBy: readonly SpendGroupBy[]): string {
  if (groupBy.length === 0) return "none";
  return groupBy.map(facetParam).join(",");
}

/** One facet's spelling in a `groupParam`. */
export function facetParam(facet: SpendGroupBy): string {
  return facet._tag === "Label" ? `label:${facet.key}` : facet._tag.toLowerCase();
}

/** What a `groupParam` spells, or undefined for something it never spells. */
export function parseGroup(param: string): readonly SpendGroupBy[] | undefined {
  if (param === "none") return [];
  const groupBy = param.split(",").map(parseFacet);
  const valid = groupBy.filter((facet) => facet !== undefined);
  const distinct = valid.every(
    (facet, index) => valid.findIndex((each) => sameGroupBy(each, facet)) === index,
  );
  return valid.length === groupBy.length && valid.length <= PAGE_FACETS && distinct
    ? valid
    : undefined;
}

/** What a `facetParam` spells, or undefined for something it never spells. */
export function parseFacet(param: string): SpendGroupBy | undefined {
  switch (param) {
    case "app":
      return { _tag: "App" };
    case "environment":
      return { _tag: "Environment" };
    case "vendor":
      return { _tag: "Vendor" };
    case "meter":
      return { _tag: "Meter" };
  }
  const key = /^label:([A-Za-z0-9._:-]{1,64})$/.exec(param)?.[1];
  return key === undefined ? undefined : { _tag: "Label", key };
}

/** A group: its value of each facet the report groups by, as a report's rows hold it. */
export type Group = ReadonlyArray<string | null>;

/** A group's name for a reader: its values, or what their absence means, between dots. */
export function groupName(groupBy: readonly SpendGroupBy[], group: Group): string {
  if (groupBy.length === 0) return "All spend";
  return groupBy.map((facet, index) => valueName(facet, group[index] ?? null)).join(" · ");
}

/** One facet's value's name for a reader: itself, or what its absence means. */
export function valueName(facet: SpendGroupBy, value: string | null): string {
  if (value !== null) return value;
  switch (facet._tag) {
    case "App":
      return "No app";
    case "Label":
      return `No ${facet.key}`;
    // Every reservation has an environment, every charge a meter, and every meter a vendor.
    case "Environment":
    case "Vendor":
    case "Meter":
      return "None";
  }
}

/** What the chart counts: dollars, which add up across meters, or one meter's units. */
export type Measure = "dollars" | "units";

/** The measures a report can be read in: units only where all of it is on one meter. */
export function measures(report: SpendReport): readonly Measure[] {
  const meters = new Set(report.rows.map((row) => row.meter));
  return meters.size === 1 ? ["dollars", "units"] : ["dollars"];
}

/**
 * The measure a report reads in when the reader hasn't chosen one: dollars, unless none of it has
 * a price and it's all on one meter, whose units then say what the dollars can't.
 */
export function naturalMeasure(report: SpendReport): Measure {
  const priced = report.rows.some(hasPrice);
  const unpriced = report.rows.some((row) => row.unpriced > 0);
  return !priced && unpriced && measures(report).includes("units") ? "units" : "dollars";
}

/**
 * Whether a row has units that had a price, though they may come to less than a micro-dollar:
 * they're priced, not unpriced, whatever their dollars.
 */
export function hasPrice(row: SpendReport["rows"][number]): boolean {
  return row.quantity > row.unpriced;
}

/** Units reserved while their meter had no price, which dollars leave out, by meter. */
export type Unpriced = ReadonlyArray<{ readonly meter: string; readonly quantity: number }>;

/** How many groups the chart colors apart; the rest share one series, "Other". */
export const SERIES = 5;

export interface Series {
  /** Its group, or null for "Other". */
  readonly key: Group | null;
  /** What tells it apart from the others, for keys and lookups. */
  readonly id: string;
  /** Its color, 0 to `SERIES - 1`, or null for "Other". */
  readonly slot: number | null;
  /** Its spend in each period. */
  readonly values: readonly number[];
  readonly total: number;
  /** Its units with no price, by meter, which its dollars leave out. */
  readonly unpriced: Unpriced;
}

export interface Chart {
  /**
   * Every group, the most spent first, with no color of their own past the first `SERIES`. In
   * dollars, the groups with only units that had no price come last, with no color: the chart
   * has nothing of theirs to draw, but the table still lists them.
   */
  readonly groups: readonly Series[];
  /** What the chart draws, from the baseline up: each colored group by its color, then Other. */
  readonly series: readonly Series[];
  /** Every group's spend in each period, added up. */
  readonly totals: readonly number[];
  /** By meter, the units the dollars leave out, reserved while the meter had no price. */
  readonly unpriced: Unpriced;
  /** Whether any of it had a price, though its dollars may round to nothing. */
  readonly priced: boolean;
}

/** A report's rows as the chart draws them, in `measure`, over its `periods` periods. */
export function chart(report: SpendReport, periods: number, measure: Measure): Chart {
  const byGroup = new Map<
    string,
    { key: Group; values: number[]; unpriced: Map<string, number> }
  >();
  const unpriced = new Map<string, number>();
  for (const row of report.rows) {
    const id = JSON.stringify(row.group);
    const group = byGroup.get(id) ?? {
      key: row.group,
      values: Array.from({ length: periods }, () => 0),
      unpriced: new Map<string, number>(),
    };
    group.values[row.period] =
      (group.values[row.period] ?? 0) + (measure === "dollars" ? row.microdollars : row.quantity);
    byGroup.set(id, group);
    if (row.unpriced > 0) {
      unpriced.set(row.meter, (unpriced.get(row.meter) ?? 0) + row.unpriced);
      group.unpriced.set(row.meter, (group.unpriced.get(row.meter) ?? 0) + row.unpriced);
    }
  }
  const ranked = [...byGroup.entries()]
    .map(([id, group]) => ({
      key: group.key,
      id,
      values: group.values,
      total: group.values.reduce((sum, value) => sum + value, 0),
      // Units count every unit, priced or not, so they leave nothing out.
      unpriced: measure === "dollars" ? byMeter(group.unpriced) : [],
    }))
    .filter((group) => group.total > 0 || group.unpriced.length > 0)
    .sort((a, b) => b.total - a.total || orderGroups(a.key, b.key));
  // Only what the chart draws has a color, or counts in Other.
  const drawn = ranked.filter((group) => group.total > 0);
  // The colored groups take the palette's colors in their names' order, which keeps each one's
  // color while the same groups lead, whichever spent most, and stack in the palette's order,
  // whose neighbors are the pairs it was checked for telling apart.
  const leading = drawn
    .slice(0, SERIES)
    .sort((a, b) => orderGroups(a.key, b.key))
    .map((group) => group.id);
  const groups = ranked.map((group) => {
    const slot = leading.indexOf(group.id);
    return { ...group, slot: slot === -1 ? null : slot };
  });
  const colored = groups.filter((group) => group.slot !== null);
  const rest = groups.filter((group) => group.slot === null && group.total > 0);
  const other: Series[] =
    rest.length === 0
      ? []
      : [
          {
            key: null,
            id: "other",
            slot: null,
            values: Array.from({ length: periods }, (_, period) =>
              rest.reduce((sum, group) => sum + (group.values[period] ?? 0), 0),
            ),
            total: rest.reduce((sum, group) => sum + group.total, 0),
            unpriced: mergeUnpriced(rest),
          },
        ];
  return {
    groups,
    series: [...colored.sort((a, b) => (a.slot ?? 0) - (b.slot ?? 0)), ...other],
    totals: Array.from({ length: periods }, (_, period) =>
      groups.reduce((sum, group) => sum + (group.values[period] ?? 0), 0),
    ),
    unpriced: byMeter(unpriced),
    priced: report.rows.some(hasPrice),
  };
}

/** Units by meter, in the meters' order. */
function byMeter(units: ReadonlyMap<string, number>): Unpriced {
  return [...units.entries()]
    .sort(([a], [b]) => order(a, b))
    .map(([meter, quantity]) => ({ meter, quantity }));
}

/** Several groups' units with no price, added up by meter. */
export function mergeUnpriced(groups: ReadonlyArray<{ readonly unpriced: Unpriced }>): Unpriced {
  const units = new Map<string, number>();
  for (const group of groups) {
    for (const { meter, quantity } of group.unpriced) {
      units.set(meter, (units.get(meter) ?? 0) + quantity);
    }
  }
  return byMeter(units);
}

/** A tick for the top of a chart's scale: the first of 1, 2, 2.5, 5, and 10 times a power of ten at or past `value`. */
export function niceCeiling(value: number): number {
  if (value <= 0) return 1;
  const power = 10 ** Math.floor(Math.log10(value));
  const step = [1, 2, 2.5, 5, 10].find((each) => each * power >= value) ?? 10;
  return step * power;
}

/**
 * The groups under each value of the first facet grouped by, the most spent first, for a table
 * that nests the second facet under the first.
 */
export interface Branch {
  readonly value: string | null;
  readonly total: number;
  /** Its groups' units with no price, by meter. */
  readonly unpriced: Unpriced;
  /** Its groups, the most spent first. */
  readonly groups: readonly Series[];
}

export function branches(groups: readonly Series[]): Branch[] {
  const byValue = new Map<string | null, Series[]>();
  for (const group of groups) {
    const value = group.key?.[0] ?? null;
    byValue.set(value, [...(byValue.get(value) ?? []), group]);
  }
  return [...byValue.entries()]
    .map(([value, each]) => ({
      value,
      total: each.reduce((sum, group) => sum + group.total, 0),
      unpriced: mergeUnpriced(each),
      groups: each,
    }))
    .sort((a, b) => b.total - a.total || order(a.value, b.value));
}

/** By their first values, then their next, and so on. */
function orderGroups(a: Group, b: Group): number {
  for (let index = 0; index < Math.max(a.length, b.length); index += 1) {
    const result = order(a[index] ?? null, b[index] ?? null);
    if (result !== 0) return result;
  }
  return 0;
}

/** Null first, then by value. */
function order(a: string | null, b: string | null): number {
  if (a === b) return 0;
  if (a === null) return -1;
  if (b === null) return 1;
  return a < b ? -1 : 1;
}
