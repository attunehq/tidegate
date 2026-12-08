import { Result } from "effect";
import { describe, expect, it } from "vitest";
import { readMeter, readPrice } from "./price-form.ts";

/** The New price form, filled with `fields` over its defaults. */
function filled(fields: Record<string, string>): FormData {
  const form = new FormData();
  const values = { meter: "tokens", startsAt: "", dollars: "2.50", units: "1000000", ...fields };
  for (const [name, value] of Object.entries(values)) form.set(name, value);
  return form;
}

function read(fields: Record<string, string>) {
  const result = readPrice(filled(fields));
  if (Result.isFailure(result)) throw result.failure;
  return result.success;
}

function refusal(fields: Record<string, string>): string {
  const result = readPrice(filled(fields));
  if (Result.isSuccess(result)) throw new Error("the form was accepted");
  return result.failure.message;
}

describe("readPrice", () => {
  it("reads dollars into exact micro-dollars, from the start unless it names a time", () => {
    expect(read({})).toEqual({
      meter: "tokens",
      startsAt: 0,
      microdollars: 2_500_000,
      units: 1_000_000,
      tiers: null,
    });
    expect(read({ dollars: "$1,234.000015", units: "1", startsAt: "2026-10-29T00:00" })).toEqual({
      meter: "tokens",
      startsAt: Date.parse("2026-10-29T00:00Z"),
      microdollars: 1_234_000_015,
      units: 1,
      tiers: null,
    });
    expect(read({ dollars: ".1" }).microdollars).toBe(100_000);
    expect(read({ dollars: "1,250" }).microdollars).toBe(1_250_000_000);
    expect(read({ dollars: "0.29" }).microdollars).toBe(290_000);
  });

  it("refuses dollars finer than a micro-dollar, or that are not a number", () => {
    expect(refusal({ dollars: "0.0000001" })).toMatch(/six decimal places/);
    expect(refusal({ dollars: "two" })).toMatch(/in dollars/);
    expect(refusal({ dollars: "2,50" })).toMatch(/in dollars/);
    expect(refusal({ dollars: "1,2,3" })).toMatch(/in dollars/);
    expect(refusal({ dollars: "." })).toMatch(/in dollars/);
    expect(refusal({ dollars: "-1" })).toMatch(/in dollars/);
    expect(refusal({ units: "0" })).toMatch(/1/);
  });
});

describe("readPrice's tiers", () => {
  /** The form with its tiers: the meters checked, then each step row's start and dollars. */
  function tiered(over: readonly string[], rows: readonly (readonly [string, string])[]) {
    const form = filled({});
    for (const meter of over) form.append("over", meter);
    for (const [from, dollars] of rows) {
      form.append("stepFrom", from);
      form.append("stepDollars", dollars);
    }
    return readPrice(form);
  }

  it("reads the checked meters and each filled row, at the price's units, skipping empty rows", () => {
    expect(
      Result.getOrThrow(
        tiered(
          ["input", "cache"],
          [
            ["100001", "3.75"],
            ["", ""],
            ["500000", "$5"],
          ],
        ),
      ).tiers,
    ).toEqual({
      over: ["input", "cache"],
      steps: [
        { from: 100_001, microdollars: 3_750_000, units: 1_000_000 },
        { from: 500_000, microdollars: 5_000_000, units: 1_000_000 },
      ],
    });
    expect(Result.getOrThrow(tiered([], [["", ""]])).tiers).toBeNull();
  });

  it("refuses tiers missing meters or steps, steps out of order, or a step's price unread", () => {
    const refused = (result: ReturnType<typeof tiered>) => {
      if (Result.isSuccess(result)) throw new Error("the form was accepted");
      return result.failure.message;
    };
    expect(refused(tiered(["input"], [["", ""]]))).toMatch(/at least one step/);
    expect(refused(tiered([], [["100", "2"]]))).toMatch(/Select at least one meter/);
    expect(refused(tiered(["input"], [["100", "two"]]))).toMatch(/in dollars/);
    expect(refused(tiered(["input"], [["100", ""]]))).not.toBe("");
    expect(
      refused(
        tiered(
          ["input"],
          [
            ["500", "2"],
            ["100", "3"],
          ],
        ),
      ),
    ).toMatch(/start higher than the previous/);
  });
});

describe("readMeter", () => {
  function meterForm(fields: Record<string, string>): FormData {
    const form = new FormData();
    const values = {
      id: "openai-input",
      vendor: "openai",
      vendorMeter: "gpt-5 input_tokens",
      dollars: "1.25",
      per: "1000000",
      startsAt: "",
      ...fields,
    };
    for (const [name, value] of Object.entries(values)) form.set(name, value);
    return form;
  }
  const meter = { id: "openai-input", vendor: "openai", vendorMeter: "gpt-5 input_tokens" };

  it("reads the meter and its price, per the units named or a count of its own", () => {
    expect(Result.getOrThrow(readMeter(meterForm({})))).toEqual({
      meter,
      price: {
        meter: "openai-input",
        startsAt: 0,
        microdollars: 1_250_000,
        units: 1_000_000,
        tiers: null,
      },
    });
    const custom = Result.getOrThrow(readMeter(meterForm({ per: "custom", units: "500" })));
    expect(custom.price?.units).toBe(500);
  });

  it("reads no price for a meter that has none yet, whatever the price fields hold", () => {
    expect(Result.getOrThrow(readMeter(meterForm({ unpriced: "on", dollars: "" })))).toEqual({
      meter,
      price: null,
    });
  });

  it("refuses what the schema refuses, the meter's fields first", () => {
    expect(Result.isFailure(readMeter(meterForm({ id: "not an id" })))).toBe(true);
    expect(Result.isFailure(readMeter(meterForm({ dollars: "" })))).toBe(true);
  });
});
