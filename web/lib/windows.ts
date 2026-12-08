import type { BudgetDefinition, WindowLength } from "../../src/model.ts";
import { sameWindows, windowAt } from "../../src/windows.ts";

// Windows that have a name: the New budget form's presets, which start on a month's first day, a
// Monday, or a midnight, all in UTC, and the descriptions that call a budget's windows by them.

export const HOUR = 3_600_000;
export const DAY = 24 * HOUR;
export const WEEK = 7 * DAY;

interface Named {
  readonly label: string;
  readonly length: WindowLength;
  /** One moment its windows start, in UTC; the rest repeat from it. */
  readonly from: number;
}

/** The windows the New budget form offers by name, in its order. */
export const WINDOW_PRESETS = {
  monthly: { label: "Monthly", length: { _tag: "Months", count: 1 }, from: Date.UTC(2026, 0, 1) },
  // January 5, 2026 was a Monday.
  weekly: {
    label: "Weekly",
    length: { _tag: "Duration", milliseconds: WEEK },
    from: Date.UTC(2026, 0, 5),
  },
  daily: { label: "Daily", length: { _tag: "Duration", milliseconds: DAY }, from: 0 },
} as const satisfies Record<string, Named>;

export type WindowPreset = keyof typeof WINDOW_PRESETS;

/** The presets in the form's order. */
export const PRESETS: readonly WindowPreset[] = ["monthly", "weekly", "daily"];

export const isPreset = (value: string): value is WindowPreset =>
  Object.hasOwn(WINDOW_PRESETS, value);

/** Windows that read as a word, though the form doesn't offer them, as budgets may have them. */
const NAMED: readonly Named[] = [
  ...Object.values(WINDOW_PRESETS),
  { label: "Hourly", length: { _tag: "Duration", milliseconds: HOUR }, from: 0 },
  { label: "Yearly", length: { _tag: "Months", count: 12 }, from: Date.UTC(2026, 0, 1) },
];

/** Whether a budget's windows are `named`'s: as long, and repeating from the same moments. */
function is({ length, anchor }: BudgetDefinition["window"], named: Named): boolean {
  const same =
    length._tag === "Months"
      ? named.length._tag === "Months" && length.count === named.length.count
      : named.length._tag === "Duration" && length.milliseconds === named.length.milliseconds;
  return same && anchor !== null && sameWindows(length, named.from, anchor);
}

/**
 * A preset's windows, anchored at the start of the one that holds `now`: this month's first day,
 * this week's Monday, or today's midnight, in UTC. A budget anchored there counts the spend
 * already in that window.
 */
export function presetWindow(preset: WindowPreset, now: number): BudgetDefinition["window"] {
  const { length, from } = WINDOW_PRESETS[preset];
  return { length, anchor: windowAt(length, from, now).start };
}

/** The preset whose windows these are, if any. A budget without an anchor has none. */
export function presetOf(window: BudgetDefinition["window"]): WindowPreset | null {
  return PRESETS.find((preset) => is(window, WINDOW_PRESETS[preset])) ?? null;
}

/** The word for these windows, such as "Monthly" or "Hourly", if they have one. */
export function windowName(window: BudgetDefinition["window"]): string | null {
  return NAMED.find((named) => is(window, named))?.label ?? null;
}
