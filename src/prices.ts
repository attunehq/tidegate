import type { Price, Window } from "./model.ts";

/**
 * What these helpers read of a price, so they take one of an organization's own (`Price`) and one
 * as it lists them (`EffectivePrice`) alike.
 */
export type PriceTerms = Pick<Price, "meter" | "startsAt" | "microdollars" | "units">;

/** Part of a window, and the price its reservations were made at, or null for none. */
export interface Period<P extends PriceTerms = Price> {
  readonly start: number;
  readonly end: number;
  readonly price: P | null;
}

/**
 * The price in effect at `at`: the latest of the meter's prices that started by then. Each lasts
 * until the next starts, so prices never overlap. `schedule` is one meter's prices, by start.
 */
export function priceAt<P extends PriceTerms>(schedule: readonly P[], at: number): P | null {
  return schedule.findLast((price) => price.startsAt <= at) ?? null;
}

/** A window cut where its meter's price changes, in order: together they cover it exactly. */
export function periods<P extends PriceTerms>(schedule: readonly P[], window: Window): Period<P>[] {
  const result: Period<P>[] = [];
  let start = window.start;
  let price = priceAt(schedule, window.start);
  for (const next of schedule) {
    if (next.startsAt <= window.start) continue;
    if (next.startsAt >= window.end) break;
    result.push({ start, end: next.startsAt, price });
    start = next.startsAt;
    price = next;
  }
  result.push({ start, end: window.end, price });
  return result;
}

/** What `quantity` units cost at `price`, in micro-dollars, rounded half up. */
export function cost(quantity: bigint, price: PriceTerms): bigint {
  const units = BigInt(price.units);
  return (quantity * BigInt(price.microdollars) * 2n + units) / (2n * units);
}

/**
 * What `quantity` units add to a budget in micro-dollars at `price`: their cost rounded up to the
 * micro-dollar, so the budget never counts less than was spent. Each reservation line is rounded
 * on its own, so the budget's running total can be kept, and recomputed, line by line.
 */
export function charged(quantity: bigint, price: PriceTerms): bigint {
  const units = BigInt(price.units);
  return (quantity * BigInt(price.microdollars) + units - 1n) / units;
}
