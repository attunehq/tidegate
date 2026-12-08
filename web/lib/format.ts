import type { Alert, BudgetDefinition, BudgetUnit, Price, WindowLength } from "../../src/model.ts";
import { cost, type PriceTerms } from "../../src/prices.ts";
import type { Crowding } from "./budget-tree.ts";
import { windowName } from "./windows.ts";

const count = new Intl.NumberFormat("en-US");

/** A quantity in its meter's units. */
export function quantity(value: number | bigint): string {
  return count.format(value);
}

/**
 * Micro-dollars in dollars: to the cent, or as finely as a smaller amount needs. Split in integer
 * arithmetic, which is exact for every amount the API reports, where dividing would round.
 */
export function dollars(microdollars: number): string {
  const fraction = microdollars % 1_000_000;
  const whole = (microdollars - fraction) / 1_000_000;
  const digits = String(fraction)
    .padStart(6, "0")
    .replace(/0{1,4}$/, "");
  return `$${count.format(whole)}.${digits}`;
}

/**
 * Micro-dollars, never negative, as a person reads spend: to the cent, cut off rather than rounded so it never
 * reads as more than it is, and a nonzero amount under a cent as such rather than as nothing.
 * For spend and the limits it is read against; prices and definitions keep `dollars`, exact.
 */
export function cents(microdollars: number): string {
  if (microdollars > 0 && microdollars < 10_000) return "<$0.01";
  const all = (microdollars - (microdollars % 10_000)) / 10_000;
  const part = all % 100;
  return `$${count.format((all - part) / 100)}.${String(part).padStart(2, "0")}`;
}

const MILLION = 1_000_000;

const shortDollars = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  notation: "compact",
  maximumSignificantDigits: 3,
});

/** Micro-dollars as a chart's scale marks them: in three digits or fewer, $2.5K or $0.0025. */
export function dollarsShort(microdollars: number): string {
  return shortDollars.format(microdollars / MILLION);
}

const short = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumSignificantDigits: 3,
  roundingMode: "trunc",
});

/**
 * A quantity short enough to read at a glance: exact below a million, and from there its first
 * three digits, cut off rather than rounded, so spend never reads as more than it is. For a
 * reading beside its exact value, never for a definition or the history.
 */
export function compact(value: number | bigint): string {
  return value < MILLION ? quantity(value) : short.format(value);
}

/** A price as vendors quote one: dollars each, or for a number of units, whole millions as M. */
export function price({ microdollars, units }: Pick<Price, "microdollars" | "units">): string {
  if (units === 1) return `${dollars(microdollars)} each`;
  const per = units % MILLION === 0 ? `${quantity(units / MILLION)}M` : quantity(units);
  return `${dollars(microdollars)} per ${per}`;
}

/**
 * Formats a price's tier steps and counted meters, e.g.
 * "$5.00 per 1M at 100,001+ units of cache and input per request". Returns null if untiered.
 */
export function tiers({ tiers: set }: Pick<Price, "tiers">): string | null {
  if (set === null) return null;
  const steps = set.steps.map((step) => `${price(step)} at ${quantity(step.from)}+`);
  return `${listed(steps)} units of ${listed(set.over)} per request`;
}

/** Joins items in US English prose: "a", "a and b", "a, b, and c". */
function listed(items: readonly string[]): string {
  if (items.length < 2) return items.join("");
  if (items.length === 2) return `${items[0] ?? ""} and ${items[1] ?? ""}`;
  return `${items.slice(0, -1).join(", ")}, and ${items.at(-1) ?? ""}`;
}

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

const utcDay = new Intl.DateTimeFormat("en-US", {
  year: "numeric",
  month: "short",
  day: "numeric",
  timeZone: "UTC",
});
const utcMoment = new Intl.DateTimeFormat("en-US", {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
  timeZone: "UTC",
  timeZoneName: "short",
});
const localMoment = new Intl.DateTimeFormat("en-US", {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
});

/** A window boundary, in UTC, which month windows count in. Midnight shows as the day alone. */
export function boundary(at: number): string {
  return at % DAY === 0 ? utcDay.format(at) : utcMoment.format(at);
}

/** When a price starts: a moment in UTC, or the start of all spend. */
export function since(startsAt: number): string {
  return startsAt === 0 ? "from the start" : `from ${boundary(startsAt)}`;
}

/** When something happened, in the reader's own time zone. */
export function moment(at: number): string {
  return localMoment.format(at);
}

const localDay = new Intl.DateTimeFormat("en-US", {
  weekday: "long",
  year: "numeric",
  month: "short",
  day: "numeric",
});
const localClock = new Intl.DateTimeFormat("en-US", { hour: "numeric", minute: "2-digit" });
const localWeekday = new Intl.DateTimeFormat("en-US", { weekday: "short" });
const localMonthDay = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });

/** The day something happened, in the reader's own time zone. */
export function day(at: number): string {
  return localDay.format(at);
}

/**
 * When a budget's pace reaches its limit, as of `now`, in the reader's own time zone: `today at
 * 6:15 PM`, `tomorrow at 9:00 AM`, `Sat at 1:00 PM` within a week, then `Jan 4 at 1:00 PM`. Up to
 * the next quarter hour, since a pace is rough.
 */
export function runsOut(at: number, now: number): string {
  const quarter = 15 * MINUTE;
  const when = Math.ceil(at / quarter) * quarter;
  const time = localClock.format(when);
  const midnight = (moment: number) => {
    const date = new Date(moment);
    return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  };
  const days = Math.round((midnight(when) - midnight(now)) / DAY);
  if (days <= 0) return `today at ${time}`;
  if (days === 1) return `tomorrow at ${time}`;
  if (days < 7) return `${localWeekday.format(when)} at ${time}`;
  return `${localMonthDay.format(when)} at ${time}`;
}

/**
 * A budget's pace in words: where it leaves the window's spend at the
 * reset, to the nearest 5%, or when it runs out.
 */
export function paceWords(
  ahead: { readonly projected: number; readonly runsOutAt: number | null },
  limit: number,
  now: number,
): string {
  if (ahead.runsOutAt !== null) return `On pace to hit limit ${runsOut(ahead.runsOutAt, now)}`;
  const share = Math.min(Math.round((ahead.projected / limit) * 20) * 5, 100);
  return share >= 100 ? "On pace to hit 100% before reset" : `On pace for ~${share}% before reset`;
}

/** The time of day something happened, in the reader's own time zone. */
export function clock(at: number): string {
  return localClock.format(at);
}

const relative = new Intl.RelativeTimeFormat("en-US", { numeric: "always" });

/** How long ago something happened, as of `now`, or the moment itself once a week has passed. */
export function ago(at: number, now: number): string {
  const since = now - at;
  if (since < MINUTE) return "just now";
  if (since < HOUR) return relative.format(-Math.floor(since / MINUTE), "minute");
  if (since < DAY) return relative.format(-Math.floor(since / HOUR), "hour");
  if (since < 7 * DAY) return relative.format(-Math.floor(since / DAY), "day");
  return moment(at);
}

const UNITS = [
  { size: 7 * DAY, name: "week" },
  { size: DAY, name: "day" },
  { size: HOUR, name: "hour" },
  { size: MINUTE, name: "minute" },
  { size: SECOND, name: "second" },
  { size: 1, name: "millisecond" },
] as const;

function plural(n: number, name: string): string {
  return `${count.format(n)} ${name}s`;
}

/** How long each window lasts, in the largest unit that divides it: "Every month", "Every 3 days". */
export function windowLength(length: WindowLength): string {
  const every = (n: number, name: string) =>
    n === 1 ? `Every ${name}` : `Every ${plural(n, name)}`;
  switch (length._tag) {
    case "Months":
      return length.count % 12 === 0
        ? every(length.count / 12, "year")
        : every(length.count, "month");
    case "Duration": {
      const unit = UNITS.find(({ size }) => length.milliseconds % size === 0) ?? UNITS[5];
      return every(length.milliseconds / unit.size, unit.name);
    }
  }
}

/**
 * A budget's windows, in a few words: their name, such as "Monthly", where they have one, which
 * says when they start too; else how long each lasts and where they repeat from: a moment, in UTC,
 * or its first reservation.
 */
export function cadence(window: BudgetDefinition["window"]): string {
  const { length, anchor } = window;
  if (anchor === null) return `${windowLength(length)} from first reservation`;
  return windowName(window) ?? `${windowLength(length)} from ${boundary(anchor)}`;
}

/**
 * When a window ends and the next starts, as of `now`: how long is left within a day, the
 * boundary itself further out. Null for a window shorter than an hour, which has turned over
 * before anyone reads when it will.
 */
export function resets(window: { readonly start: number; readonly end: number }, now: number) {
  if (window.end - window.start < HOUR) return null;
  const left = window.end - now;
  if (left < MINUTE) return "resets in under a minute";
  if (left < HOUR) return `resets ${relative.format(Math.floor(left / MINUTE), "minute")}`;
  if (left < DAY) return `resets ${relative.format(Math.floor(left / HOUR), "hour")}`;
  return `resets ${boundary(window.end)}`;
}

/** What goes with a meter when it is removed: how many budgets and prices it has. */
export function meterRemoval(budgets: number, prices: number): string {
  const parts = [
    ...(budgets === 0 ? [] : [budgets === 1 ? "1 budget" : plural(budgets, "budget")]),
    ...(prices === 0 ? [] : [prices === 1 ? "1 price" : plural(prices, "price")]),
  ];
  return parts.length === 0 ? "" : `This will also remove ${parts.join(" and ")}.`;
}

/** What goes with an app when it is removed: how many budgets it has. */
export function appRemoval(budgets: number): string {
  if (budgets === 0) return "";
  return budgets === 1
    ? "This will also remove 1 budget."
    : `This will also remove ${plural(budgets, "budget")}.`;
}

/** Labels as `key=value` pairs. */
export function labels(record: Readonly<Record<string, string>>): string[] {
  return Object.entries(record).map(([key, value]) => `${key}=${value}`);
}

/**
 * Why a budget's narrower budgets, each for one app or on one value of a label, allow more
 * together than it does: in dollars for a budget in micro-dollars, and for one in units, in
 * dollars first at the meter's price now, `current`, when it has one.
 */
export function crowded(
  { each, values, together, limit }: Crowding,
  unit: BudgetUnit,
  current: PriceTerms | null,
): string {
  const amount = (units: bigint) =>
    unit === "microdollars"
      ? dollars(Number(units))
      : current === null
        ? compact(units)
        : `${dollars(Number(cost(units, current)))} (${compact(units)})`;
  const [only] = values;
  if (values.length === 1 && only !== undefined) {
    const one =
      each._tag === "App"
        ? `app ${only}`
        : each._tag === "Environment"
          ? `environment ${only}`
          : `${each.key}=${only}`;
    return `The sub-budget for ${one} allows ${amount(together)}, higher than this budget's ${amount(BigInt(limit))} limit, so this budget will always hit its limit first.`;
  }
  const kind = each._tag === "App" ? "app" : each._tag === "Environment" ? "environment" : each.key;
  return `The sub-budgets by ${kind} (${values.join(", ")}) total ${amount(together)}, exceeding this budget's ${amount(BigInt(limit))} limit, so they compete for the same cap.`;
}

/** One of a budget's alerts, as the pages name it: "80% spent", or "on pace for 100%". */
export function alert({ kind, percent }: Alert): string {
  return kind === "spent" ? `${percent}% spent` : `on pace for ${percent}%`;
}

const and = new Intl.ListFormat("en-US", { type: "conjunction" });

/** A budget's alerts in a sentence: "100% spent and on pace for 100%", or "none". */
export function alertList(alerts: readonly Alert[]): string {
  return alerts.length === 0 ? "none" : and.format(alerts.map(alert));
}
