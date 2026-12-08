import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { Price } from "./model.ts";
import { periods } from "./prices.ts";

const hour = 60 * 60 * 1000;
// The second day after the epoch, so a price may start before it.
const day = { start: 24 * hour, end: 48 * hour };
const price = (startsAt: number, microdollars: number) =>
  Schema.decodeUnknownSync(Price)({ meter: "tokens", startsAt, microdollars, units: 1 });

describe("periods", () => {
  it("leaves a window unpriced before its meter's first price", () => {
    expect(periods([], day)).toEqual([{ ...day, price: null }]);
    expect(periods([price(30 * hour, 5)], day)).toEqual([
      { start: day.start, end: 30 * hour, price: null },
      { start: 30 * hour, end: day.end, price: price(30 * hour, 5) },
    ]);
  });

  it("cuts a window where each price starts, and only there", () => {
    const schedule = [price(0, 1), price(day.start, 2), price(36 * hour, 3), price(day.end, 4)];

    expect(periods(schedule, day)).toEqual([
      { start: day.start, end: 36 * hour, price: price(day.start, 2) },
      { start: 36 * hour, end: day.end, price: price(36 * hour, 3) },
    ]);
  });
});
