import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { MeterId, type SpendReport, type SpendRow } from "../../src/model.ts";
import {
  branches,
  chart,
  comparison,
  customSpan,
  dateInput,
  earlier,
  groupName,
  groupParam,
  kept,
  measures,
  naturalMeasure,
  naturalPeriod,
  niceCeiling,
  notKept,
  parseGroup,
  presetSpan,
  SERIES,
} from "./spend-report.ts";

const local = (year: number, month: number, day: number) =>
  new Date(year, month - 1, day).getTime();

/** A report of rows on `tokens` in the first period, with nothing spent, unless they say. */
function report(
  rows: Array<Partial<Omit<SpendRow, "meter">> & { readonly meter?: string }>,
): SpendReport {
  return {
    rows: rows.map(({ meter, ...row }) => ({
      group: [],
      period: 0,
      quantity: 0,
      microdollars: 0,
      unpriced: 0,
      ...row,
      meter: MeterId.make(meter ?? "tokens"),
    })),
    labelKeys: [],
    keptSince: null,
  };
}

describe("presetSpan", () => {
  const now = new Date(2026, 10, 20, 15, 30).getTime();

  it("covers whole local days through the end of today", () => {
    expect(presetSpan("7d", now)).toEqual({ from: local(2026, 11, 14), to: local(2026, 11, 21) });
    expect(presetSpan("30d", now)).toEqual({ from: local(2026, 10, 22), to: local(2026, 11, 21) });
    expect(presetSpan("month", now)).toEqual({ from: local(2026, 11, 1), to: local(2026, 11, 21) });
  });

  it("covers last month whole, and twelve months from the first of the eleventh before this", () => {
    expect(presetSpan("last-month", now)).toEqual({
      from: local(2026, 10, 1),
      to: local(2026, 11, 1),
    });
    expect(presetSpan("12m", now)).toEqual({ from: local(2025, 12, 1), to: local(2026, 11, 21) });
  });
});

describe("customSpan", () => {
  it("covers the days from the first through the last", () => {
    expect(customSpan("2026-11-01", "2026-11-03")).toEqual({
      from: local(2026, 11, 1),
      to: local(2026, 11, 4),
    });
    expect(dateInput(local(2026, 3, 9))).toBe("2026-03-09");
  });

  it("is none for days that aren't, or that end before they start", () => {
    expect(customSpan("2026-02-30", "2026-03-01")).toBeUndefined();
    expect(customSpan("2026-11-03", "2026-11-01")).toBeUndefined();
    expect(customSpan("yesterday", "2026-11-01")).toBeUndefined();
  });
});

describe("earlier", () => {
  const now = new Date(2026, 10, 20, 15, 30).getTime();
  const before = (range: Parameters<typeof earlier>[0]) =>
    earlier(range, range === "custom" ? presetSpan("30d", now) : presetSpan(range, now));
  const span = (from: string, to: string) => customSpan(from, to) ?? { from: 0, to: 0 };

  it("holds a run of days against as many days ending where it starts", () => {
    expect(before("30d")).toEqual({
      span: { from: local(2026, 9, 22), to: local(2026, 10, 22) },
      name: "the prior 30 days",
    });
    expect(before("7d")).toEqual({
      span: { from: local(2026, 11, 7), to: local(2026, 11, 14) },
      name: "the prior 7 days",
    });
    expect(before("90d").span).toEqual({ from: local(2026, 5, 25), to: local(2026, 8, 23) });
  });

  it("holds a custom range against as many days before it, however many", () => {
    expect(earlier("custom", span("2026-11-01", "2026-11-03"))).toEqual({
      span: { from: local(2026, 10, 29), to: local(2026, 11, 1) },
      name: "the prior 3 days",
    });
    expect(earlier("custom", span("2026-03-01", "2026-03-01"))).toEqual({
      span: { from: local(2026, 2, 28), to: local(2026, 3, 1) },
      name: "the prior day",
    });
    // Three years from 2024, a leap year, against three years and a day before them.
    expect(earlier("custom", span("2024-01-01", "2026-12-31"))).toEqual({
      span: { from: local(2020, 12, 31), to: local(2024, 1, 1) },
      name: "the prior 1,096 days",
    });
  });

  it("holds a month to date against the same days of last month", () => {
    expect(before("month")).toEqual({
      span: { from: local(2026, 10, 1), to: local(2026, 10, 21) },
      name: "the same days last month",
    });
    const december = new Date(2026, 11, 4, 9).getTime();
    expect(earlier("month", presetSpan("month", december)).span).toEqual({
      from: local(2026, 11, 1),
      to: local(2026, 11, 5),
    });
    // In January, last month is last year's December.
    const january = new Date(2027, 0, 1, 9).getTime();
    expect(earlier("month", presetSpan("month", january)).span).toEqual({
      from: local(2026, 12, 1),
      to: local(2026, 12, 2),
    });
  });

  it("cuts last month's same days short at its end, and then calls it last month", () => {
    const month = (year: number, monthOf: number, day: number) =>
      earlier("month", presetSpan("month", new Date(year, monthOf - 1, day, 12).getTime()));
    // March 1–31 against all of February, not into March.
    expect(month(2026, 3, 31)).toEqual({
      span: { from: local(2026, 2, 1), to: local(2026, 3, 1) },
      name: "last month",
    });
    expect(month(2026, 3, 29).span).toEqual({ from: local(2026, 2, 1), to: local(2026, 3, 1) });
    // February has 29 days in 2028, so the 28th still has the same days.
    expect(month(2028, 3, 28)).toEqual({
      span: { from: local(2028, 2, 1), to: local(2028, 2, 29) },
      name: "the same days last month",
    });
    // December 1–31 against November's 30.
    expect(month(2026, 12, 31).span).toEqual({ from: local(2026, 11, 1), to: local(2026, 12, 1) });
  });

  it("holds last month against the month before, and twelve months against a year before", () => {
    expect(before("last-month")).toEqual({
      span: { from: local(2026, 9, 1), to: local(2026, 10, 1) },
      name: "the prior month",
    });
    const january = new Date(2027, 0, 15).getTime();
    expect(earlier("last-month", presetSpan("last-month", january)).span).toEqual({
      from: local(2026, 11, 1),
      to: local(2026, 12, 1),
    });
    expect(before("12m")).toEqual({
      span: { from: local(2024, 12, 1), to: local(2025, 11, 21) },
      name: "the prior year",
    });
    // Through February 28, 2025, a year before is through February 28, 2024, not the 29th.
    const leapless = earlier("12m", presetSpan("12m", new Date(2025, 1, 28, 12).getTime()));
    expect(leapless.span).toEqual({ from: local(2023, 3, 1), to: local(2024, 2, 29) });
    // Through February 29, 2028, a year before ends with February 28, 2027.
    const leap = earlier("12m", presetSpan("12m", new Date(2028, 1, 29, 12).getTime()));
    expect(leap.span).toEqual({ from: local(2026, 3, 1), to: local(2027, 3, 1) });
  });

  describe("where clocks change", () => {
    beforeAll(() => {
      // Clocks went forward on March 8, 2026, and back on November 1, here.
      vi.stubEnv("TZ", "America/New_York");
    });
    afterAll(() => {
      vi.unstubAllEnvs();
    });

    it("counts a day of 23 or 25 hours as one", () => {
      // The zone took: March 8 is 23 hours long.
      expect(local(2026, 3, 9) - local(2026, 3, 8)).toBe(23 * 3_600_000);
      expect(earlier("custom", span("2026-03-09", "2026-03-15"))).toEqual({
        span: { from: local(2026, 3, 2), to: local(2026, 3, 9) },
        name: "the prior 7 days",
      });
      expect(earlier("custom", span("2026-11-02", "2026-11-08"))).toEqual({
        span: { from: local(2026, 10, 26), to: local(2026, 11, 2) },
        name: "the prior 7 days",
      });
      // Each starts at a local midnight, on either side of the change.
      const march = earlier("month", presetSpan("month", new Date(2026, 3, 10, 12).getTime()));
      expect(march.span).toEqual({ from: local(2026, 3, 1), to: local(2026, 3, 11) });
      const thirty = earlier("30d", presetSpan("30d", new Date(2026, 10, 20, 12).getTime()));
      expect(new Date(thirty.span.from).getHours()).toBe(0);
      expect(thirty.span).toEqual({ from: local(2026, 9, 22), to: local(2026, 10, 22) });
    });
  });
});

describe("comparison", () => {
  const amount = (value: number) => `$${value}`;

  it("says how far a total rose or fell, cut off to a whole percent", () => {
    expect(comparison(1240, 1080, "the prior 30 days", amount)).toBe(
      "↑ 14% from $1080 in the prior 30 days",
    );
    expect(comparison(800, 1000, "the prior month", amount)).toBe(
      "↓ 20% from $1000 in the prior month",
    );
    // A fall to a little isn't a fall to nothing, nor a rise of a little none at all.
    expect(comparison(1, 1000, "the prior month", amount)).toBe(
      "↓ 99% from $1000 in the prior month",
    );
    expect(comparison(1001, 1000, "last month", amount)).toBe(
      "↑ less than 1% from $1000 last month",
    );
    expect(comparison(0, 50, "last month", amount)).toBe("↓ 100% from $50 last month");
    expect(comparison(12_000, 100, "last month", amount)).toBe("↑ 11,900% from $100 last month");
    // Exactly, where floating point would make 29% 28.999…%.
    expect(comparison(129, 100, "last month", amount)).toBe("↑ 29% from $100 last month");
    expect(comparison(57, 100, "last month", amount)).toBe("↓ 43% from $100 last month");
  });

  it("says when nothing changed, and when nothing was spent before", () => {
    expect(comparison(500, 500, "the same days last month", amount)).toBe(
      "Unchanged from $500 in the same days last month",
    );
    expect(comparison(500, 0, "the prior 30 days", amount)).toBe("No spend in the prior 30 days");
    expect(comparison(500, 0, "the prior 30 days", amount, true)).toBe(
      "No priced spend in the prior 30 days",
    );
  });

  it("compares only with spend that's kept whole", () => {
    const span = { from: local(2026, 9, 1), to: local(2026, 10, 1) };
    expect(kept(span, null)).toBe(true);
    expect(kept(span, local(2026, 9, 1))).toBe(true);
    expect(kept(span, local(2026, 9, 2))).toBe(false);
    expect(notKept("the prior month", span, local(2026, 9, 2))).toBe(
      "No comparison — spend history doesn't cover all of the prior month.",
    );
    expect(notKept("the prior month", span, local(2026, 10, 1))).toBe(
      "No comparison — spend history doesn't cover the prior month.",
    );
  });
});

describe("naturalPeriod", () => {
  it("reads up to about three months in days, and longer in months", () => {
    expect(naturalPeriod({ from: local(2026, 8, 1), to: local(2026, 11, 1) })).toBe("day");
    expect(naturalPeriod({ from: local(2026, 1, 1), to: local(2026, 11, 1) })).toBe("month");
  });
});

describe("groupParam", () => {
  it("spells each grouping so parseGroup reads it back, and nothing else", () => {
    for (const groupBy of [
      [],
      [{ _tag: "App" }],
      [{ _tag: "Environment" }],
      [{ _tag: "Vendor" }],
      [{ _tag: "Meter" }],
      [{ _tag: "Label", key: "member" }],
      [{ _tag: "App" }, { _tag: "Label", key: "member" }],
      [{ _tag: "Environment" }, { _tag: "App" }],
    ] as const) {
      expect(parseGroup(groupParam(groupBy))).toEqual(groupBy);
    }
    expect(groupParam([{ _tag: "Label", key: "job" }, { _tag: "App" }])).toBe("label:job,app");
    expect(groupParam([{ _tag: "Environment" }, { _tag: "App" }])).toBe("environment,app");
    expect(parseGroup("label:")).toBeUndefined();
    expect(parseGroup("App")).toBeUndefined();
    // No facet twice, nor more than two.
    expect(parseGroup("app,app")).toBeUndefined();
    expect(parseGroup("app,vendor,meter")).toBeUndefined();
    expect(parseGroup("app,")).toBeUndefined();
  });

  it("names a group by its values, or what each one's absence means", () => {
    expect(groupName([{ _tag: "App" }], [null])).toBe("No app");
    expect(groupName([{ _tag: "Label", key: "member" }], [null])).toBe("No member");
    expect(groupName([], [])).toBe("All spend");
    expect(groupName([{ _tag: "App" }], ["summarizer"])).toBe("summarizer");
    expect(groupName([{ _tag: "App" }, { _tag: "Label", key: "member" }], ["support", null])).toBe(
      "support · No member",
    );
  });
});

describe("chart", () => {
  it("adds each group's spend up by period, in the measure asked for, the most spent first", () => {
    const shaped = chart(
      report([
        { group: ["a"], period: 0, quantity: 10, microdollars: 100 },
        { group: ["a"], period: 1, meter: "calls", quantity: 1, microdollars: 50 },
        { group: ["b"], period: 1, quantity: 5, microdollars: 500, unpriced: 2 },
      ]),
      2,
      "dollars",
    );
    expect(shaped.groups.map(({ key, values, total }) => ({ key, values, total }))).toEqual([
      { key: ["b"], values: [0, 500], total: 500 },
      { key: ["a"], values: [100, 50], total: 150 },
    ]);
    expect(shaped.totals).toEqual([100, 550]);
    expect(shaped.unpriced).toEqual([{ meter: "tokens", quantity: 2 }]);
    expect(chart(report([{ group: ["a"], quantity: 7 }]), 1, "units").totals).toEqual([7]);
  });

  it("colors the groups that spent most, each its own color, and draws the rest as Other", () => {
    const rows = Array.from({ length: SERIES + 2 }, (_, index) => ({
      group: [`g${index}`],
      microdollars: 100 - index,
    }));
    const shaped = chart(report(rows), 1, "dollars");
    const colored = shaped.groups.slice(0, SERIES).map((group) => group.slot);
    expect(new Set(colored).size).toBe(SERIES);
    expect(shaped.groups.slice(SERIES).map((group) => group.slot)).toEqual([null, null]);
    expect(shaped.series.at(-1)).toEqual({
      key: null,
      id: "other",
      slot: null,
      values: [189],
      total: 189,
      unpriced: [],
    });
  });

  it("colors the leading groups in their names' order, and stacks them in their colors' order", () => {
    const slots = (spent: Record<string, number>) => {
      const shaped = chart(
        report(
          Object.entries(spent).map(([group, microdollars]) => ({ group: [group], microdollars })),
        ),
        1,
        "dollars",
      );
      return {
        slots: Object.fromEntries(
          shaped.groups.map((group) => [group.key?.[0] ?? "", group.slot] as const),
        ),
        stacked: shaped.series.map((series) => series.key?.[0]),
      };
    };
    const before = slots({ summarizer: 10, support: 5, nightly: 1 });
    expect(before).toEqual({
      slots: { summarizer: 1, support: 2, nightly: 0 },
      stacked: ["nightly", "summarizer", "support"],
    });
    // Whichever spends most, the same groups keep the same colors.
    expect(slots({ summarizer: 1, support: 5, nightly: 10 }).slots).toEqual(before.slots);
  });

  it("leaves out groups that spent nothing in the measure", () => {
    expect(chart(report([{ group: ["free"], quantity: 5 }]), 1, "dollars").groups).toEqual([]);
  });

  it("keeps groups with only units that had no price, last and with no color, in dollars", () => {
    const shaped = chart(
      report([
        { group: ["serp"], meter: "serp.searches", quantity: 107, unpriced: 107 },
        { group: ["tokens"], quantity: 10, microdollars: 100 },
        { group: ["tokens"], period: 1, quantity: 4, microdollars: 0, unpriced: 4 },
      ]),
      2,
      "dollars",
    );
    expect(
      shaped.groups.map(({ key, total, slot, unpriced }) => ({ key, total, slot, unpriced })),
    ).toEqual([
      { key: ["tokens"], total: 100, slot: 0, unpriced: [{ meter: "tokens", quantity: 4 }] },
      {
        key: ["serp"],
        total: 0,
        slot: null,
        unpriced: [{ meter: "serp.searches", quantity: 107 }],
      },
    ]);
    // The chart draws only what has dollars, with no Other for what has none.
    expect(shaped.series.map((series) => series.key)).toEqual([["tokens"]]);
    expect(shaped.unpriced).toEqual([
      { meter: "serp.searches", quantity: 107 },
      { meter: "tokens", quantity: 4 },
    ]);
    // In units, every unit counts, so nothing is left out.
    const units = chart(report([{ group: ["serp"], quantity: 107, unpriced: 107 }]), 1, "units");
    expect(units.groups.map(({ total, unpriced }) => ({ total, unpriced }))).toEqual([
      { total: 107, unpriced: [] },
    ]);
  });

  it("keeps each combination of two facets' values apart", () => {
    const shaped = chart(
      report([
        { group: ["summarizer", "ada"], microdollars: 10 },
        { group: ["summarizer", null], microdollars: 20 },
        { group: ["support", "ada"], microdollars: 5 },
      ]),
      1,
      "dollars",
    );
    expect(shaped.groups.map((group) => group.key)).toEqual([
      ["summarizer", null],
      ["summarizer", "ada"],
      ["support", "ada"],
    ]);
  });
});

describe("branches", () => {
  it("nests each group under its first value, the most spent first at each level", () => {
    const shaped = chart(
      report([
        { group: ["summarizer", "ada"], microdollars: 10 },
        { group: ["summarizer", "grace"], microdollars: 20 },
        { group: ["support", "ada"], microdollars: 25 },
        { group: [null, null], microdollars: 1 },
      ]),
      1,
      "dollars",
    );
    expect(
      branches(shaped.groups).map(({ value, total, groups }) => ({
        value,
        total,
        groups: groups.map((group) => group.key?.[1]),
      })),
    ).toEqual([
      { value: "summarizer", total: 30, groups: ["grace", "ada"] },
      { value: "support", total: 25, groups: ["ada"] },
      { value: null, total: 1, groups: [null] },
    ]);
  });

  it("adds up its groups' units with no price, by meter", () => {
    const shaped = chart(
      report([
        { group: ["search", "ada"], meter: "serp.searches", unpriced: 7 },
        { group: ["search", "grace"], meter: "serp.searches", unpriced: 3 },
        { group: ["search", "grace"], meter: "maps.lookups", unpriced: 2 },
      ]),
      1,
      "dollars",
    );
    expect(
      branches(shaped.groups).map(({ value, total, unpriced }) => ({ value, total, unpriced })),
    ).toEqual([
      {
        value: "search",
        total: 0,
        unpriced: [
          { meter: "maps.lookups", quantity: 2 },
          { meter: "serp.searches", quantity: 10 },
        ],
      },
    ]);
  });
});

describe("measures", () => {
  it("offers units only for spend on one meter", () => {
    expect(measures(report([{ meter: "tokens" }]))).toEqual(["dollars", "units"]);
    expect(measures(report([{ meter: "tokens" }, { meter: "calls" }]))).toEqual(["dollars"]);
  });

  it("reads in units where nothing has a price and it's all one meter, and in dollars otherwise", () => {
    const serp = { meter: "serp.searches", quantity: 107, unpriced: 107 };
    expect(naturalMeasure(report([serp]))).toBe("units");
    // Some of it priced: dollars, with the rest named beside them.
    expect(
      naturalMeasure(report([serp, { meter: "serp.searches", quantity: 2, microdollars: 5 }])),
    ).toBe("dollars");
    // Priced units whose dollars round to nothing are priced all the same.
    const sliver = { meter: "serp.searches", quantity: 2, unpriced: 1, microdollars: 0 };
    expect(naturalMeasure(report([sliver]))).toBe("dollars");
    expect(chart(report([sliver]), 1, "dollars").priced).toBe(true);
    expect(chart(report([serp]), 1, "dollars").priced).toBe(false);
    // Units of two meters don't add up.
    expect(naturalMeasure(report([serp, { meter: "maps.lookups", unpriced: 3 }]))).toBe("dollars");
    expect(naturalMeasure(report([]))).toBe("dollars");
  });
});

describe("niceCeiling", () => {
  it("rounds a scale's top up to 1, 2, 2.5, or 5 times a power of ten", () => {
    expect([1, 7, 13, 21, 240, 2_600, 9_000_000].map(niceCeiling)).toEqual([
      1, 10, 20, 25, 250, 5_000, 10_000_000,
    ]);
  });
});
