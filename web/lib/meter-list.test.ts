import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { BudgetState, EffectivePrice, MeterDefinition } from "../../src/model.ts";
import { gaps, metersByVendor } from "./meter-list.ts";

const meter = (id: string, vendor: string) =>
  Schema.decodeUnknownSync(MeterDefinition)({ id, vendor, vendorMeter: id });

const priced = (meterId: string, startsAt: number, microdollars: number) =>
  Schema.decodeUnknownSync(EffectivePrice)({
    meter: meterId,
    startsAt,
    microdollars,
    units: 1,
    tiers: null,
    listPrice: false,
  });

const budget = (id: string, meterId: string, status = "active") =>
  Schema.decodeUnknownSync(BudgetState)({
    status,
    alerts: [],
    definition: {
      id,
      name: id,
      meters: [meterId],
      unit: "units",
      limit: 100,
      app: null,
      labels: {},
      splitBy: [],
      window: { length: { _tag: "Months", count: 1 }, anchor: null },
    },
    window: null,
    anchor: null,
    limitMicrodollars: null,
    spend: [],
    splits: 0,
    total: { quantity: 0, microdollars: 0, unpriced: 0 },
  });

const NOW = 1_000;

describe("metersByVendor", () => {
  it("groups meters by vendor, each by name", () => {
    const vendors = metersByVendor(
      [meter("output", "openai"), meter("credits", "pipedream"), meter("input", "openai")],
      [],
      [],
      NOW,
    );
    expect(vendors.map(({ vendor, meters }) => [vendor, meters.map((m) => m.meter.id)])).toEqual([
      ["openai", ["input", "output"]],
      ["pipedream", ["credits"]],
    ]);
  });

  it("sets the price now apart from the one it changes to next and the ones before", () => {
    const [vendor] = metersByVendor(
      [meter("tokens", "openai")],
      [
        priced("tokens", 2_000, 4),
        priced("tokens", 0, 1),
        priced("tokens", 500, 2),
        priced("tokens", 1_500, 3),
        priced("other", 900, 9),
      ],
      [],
      NOW,
    );
    const [summary] = vendor?.meters ?? [];
    expect(summary?.current?.microdollars).toBe(2);
    expect(summary?.next?.microdollars).toBe(3);
    expect(summary?.schedule.map((each) => each.microdollars)).toEqual([4, 3, 2, 1]);
  });

  it("has no price now before a meter's first, though one is set to start", () => {
    const [vendor] = metersByVendor(
      [meter("tokens", "openai")],
      [priced("tokens", 5_000, 7)],
      [],
      NOW,
    );
    expect(vendor?.meters[0]?.current).toBeNull();
    expect(vendor?.meters[0]?.next?.microdollars).toBe(7);
  });

  it("counts the budgets on each meter, the archived apart", () => {
    const [vendor] = metersByVendor(
      [meter("a", "v"), meter("b", "v")],
      [],
      [budget("one", "a"), budget("two", "a", "frozen"), budget("old", "a", "archived")],
      NOW,
    );
    expect(vendor?.meters.map((each) => [each.budgets, each.archived])).toEqual([
      [2, 1],
      [0, 0],
    ]);
  });
});

describe("gaps", () => {
  it("names the meters with no price now, and those no budget counts", () => {
    const vendors = metersByVendor(
      [meter("priced", "a"), meter("later", "a"), meter("bare", "b")],
      [priced("priced", 0, 1), priced("later", 5_000, 1)],
      [budget("cap", "priced"), budget("cap-later", "later")],
      NOW,
    );
    expect(gaps(vendors)).toEqual({ unpriced: ["later", "bare"], unbudgeted: ["bare"] });
  });

  it("counts a meter whose only budget is archived as unbudgeted", () => {
    const vendors = metersByVendor(
      [meter("tokens", "a")],
      [priced("tokens", 0, 1)],
      [budget("old", "tokens", "archived")],
      NOW,
    );
    expect(gaps(vendors).unbudgeted).toEqual(["tokens"]);
  });
});
