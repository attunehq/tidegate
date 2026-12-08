import type { BudgetState, EffectivePrice, MeterDefinition } from "../../src/model.ts";
import { priceAt } from "../../src/prices.ts";

// How the Meters page lays out a tenant's meters: by vendor, as the Budgets page groups them,
// each meter with the price it has now, the one it changes to next, and how many budgets count
// it. The meters that need a look go above the rest.

/**
 * Where a meter is on the Meters page, and where its budgets are on the Budgets page, for a link
 * to either.
 */
export function meterAnchor(meter: string): string {
  return `meter-${meter}`;
}

export interface MeterSummary {
  readonly meter: MeterDefinition;
  /** Its prices, the latest to start first: the ones to come, the price now, then the ones before. */
  readonly schedule: readonly EffectivePrice[];
  /** The price in effect now, or null if it has none. */
  readonly current: EffectivePrice | null;
  /** The price it changes to next, or null if none is set to start. */
  readonly next: EffectivePrice | null;
  /** How many budgets in effect (active or frozen) count it, on its own or with other meters. */
  readonly budgets: number;
  /** How many archived budgets count it, which no longer limit it but go with it when it's removed. */
  readonly archived: number;
}

export interface VendorMeters {
  readonly vendor: string;
  readonly meters: readonly MeterSummary[];
}

/** Meters by vendor, each with its prices as of `at`. Vendors and meters go by name. */
export function metersByVendor(
  meters: readonly MeterDefinition[],
  prices: readonly EffectivePrice[],
  budgets: readonly BudgetState[],
  at: number,
): VendorMeters[] {
  const vendors = new Map<string, MeterSummary[]>();
  const sorted = [...meters].sort(
    (a, b) => a.vendor.localeCompare(b.vendor) || a.id.localeCompare(b.id),
  );
  for (const meter of sorted) {
    const counting = budgets.filter((each) =>
      each.definition.meters.some((counted) => counted === meter.id),
    );
    const archived = counting.filter((each) => each.status === "archived").length;
    const own = prices
      .filter((each) => each.meter === meter.id)
      .sort((a, b) => a.startsAt - b.startsAt);
    const summary: MeterSummary = {
      meter,
      schedule: own.toReversed(),
      current: priceAt(own, at),
      next: own.find((each) => each.startsAt > at) ?? null,
      budgets: counting.length - archived,
      archived,
    };
    const group = vendors.get(meter.vendor);
    if (group === undefined) vendors.set(meter.vendor, [summary]);
    else group.push(summary);
  }
  return [...vendors].map(([vendor, each]) => ({ vendor, meters: each }));
}

export interface Gaps {
  /** Meters with no price now, whose spend reads only in units. */
  readonly unpriced: readonly string[];
  /** Meters no budget counts, so nothing limits their spend. */
  readonly unbudgeted: readonly string[];
}

/** The meters that need a look, in the page's order. */
export function gaps(vendors: readonly VendorMeters[]): Gaps {
  const all = vendors.flatMap((vendor) => vendor.meters);
  return {
    unpriced: all.filter((each) => each.current === null).map((each) => each.meter.id),
    unbudgeted: all.filter((each) => each.budgets === 0).map((each) => each.meter.id),
  };
}
