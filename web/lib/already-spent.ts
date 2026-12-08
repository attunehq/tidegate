import { Option, Schema } from "effect";
import type { BudgetDefinition, SpendReport, Window } from "../../src/model.ts";
import { SpendQuery } from "../../src/model.ts";
import { windowAt } from "../../src/windows.ts";

// What a budget the New budget form defines would hold the moment it's defined: a budget with an
// anchor counts the spend already in its current window (DESIGN.md, New budgets). It's read from
// the spend report, which counts reservations as a budget does: at their settled quantity, or
// their estimate until they settle, priced when they were made, and only what the organization
// still keeps. Where a meter's price isn't a whole number of micro-dollars a unit, the report
// rounds each price's total where a budget rounds each reservation's charge up, so it can read
// under what the budget holds by up to a micro-dollar a reservation: the form says "about".

/** What a budget counts, without the id and name that only say which it is. */
type Counting = Pick<
  BudgetDefinition,
  "meters" | "unit" | "app" | "environment" | "labels" | "splitBy" | "window"
>;

/**
 * The report that holds what `budget` would count in the window that holds `now`, and that
 * window. Null for a budget that counts from its first reservation, which starts with nothing,
 * and for a window the report can't ask about, ending past the year 9999. One that starts before
 * 1970 asks from then, since nothing was spent before.
 */
export function spentQuery(
  budget: Counting,
  now: number,
): { readonly query: SpendQuery; readonly window: Window } | null {
  const { anchor, length } = budget.window;
  if (anchor === null) return null;
  const window = windowAt(length, anchor, now);
  const query = Schema.decodeUnknownOption(SpendQuery)({
    boundaries: [Math.max(0, window.start), window.end],
    filter: {
      meters: budget.meters,
      ...(budget.app === null ? {} : { apps: [budget.app] }),
      ...(budget.environment === null ? {} : { environments: [budget.environment] }),
      ...(Object.keys(budget.labels).length === 0
        ? {}
        : {
            labels: Object.fromEntries(
              Object.entries(budget.labels).map(([key, value]) => [key, [value]]),
            ),
          }),
    },
    groupBy: budget.splitBy.map((key) => ({ _tag: "Label", key })),
  });
  return Option.isSome(query) ? { query: query.value, window } : null;
}

/**
 * The most `report` (from `spentQuery`) holds for one of `budget`'s splits, in its unit: all of
 * it for a budget without a split. A reservation without every split label is no split's, so it
 * counts toward none.
 */
export function mostSpent(report: SpendReport, budget: Counting): number {
  const splits = new Map<string, number>();
  for (const row of report.rows) {
    if (row.group.some((value) => value === null)) continue;
    const key = JSON.stringify(row.group);
    const spent = budget.unit === "units" ? row.quantity : row.microdollars;
    splits.set(key, (splits.get(key) ?? 0) + spent);
  }
  let most = 0;
  for (const spent of splits.values()) most = Math.max(most, spent);
  return most;
}
