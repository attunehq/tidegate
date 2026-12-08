import { Result, Schema } from "effect";
import {
  BudgetName,
  type BudgetState,
  type BudgetUnit,
  Labels,
  type MeterDefinition,
  NewBudgetFields,
  type WindowLength,
} from "../../src/model.ts";
import type { PriceTerms } from "../../src/prices.ts";
import { decodeForm, Invalid, microdollars, number, text } from "./form.ts";
import { dollars, quantity } from "./format.ts";
import { DAY, HOUR, isPreset, presetOf, presetWindow, WEEK, type WindowPreset } from "./windows.ts";

// The New budget and Change limit forms (`components/new-budget.tsx`, `app/budgets.tsx`), read
// into what the API takes.

/**
 * What a custom window counts in: hours, days, and weeks last a fixed time; months and years are
 * calendar months in UTC, a year twelve of them.
 */
export const CUSTOM_UNITS = ["hours", "days", "weeks", "months", "years"] as const;
export type CustomUnit = (typeof CUSTOM_UNITS)[number];

const DURATIONS = { hours: HOUR, days: DAY, weeks: WEEK } as const;

/** The window choices: a preset, or a custom length and start. */
export type WindowChoice = WindowPreset | "custom";

/** The window length a custom window names: a number of calendar months, or a fixed duration. */
function customLength(count: number | undefined, unit: string): object {
  switch (unit) {
    case "hours":
    case "days":
    case "weeks":
      // A fraction of an hour, from a budget duplicated with a shorter window, is whole milliseconds.
      return {
        _tag: "Duration",
        milliseconds: count === undefined ? undefined : Math.round(count * DURATIONS[unit]),
      };
    case "years":
      return { _tag: "Months", count: count === undefined ? undefined : count * 12 };
    default:
      return { _tag: "Months", count };
  }
}

/** Where a custom window's start is read: in UTC, or in the browser's own time zone. */
export type Zone = "utc" | "local";

/**
 * A moment as a `datetime-local` field shows it, in UTC or the browser's time zone: to the minute,
 * or to the second or millisecond where it has them.
 */
export function anchorText(at: number, zone: Zone): string {
  // A local time is the UTC time shifted by the zone's offset at that moment.
  const shifted = zone === "utc" ? at : at - new Date(at).getTimezoneOffset() * 60_000;
  return new Date(shifted)
    .toISOString()
    .slice(0, 23)
    .replace(/\.000$/, "")
    .replace(/:00$/, "");
}

/**
 * The moment a `datetime-local` field's text names, read in UTC or in the browser's time zone, or
 * undefined if it is empty. Text that names no moment reads as NaN, for the schema to refuse.
 */
export function anchorAt(text: string, zone: Zone): number | undefined {
  if (text === "") return undefined;
  // Without an offset, a date and time is read in the browser's time zone.
  return Date.parse(zone === "utc" ? `${text}Z` : text);
}

/**
 * The moment a custom window's start names, as `anchorAt` reads it, but NaN for a local time the
 * browser's time zone skips, such as 02:30 on the night its clocks go forward, which `Date.parse`
 * would move on an hour without saying. A local time that comes twice, as clocks go back, reads as
 * the first.
 */
export function readAnchor(text: string, zone: Zone): number | undefined {
  const at = anchorAt(text, zone);
  if (at === undefined || Number.isNaN(at) || zone === "utc") return at;
  const written = anchorAt(text, "utc");
  return written !== undefined && anchorText(at, "local") === anchorText(written, "utc")
    ? at
    : Number.NaN;
}

/**
 * Labels as the form writes them: `key=value` pairs, separated by commas, with a comma or a
 * backslash in a value written after a backslash, so every label the API takes can be written.
 */
export function labelText(record: Readonly<Record<string, string>>): string {
  return Object.entries(record)
    .map(([key, value]) => `${key}=${value.replaceAll("\\", "\\\\").replaceAll(",", "\\,")}`)
    .join(", ");
}

/**
 * Text split at each comma that no backslash comes before, `\,` read as a comma and `\\` as one
 * backslash. Any other backslash is itself, so `C:\temp` typed by hand stays as it is.
 */
function splitPairs(value: string): string[] {
  const parts: string[] = [];
  let part = "";
  for (let index = 0; index < value.length; index += 1) {
    const char = value[index];
    const next = value[index + 1];
    if (char === "\\" && (next === "," || next === "\\")) {
      index += 1;
      part += next;
    } else if (char === ",") {
      parts.push(part);
      part = "";
    } else {
      part += char;
    }
  }
  parts.push(part);
  return parts;
}

/**
 * Whether the form's text can hold every one of these labels as it is: it trims what's around a
 * value and holds one line, so a value with spaces around it, or a line break, can't be written.
 */
export function writable(record: Readonly<Record<string, string>>): boolean {
  return Object.values(record).every(
    (value) => value.trim() === value && value !== "" && !/[\r\n]/.test(value),
  );
}

/**
 * Labels from what the form wrote (`labelText`). `Object.fromEntries` makes each key its own
 * property: assigning `record["__proto__"]` would set the record's prototype instead, losing that
 * label.
 */
function labelRecord(value: string): Result.Result<Record<string, string>, Invalid> {
  const entries: [string, string][] = [];
  for (const pair of splitPairs(value)
    .map((part) => part.trim())
    .filter((part) => part !== "")) {
    const at = pair.indexOf("=");
    if (at <= 0) return Result.fail(new Invalid(`Enter labels as key=value, not "${pair}".`));
    entries.push([pair.slice(0, at).trim(), pair.slice(at + 1).trim()]);
  }
  return Result.succeed(Object.fromEntries(entries));
}

/** Keys separated by commas. */
function keyList(value: string): string[] {
  return value
    .split(",")
    .map((key) => key.trim())
    .filter((key) => key !== "");
}

/**
 * A limit as the form names it, before it is a quantity: exact, as a BigInt, when it is a whole
 * number of units, however written, else the number as written, for the schema to refuse.
 */
type Amount = bigint | number | undefined;

/**
 * The limit a form names, in the budget's unit: the meter's units, as written, or micro-dollars,
 * from the dollars written.
 */
function amount(form: FormData, unit: BudgetUnit): Result.Result<Amount, Invalid> {
  if (unit === "microdollars") {
    return microdollars(
      text(form, "limit"),
      "the limit",
      "Dollar limits support up to six decimal places.",
    );
  }
  // Digits alone, read exactly however many; any other spelling of a whole number, such as
  // 1e3 or 1000.0, through the number it names.
  const value = text(form, "limit");
  if (/^\d+$/.test(value)) return Result.succeed(BigInt(value));
  const limit = number(form, "limit");
  // A negative one is left for the schema to refuse, rather than divided toward zero.
  return Result.succeed(
    limit !== undefined && Number.isSafeInteger(limit) && limit >= 0 ? BigInt(limit) : limit,
  );
}

/**
 * A limit shared evenly among `among` of a split's values, each getting its share, rounded
 * down. The budget keeps the share, not the count, so more values don't shrink it.
 */
function shared(
  limit: Amount,
  among: number | undefined,
  splitBy: readonly string[],
): Result.Result<Amount, Invalid> {
  if (among === undefined) return Result.succeed(limit);
  if (!Number.isSafeInteger(among) || among < 1) {
    return Result.fail(new Invalid("Enter a whole number of 1 or more."));
  }
  if (splitBy.length === 0) {
    return Result.fail(
      new Invalid("Enter a “Split by” key (such as user) to divide the limit evenly."),
    );
  }
  return Result.succeed(typeof limit === "bigint" ? limit / BigInt(among) : limit);
}

/** An exact limit as the number the API takes, refused past the largest one it holds. */
function limitOf(limit: Amount, unit: BudgetUnit): Result.Result<number | undefined, Invalid> {
  if (typeof limit !== "bigint") return Result.succeed(limit);
  if (limit > BigInt(Number.MAX_SAFE_INTEGER)) {
    const most =
      unit === "units"
        ? `${quantity(Number.MAX_SAFE_INTEGER)} units`
        : dollars(Number.MAX_SAFE_INTEGER);
    return Result.fail(new Invalid(`Limit is too large (maximum ${most}).`));
  }
  return Result.succeed(Number(limit));
}

/** The limit the Change limit form names, in the budget's unit, or why it is refused. */
export function readLimit(
  form: FormData,
  unit: BudgetUnit,
): Result.Result<number | undefined, Invalid> {
  return Result.flatMap(amount(form, unit), (limit) => limitOf(limit, unit));
}

/** The meters the form checks. */
function counted(form: FormData): Result.Result<string[], Invalid> {
  const meters = form.getAll("meters").filter((value) => typeof value === "string");
  if (meters.length === 0) {
    return Result.fail(new Invalid("Select at least one meter."));
  }
  return Result.succeed(meters);
}

/** Where a form finds what it doesn't ask for. */
export interface BudgetContext {
  /** A meter's price now: a budget in dollars needs one on each of its meters. */
  readonly priceNow: (meter: string) => PriceTerms | null;
  /** When it is defined, which a preset's windows are anchored around. */
  readonly now: number;
}

/**
 * The budget the form defines, as the API's schema decodes it, or why the schema refuses it. It
 * counts dollars: the API also takes a budget in one meter's units, which an agent can define, but
 * the form leaves that choice out, so a limit reads the same on every budget it makes. Its window
 * is a preset by name, `window`, anchored at the start of the one that holds `now`, or, for
 * `custom` or none, a `count` of a `unit`, starting from `anchor`, read in UTC or the browser's
 * time zone as `zone` says, or from the budget's first reservation where it is empty.
 */
export function readBudget(
  form: FormData,
  { priceNow, now }: BudgetContext,
): Result.Result<NewBudgetFields, Invalid> {
  return Result.gen(function* () {
    // A duplicated budget's labels that the text can't hold come as they were (`writable`).
    const exact = text(form, "exactLabels");
    const labels =
      exact === ""
        ? yield* labelRecord(text(form, "labels"))
        : yield* decodeForm(Labels, JSON.parse(exact));
    const splitBy = keyList(text(form, "splitBy"));
    const meters = yield* counted(form);
    const unit: BudgetUnit = "microdollars";
    const unpriced = meters.find((meter) => priceNow(meter) === null);
    if (unpriced !== undefined) {
      return yield* Result.fail(
        new Invalid(`${unpriced} doesn't have a price yet. Set a price on the Meters page first.`),
      );
    }
    // The form asks for an app only where the tenant has any, and an environment only where it
    // has more than production.
    const app = text(form, "app");
    const environment = text(form, "environment");
    const preset = text(form, "window");
    const anchor = isPreset(preset)
      ? undefined
      : readAnchor(text(form, "anchor"), text(form, "zone") === "local" ? "local" : "utc");
    if (anchor !== undefined && Number.isNaN(anchor)) {
      return yield* Result.fail(
        new Invalid(
          "Start time is invalid or skipped by daylight saving time. Pick another time or leave it blank.",
        ),
      );
    }
    const window = isPreset(preset)
      ? presetWindow(preset, now)
      : {
          length: customLength(number(form, "count"), text(form, "unit")),
          anchor: anchor ?? null,
        };
    const limit = yield* limitOf(
      yield* shared(yield* amount(form, unit), number(form, "among"), splitBy),
      unit,
    );
    // Tidegate chooses the id: the form asks only for the name, trimmed of what's around it.
    return yield* decodeForm(NewBudgetFields, {
      name: text(form, "name"),
      meters,
      unit,
      limit,
      app: app === "" ? null : app,
      environment: environment === "" ? null : environment,
      labels,
      splitBy,
      window,
    });
  });
}

/** The most a name holds (`src/model.ts`). */
const NAME_LENGTH = 128;

/** A custom window's word in a name, for one of its unit: `daily` for one day. */
const EVERY: Readonly<Record<CustomUnit, string>> = {
  hours: "hourly",
  days: "daily",
  weeks: "weekly",
  months: "monthly",
  years: "yearly",
};

/** The window's part of a suggested name: a preset's name, or a custom window's length. */
export function windowWord(window: WindowChoice, count: number, unit: CustomUnit): string {
  if (window !== "custom") return window;
  if (!(count > 0)) return "";
  return count === 1 ? EVERY[unit] : `every ${count} ${unit}`;
}

/** What a suggested name is made of: the app, the meters, and the window's word. */
interface Choice {
  readonly meters: readonly MeterDefinition[];
  readonly app: string | null;
  readonly window: string;
}

/** The name `suggestName` builds from a choice, before steering clear of the ones taken. */
function baseName(choice: Choice): string {
  const vendors = [...new Set(choice.meters.map((meter) => meter.vendor))];
  const [vendor] = vendors;
  const [meter] = choice.meters;
  const counts =
    choice.meters.length === 1 && meter !== undefined
      ? meter.id
      : vendors.length === 1 && vendor !== undefined
        ? vendor
        : vendors.length > 1
          ? "all vendors"
          : "";
  const name = [choice.app ?? "", counts, choice.window]
    .filter((part) => part !== "")
    .join(" ")
    .slice(0, NAME_LENGTH)
    .trim();
  return name === "" ? "Budget" : name;
}

/**
 * The key a name is unique by among the budgets in effect: its lowercase, as Tidegate compares
 * names.
 */
export const nameKey = (name: string): string => name.toLowerCase();

/**
 * `name`, or, where a budget has it (`taken` holds their `nameKey`s), `name` with the first number
 * after it that's free.
 */
function untaken(name: string, taken: ReadonlySet<string>): string {
  if (!taken.has(nameKey(name))) return name;
  for (let n = 2; ; n += 1) {
    const numbered = `${name.slice(0, NAME_LENGTH - String(n).length - 1).trimEnd()} ${n}`;
    if (!taken.has(nameKey(numbered))) return numbered;
  }
}

/**
 * The names budgets have, as `nameKey`s, archived ones too: an archived budget's name is free to
 * give, but a suggestion steers clear of it, so restoring that budget never clashes with it.
 */
export function namesTaken(budgets: readonly BudgetState[]): ReadonlySet<string> {
  return new Set(budgets.map((budget) => nameKey(budget.definition.name)));
}

/**
 * A name for a budget from what the form has chosen so far, such as `openai monthly` or
 * `concierge anthropic daily`: the app, then the vendor its meters share, or the one meter, or
 * `all vendors`, then the window's word (`windowWord`). One a budget has gets a number after it.
 */
export function suggestName(choice: Choice, taken: ReadonlySet<string>): string {
  return untaken(baseName(choice), taken);
}

/** Whether `name` is a budget's name as Tidegate takes it, for the Rename form to check. */
export const isBudgetName = (name: string): boolean => Schema.is(BudgetName)(name);

/**
 * What the New budget form starts with: nothing chosen, or, to duplicate a budget, everything its
 * definition says.
 */
export interface BudgetDraft {
  /** The name to start with, or null to suggest one from what's chosen. */
  readonly name: string | null;
  readonly meters: readonly string[];
  readonly unit: BudgetUnit;
  /** In the budget's unit, or undefined to leave it empty. */
  readonly limit: number | undefined;
  readonly app: string;
  readonly environment: string;
  readonly labels: string;
  /**
   * Labels the text can't hold (`writable`), from a duplicated budget, which the form keeps as
   * they are, or null.
   */
  readonly exactLabels: Readonly<Record<string, string>> | null;
  readonly splitBy: string;
  readonly window: WindowChoice;
  /** A custom window's length. */
  readonly count: number;
  readonly per: CustomUnit;
  /** Where custom windows start, or null for the budget's first reservation. */
  readonly anchor: number | null;
}

/**
 * A new budget's form: in dollars, monthly, on `meters`, and, should it be made custom, one day
 * long from the start of today in UTC, so the current window holds only today's spend.
 */
export function newDraft(meters: readonly string[], now: number): BudgetDraft {
  return {
    name: null,
    meters,
    unit: "microdollars",
    limit: undefined,
    app: "",
    environment: "",
    labels: "",
    exactLabels: null,
    splitBy: "",
    window: "monthly",
    count: 1,
    per: "days",
    anchor: Math.floor(now / DAY) * DAY,
  };
}

/** A window length as a custom window's count and unit, in the largest unit that divides it. */
function customOf(length: WindowLength): { readonly count: number; readonly per: CustomUnit } {
  if (length._tag === "Months") {
    return length.count % 12 === 0
      ? { count: length.count / 12, per: "years" }
      : { count: length.count, per: "months" };
  }
  const { milliseconds } = length;
  if (milliseconds % WEEK === 0) return { count: milliseconds / WEEK, per: "weeks" };
  if (milliseconds % DAY === 0) return { count: milliseconds / DAY, per: "days" };
  return { count: milliseconds / HOUR, per: "hours" };
}

/**
 * Whether a budget's name is the one the form would suggest for it, numbered or not: as names are
 * suggested, or as ids were before budgets had names, which a budget defined then is named by.
 */
function wasSuggested(name: string, suggested: string): boolean {
  const asId = suggested
    .toLowerCase()
    .replace(/[^a-z0-9._:-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return [
    [suggested, " "],
    [asId, "-"],
  ].some(
    ([base = "", gap = ""]) =>
      name.startsWith(base) && new RegExp(`^(${gap}\\d+)?$`).test(name.slice(base.length)),
  );
}

/**
 * The form filled from a budget's definition, to define a new one like it. Its windows are the
 * budget's own: a preset where they are one, else custom, from the definition's anchor, or, for a
 * budget without one, from where its windows have repeated since its first reservation, so the new
 * one's windows line up with them. The limit is the budget's own, which for a limit shared among
 * a split's values is each one's share. Its name is the one suggested from what's chosen, where
 * the budget's name was such a suggestion, else the budget's own with a number after it.
 */
export function draftOf(
  budget: Pick<BudgetState, "definition" | "anchor">,
  meters: readonly MeterDefinition[],
  taken: ReadonlySet<string>,
): BudgetDraft {
  const { definition } = budget;
  const window = { ...definition.window, anchor: definition.window.anchor ?? budget.anchor };
  const preset = presetOf(window);
  const { count, per } = customOf(window.length);
  const choice = preset ?? "custom";
  const counted = new Set<string>(definition.meters);
  const suggested = baseName({
    meters: meters.filter((meter) => counted.has(meter.id)),
    app: definition.app,
    window: windowWord(choice, count, per),
  });
  return {
    name: wasSuggested(definition.name, suggested) ? null : untaken(definition.name, taken),
    meters: definition.meters,
    unit: definition.unit,
    limit: definition.limit,
    app: definition.app ?? "",
    environment: definition.environment ?? "",
    labels: labelText(definition.labels),
    exactLabels: writable(definition.labels) ? null : definition.labels,
    splitBy: definition.splitBy.join(", "),
    window: choice,
    count,
    per,
    anchor: window.anchor,
  };
}
