import { windowElapsed } from "../../src/alerts.ts";
import type { BudgetState } from "../../src/model.ts";

// How spend stands against its limit, as the pages show it. The ledger knows only the limit: it
// grants what fits and refuses what doesn't. Whether spend is worth a look, or something to fix,
// is the pages' own, for a reader who glances at them now and then.

/**
 * How much spend concerns its reader: none; worth a look, from 80% of its limit; or something to
 * fix, at or past its limit, or on pace to reach it before its window resets.
 */
export type Level = "fine" | "look" | "fix";

/** Spend at this share of its limit, or more, is worth a look. */
const LOOK = 0.8;

/**
 * Where a window's spend is headed if it carries on at its rate since the window started: what it
 * will have spent by the reset, and when it reaches the limit, if
 * that comes first.
 */
export interface Pace {
  /** What it will have spent by the reset at this pace, in the limit's terms. */
  readonly projected: number;
  /** When this pace reaches the limit, before the reset, or null if it stays within it. */
  readonly runsOutAt: number | null;
}

/**
 * Where `spent` against `limit` is headed in `window` as of `now`, assuming even use across it.
 * Null where there's nothing to project: no window yet, a limit of zero, spend already at the
 * limit, or before a tenth of the window has passed (`windowElapsed`), since its first moments
 * say little about the rest.
 */
export function pace(
  spent: number,
  limit: number,
  window: { readonly start: number; readonly end: number } | null,
  now: number,
): Pace | null {
  if (window === null || limit === 0 || spent >= limit) return null;
  const elapsed = windowElapsed(window, now);
  if (elapsed === null || elapsed >= 1) return null;
  const projected = spent / elapsed;
  if (projected <= limit) return { projected, runsOutAt: null };
  const span = (window.end - window.start) * elapsed;
  return { projected, runsOutAt: window.start + (span * limit) / spent };
}

/** How much `spent` against `limit`, headed where `ahead` says, concerns its reader. */
export function level(spent: number, limit: number, ahead: Pace | null): Level {
  if (atLimit(spent, limit) || (ahead?.runsOutAt ?? null) !== null) return "fix";
  return spent > 0 && spent >= limit * LOOK ? "look" : "fine";
}

/**
 * Whether spend has reached its limit, where the ledger refuses the next reservation of any size.
 * A limit of zero refuses everything, but nothing spent against it needs fixing until something
 * is.
 */
function atLimit(spent: number, limit: number): boolean {
  return limit === 0 ? spent > 0 : spent >= limit;
}

/**
 * Spend as a whole percent of its limit, rounded away from 100, so only spend exactly at its
 * limit reads 100%. Exact, in BigInts, since a ratio of doubles can land just under a whole
 * percent. Null against a limit of zero, which nothing is a share of.
 */
export function percent(spent: number, limit: number): number | null {
  if (limit === 0) return null;
  const hundredfold = BigInt(spent) * 100n;
  return spent > limit
    ? Number((hundredfold + BigInt(limit) - 1n) / BigInt(limit))
    : Number(hundredfold / BigInt(limit));
}

/** How much of a gauge spend fills, from empty to its limit. */
export function fill(spent: number, limit: number): number {
  if (limit === 0) return spent > 0 ? 1 : 0;
  return Math.min(spent / limit, 1);
}

type SpendRow = BudgetState["spend"][number];

/** The split that has spent the most, or a budget's one row of spend; none before any spend. */
export function fullest(budget: BudgetState): SpendRow | undefined {
  return budget.spend.reduce<SpendRow | undefined>(
    (top, row) => (top === undefined || row.quantity > top.quantity ? row : top),
    undefined,
  );
}

/**
 * Whether `count`, of the values a budget's state shows, may be short of how many there are: every
 * value shown is counted, and the state leaves out others that spent less (`splits`).
 */
export function mayBeMore(budget: BudgetState, count: number): boolean {
  return count === budget.spend.length && count < budget.splits;
}

/**
 * Where a row of a budget's spend is headed in its window (`pace`). Only an active budget's spend
 * moves as it did, so a frozen or archived one has no pace.
 */
export function budgetPace(budget: BudgetState, spent: number, now: number): Pace | null {
  if (budget.status !== "active") return null;
  return pace(spent, budget.definition.limit, budget.window, now);
}

/**
 * Why a budget is worth a look or needs fixing, from the most urgent: at or past its limit, so
 * refusing what it counts; on pace to reach it before its window resets; frozen, so refusing
 * everything; or at 80% of it or more. A budget that splits is concerning where any of its values
 * is, and its concern is its most urgent value's.
 */
export type Concern =
  | { readonly kind: "over"; readonly row: SpendRow; readonly splits: number }
  | {
      readonly kind: "runs-out";
      readonly row: SpendRow;
      readonly at: number;
      readonly splits: number;
    }
  | { readonly kind: "frozen" }
  | { readonly kind: "look"; readonly row: SpendRow; readonly splits: number };

export type ConcernKind = Concern["kind"];

/** The kinds of concern, from the most urgent, as the page lists and counts them. */
export const CONCERNS: readonly ConcernKind[] = ["over", "runs-out", "frozen", "look"];

/** How much each kind of concern concerns the reader. */
export const CONCERN_LEVEL: Readonly<Record<ConcernKind, Exclude<Level, "fine">>> = {
  over: "fix",
  "runs-out": "fix",
  frozen: "fix",
  look: "look",
};

/**
 * What about `budget`, as of `now`, is worth a look or needs fixing (`Concern`), or null for
 * nothing. `splits` counts its values with a concern of that kind, of those its state shows
 * (`mayBeMore`): a value it leaves out has spent less than all of them, so it is never the most
 * urgent.
 */
export function concern(budget: BudgetState, now: number): Concern | null {
  if (budget.status === "archived") return null;
  if (budget.status === "frozen") return { kind: "frozen" };
  const { limit } = budget.definition;
  const over = budget.spend.filter((row) => atLimit(row.quantity, limit));
  const [overTop] = over.toSorted((a, b) => b.quantity - a.quantity);
  if (overTop !== undefined) return { kind: "over", row: overTop, splits: over.length };
  const running = budget.spend.flatMap((row) => {
    const at = budgetPace(budget, row.quantity, now)?.runsOutAt ?? null;
    return at === null ? [] : [{ row, at }];
  });
  const [soonest] = running.toSorted((a, b) => a.at - b.at);
  if (soonest !== undefined) return { kind: "runs-out", ...soonest, splits: running.length };
  const looks = budget.spend.filter((row) => level(row.quantity, limit, null) === "look");
  const [lookTop] = looks.toSorted((a, b) => b.quantity - a.quantity);
  if (lookTop !== undefined) return { kind: "look", row: lookTop, splits: looks.length };
  return null;
}

/**
 * Budgets with a concern, the most urgent first: by kind (`CONCERNS`), then those furthest past
 * or closest to their limit, or soonest to reach it, then by id.
 */
export function concerning(
  budgets: readonly BudgetState[],
  now: number,
): { readonly budget: BudgetState; readonly concern: Concern }[] {
  // Spend over its limit; anything spent against a limit of zero is past it, furthest of all.
  const ratio = (budget: BudgetState, item: Concern) => {
    if (!("row" in item)) return 0;
    const { limit } = budget.definition;
    return limit === 0 ? Infinity : item.row.quantity / limit;
  };
  return budgets
    .flatMap((budget) => {
      const item = concern(budget, now);
      return item === null ? [] : [{ budget, concern: item }];
    })
    .sort(
      (a, b) =>
        CONCERNS.indexOf(a.concern.kind) - CONCERNS.indexOf(b.concern.kind) ||
        (a.concern.kind === "runs-out" && b.concern.kind === "runs-out"
          ? a.concern.at - b.concern.at
          : ratio(b.budget, b.concern) - ratio(a.budget, a.concern)) ||
        (a.budget.definition.id < b.budget.definition.id ? -1 : 1),
    );
}
