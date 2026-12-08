import { Result } from "effect";
import { MeterDefinition, Price } from "../../src/model.ts";
import { decodeForm, Invalid, microdollars, number, text, utc } from "./form.ts";

// The New price and New meter forms (`app/meters.tsx`), read into what the API takes.

/**
 * The price the form sets, as the API's schema decodes it, or why the schema refuses it. With no
 * start, the price applies from the start: to all spend before the meter's next price. Its tiers
 * are the meters checked as `over` and the steps in the `stepFrom` and `stepDollars` rows, each
 * for as many units as the price; rows left empty are skipped, and with neither it has none.
 */
export function readPrice(form: FormData): Result.Result<Price, Invalid> {
  return Result.gen(function* () {
    const amount = yield* microdollars(text(form, "dollars"), "the price", FINER);
    const units = number(form, "units");
    return yield* decodeForm(Price, {
      meter: text(form, "meter"),
      startsAt: utc(form, "startsAt") ?? 0,
      // Past the largest safe integer, the schema refuses it.
      microdollars: amount === undefined ? undefined : Number(amount),
      units,
      tiers: yield* readTiers(form, units),
    });
  });
}

const FINER =
  "Prices support up to six decimal places. For smaller unit prices, quote per 1,000 or 1,000,000 units instead.";

/** The tiers a New price form sets, for the schema to decode, or null for none. */
function readTiers(form: FormData, units: number | undefined): Result.Result<unknown, Invalid> {
  return Result.gen(function* () {
    const over = form.getAll("over").filter((each) => typeof each === "string");
    const froms = form.getAll("stepFrom");
    const prices = form.getAll("stepDollars");
    const steps = [];
    for (const [index, from] of froms.entries()) {
      const start = typeof from === "string" ? from.trim() : "";
      const given = prices[index];
      const dollars = typeof given === "string" ? given.trim() : "";
      if (start === "" && dollars === "") continue;
      const amount = yield* microdollars(dollars, "the step price", FINER);
      steps.push({
        from: start === "" ? undefined : Number(start),
        microdollars: amount === undefined ? undefined : Number(amount),
        units,
      });
    }
    if (over.length === 0 && steps.length === 0) return null;
    if (steps.length === 0) {
      return yield* Result.fail(
        new Invalid("Add at least one step with a starting total and dollar rate."),
      );
    }
    if (over.length === 0) {
      return yield* Result.fail(
        new Invalid("Select at least one meter to count toward the tier thresholds."),
      );
    }
    return { over, steps };
  });
}

/** The units a New meter form's price is for, by name: each, per thousand, or per million. */
export const PRICE_UNITS = {
  "1": "per unit",
  "1000": "per 1K units",
  "1000000": "per 1M units",
} as const;

/**
 * The meter the New meter form defines, and its first price, or none where the form says it has
 * no price yet. The price is for `per` units, one of `PRICE_UNITS` or `custom`, for a count of
 * `units` of its own.
 */
export function readMeter(
  form: FormData,
): Result.Result<{ readonly meter: MeterDefinition; readonly price: Price | null }, Invalid> {
  return Result.gen(function* () {
    const meter = yield* decodeForm(MeterDefinition, {
      id: text(form, "id"),
      vendor: text(form, "vendor"),
      vendorMeter: text(form, "vendorMeter"),
    });
    if (text(form, "unpriced") === "on") return { meter, price: null };
    const priced = new FormData();
    for (const name of ["dollars", "startsAt"]) priced.set(name, text(form, name));
    const per = text(form, "per");
    priced.set("units", per === "custom" ? text(form, "units") : per);
    priced.set("meter", meter.id);
    return { meter, price: yield* readPrice(priced) };
  });
}
