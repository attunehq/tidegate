import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { Price } from "../../src/model.ts";
import {
  ago,
  alertList,
  appRemoval,
  boundary,
  cadence,
  compact,
  cents,
  crowded,
  dollars,
  meterRemoval,
  price,
  resets,
  since,
  windowLength,
} from "./format.ts";

describe("windowLength", () => {
  it("names months and years as such", () => {
    expect(windowLength({ _tag: "Months", count: 1 })).toBe("Every month");
    expect(windowLength({ _tag: "Months", count: 3 })).toBe("Every 3 months");
    expect(windowLength({ _tag: "Months", count: 12 })).toBe("Every year");
    expect(windowLength({ _tag: "Months", count: 24 })).toBe("Every 2 years");
    expect(windowLength({ _tag: "Months", count: 18 })).toBe("Every 18 months");
  });

  it("names a duration in the largest unit that divides it", () => {
    expect(windowLength({ _tag: "Duration", milliseconds: 86_400_000 })).toBe("Every day");
    expect(windowLength({ _tag: "Duration", milliseconds: 7 * 86_400_000 })).toBe("Every week");
    expect(windowLength({ _tag: "Duration", milliseconds: 14 * 86_400_000 })).toBe("Every 2 weeks");
    expect(windowLength({ _tag: "Duration", milliseconds: 36 * 3_600_000 })).toBe("Every 36 hours");
    expect(windowLength({ _tag: "Duration", milliseconds: 90 * 60_000 })).toBe("Every 90 minutes");
    expect(windowLength({ _tag: "Duration", milliseconds: 1500 })).toBe("Every 1,500 milliseconds");
  });
});

describe("cadence", () => {
  const month = { _tag: "Months", count: 1 } as const;
  const day = { _tag: "Duration", milliseconds: 86_400_000 } as const;
  const week = { _tag: "Duration", milliseconds: 7 * 86_400_000 } as const;

  it("names the form's presets, wherever their anchor is", () => {
    expect(cadence({ length: month, anchor: Date.UTC(2026, 11, 1) })).toBe("Monthly");
    expect(cadence({ length: month, anchor: Date.UTC(2020, 1, 1) })).toBe("Monthly");
    // November 30, 2026 is a Monday.
    expect(cadence({ length: week, anchor: Date.UTC(2026, 10, 30) })).toBe("Weekly");
    expect(cadence({ length: day, anchor: Date.UTC(2026, 9, 1) })).toBe("Daily");
  });

  it("names hourly and yearly windows where they start on the hour and the year", () => {
    expect(
      cadence({ length: { _tag: "Duration", milliseconds: 3_600_000 }, anchor: 7_200_000 }),
    ).toBe("Hourly");
    expect(cadence({ length: { _tag: "Months", count: 12 }, anchor: Date.UTC(2027, 0, 1) })).toBe(
      "Yearly",
    );
  });

  it("says where other windows repeat from", () => {
    expect(cadence({ length: month, anchor: Date.UTC(2026, 11, 4) })).toBe(
      "Every month from Dec 4, 2026",
    );
    expect(cadence({ length: week, anchor: Date.UTC(2026, 11, 4) })).toBe(
      "Every week from Dec 4, 2026",
    );
    expect(cadence({ length: day, anchor: Date.UTC(2026, 9, 1, 9, 30) })).toBe(
      "Every day from Oct 1, 2026, 9:30 AM UTC",
    );
    expect(
      cadence({
        length: { _tag: "Duration", milliseconds: 3 * 86_400_000 },
        anchor: Date.UTC(2026, 9, 1),
      }),
    ).toBe("Every 3 days from Oct 1, 2026");
  });

  it("says that windows without an anchor start at the first reservation, never a calendar month alone", () => {
    expect(cadence({ length: month, anchor: null })).toBe("Every month from first reservation");
    expect(cadence({ length: day, anchor: null })).toBe("Every day from first reservation");
  });
});

describe("resets", () => {
  const start = Date.UTC(2026, 10, 1);
  const end = Date.UTC(2026, 11, 1);

  it("says how long is left within a day, and names the boundary further out", () => {
    expect(resets({ start, end }, Date.UTC(2026, 10, 19))).toBe("resets Dec 1, 2026");
    expect(resets({ start, end }, end - 5 * 3_600_000 - 1)).toBe("resets in 5 hours");
    expect(resets({ start, end }, end - 59 * 60_000)).toBe("resets in 59 minutes");
    expect(resets({ start, end }, end - 1_000)).toBe("resets in under a minute");
  });

  it("says nothing for a window shorter than an hour", () => {
    expect(resets({ start, end: start + 60_000 }, start)).toBeNull();
    expect(resets({ start, end: start + 3_600_000 }, start)).toBe("resets in 1 hour");
  });
});

describe("ago", () => {
  it("counts back from now in the largest whole unit, up to a week", () => {
    const now = Date.UTC(2026, 10, 19, 12);
    expect(ago(now - 20_000, now)).toBe("just now");
    expect(ago(now - 90_000, now)).toBe("1 minute ago");
    expect(ago(now - 5 * 3_600_000, now)).toBe("5 hours ago");
    expect(ago(now - 3 * 86_400_000, now)).toBe("3 days ago");
    expect(ago(now - 30 * 86_400_000, now)).toMatch(/^Oct 20, 2026, /);
  });
});

describe("compact", () => {
  it("is exact below a million, and cuts off after three digits from there", () => {
    expect(compact(0)).toBe("0");
    expect(compact(999_999)).toBe("999,999");
    expect(compact(1_000_000)).toBe("1M");
    expect(compact(19_400_000)).toBe("19.4M");
    expect(compact(399_999_999)).toBe("399M");
    expect(compact(1_234_567_890n)).toBe("1.23B");
  });
});

describe("boundary", () => {
  it("shows a window boundary in UTC, as the day alone at midnight", () => {
    expect(boundary(Date.UTC(2026, 9, 1))).toBe("Oct 1, 2026");
    expect(boundary(Date.UTC(2026, 9, 1, 9, 30))).toBe("Oct 1, 2026, 9:30 AM UTC");
  });
});

describe("cents", () => {
  it("shows dollars to the cent, cut off rather than rounded", () => {
    expect(cents(25_000_000)).toBe("$25.00");
    expect(cents(3_750_000)).toBe("$3.75");
    expect(cents(9_999_999)).toBe("$9.99");
    expect(cents(1_234_567_890)).toBe("$1,234.56");
    expect(cents(10_000)).toBe("$0.01");
    expect(cents(0)).toBe("$0.00");
    expect(cents(Number.MAX_SAFE_INTEGER)).toBe("$9,007,199,254.74");
  });

  it("shows spend under a cent as such, not as nothing", () => {
    expect(cents(1)).toBe("<$0.01");
    expect(cents(9_999)).toBe("<$0.01");
  });
});

describe("dollars", () => {
  it("shows cents, and finer only for an amount that needs it", () => {
    expect(dollars(25_000_000)).toBe("$25.00");
    expect(dollars(2_830)).toBe("$0.00283");
    expect(dollars(1)).toBe("$0.000001");
    expect(dollars(0)).toBe("$0.00");
    expect(dollars(Number.MAX_SAFE_INTEGER)).toBe("$9,007,199,254.740991");
  });
});

describe("price", () => {
  it("quotes a price per unit, or for a number of units", () => {
    expect(price({ microdollars: 20_000, units: 1 })).toBe("$0.02 each");
    expect(price({ microdollars: 2_500_000, units: 1_000_000 })).toBe("$2.50 per 1M");
    expect(price({ microdollars: 29_000_000, units: 10_000 })).toBe("$29.00 per 10,000");
    expect(price({ microdollars: 5_000_000, units: 2_500_000 })).toBe("$5.00 per 2,500,000");
  });
});

describe("since", () => {
  it("names when a price starts, and a price from the start as such", () => {
    expect(since(0)).toBe("from the start");
    expect(since(Date.UTC(2026, 9, 29))).toBe("from Oct 29, 2026");
  });
});

describe("appRemoval", () => {
  it("says how many budgets go with an app", () => {
    expect(appRemoval(0)).toBe("");
    expect(appRemoval(1)).toBe("This will also remove 1 budget.");
    expect(appRemoval(1_200)).toBe("This will also remove 1,200 budgets.");
  });
});

describe("meterRemoval", () => {
  it("says how many budgets and prices go with a meter", () => {
    expect(meterRemoval(0, 0)).toBe("");
    expect(meterRemoval(1, 0)).toBe("This will also remove 1 budget.");
    expect(meterRemoval(0, 1)).toBe("This will also remove 1 price.");
    expect(meterRemoval(3, 1)).toBe("This will also remove 3 budgets and 1 price.");
    expect(meterRemoval(1, 2)).toBe("This will also remove 1 budget and 2 prices.");
    expect(meterRemoval(0, 1_200)).toBe("This will also remove 1,200 prices.");
  });
});

describe("crowded", () => {
  it("says budgets past the limit above them compete for it, or that a lone one never binds", () => {
    expect(
      crowded(
        {
          each: { _tag: "Label", key: "kind" },
          values: ["background", "bulk"],
          together: 1_250n,
          limit: 1_000,
        },
        "units",
        null,
      ),
    ).toBe(
      "The sub-budgets by kind (background, bulk) total 1,250, exceeding this budget's 1,000 limit, so they compete for the same cap.",
    );
    expect(
      crowded(
        { each: { _tag: "Label", key: "kind" }, values: ["bulk"], together: 600n, limit: 500 },
        "units",
        null,
      ),
    ).toBe(
      "The sub-budget for kind=bulk allows 600, higher than this budget's 500 limit, so this budget will always hit its limit first.",
    );
  });

  it("names apps as apps, where the budgets within it are each one app's", () => {
    const each = { _tag: "App" } as const;
    expect(
      crowded({ each, values: ["nudge", "tuna"], together: 1_250n, limit: 1_000 }, "units", null),
    ).toBe(
      "The sub-budgets by app (nudge, tuna) total 1,250, exceeding this budget's 1,000 limit, so they compete for the same cap.",
    );
    expect(crowded({ each, values: ["nudge"], together: 600n, limit: 500 }, "units", null)).toBe(
      "The sub-budget for app nudge allows 600, higher than this budget's 500 limit, so this budget will always hit its limit first.",
    );
  });

  it("names environments as environments, where the budgets within it are each one's", () => {
    const each = { _tag: "Environment" } as const;
    expect(
      crowded(
        { each, values: ["production", "staging"], together: 1_250n, limit: 1_000 },
        "units",
        null,
      ),
    ).toBe(
      "The sub-budgets by environment (production, staging) total 1,250, exceeding this budget's 1,000 limit, so they compete for the same cap.",
    );
    expect(crowded({ each, values: ["staging"], together: 600n, limit: 500 }, "units", null)).toBe(
      "The sub-budget for environment staging allows 600, higher than this budget's 500 limit, so this budget will always hit its limit first.",
    );
  });

  it("adds what those limits cost at the meter's price now", () => {
    const perMillion = Schema.decodeUnknownSync(Price)({
      meter: "tokens",
      startsAt: 0,
      microdollars: 2_500_000,
      units: 1_000_000,
    });
    expect(
      crowded(
        {
          each: { _tag: "Label", key: "kind" },
          values: ["bulk", "interactive"],
          together: 500_000_000n,
          limit: 400_000_000,
        },
        "units",
        perMillion,
      ),
    ).toBe(
      "The sub-budgets by kind (bulk, interactive) total $1,250.00 (500M), exceeding this budget's $1,000.00 (400M) limit, so they compete for the same cap.",
    );
  });

  it("speaks dollars alone for a budget in micro-dollars", () => {
    expect(
      crowded(
        { each: { _tag: "App" }, values: ["nudge"], together: 60_000_000n, limit: 50_000_000 },
        "microdollars",
        null,
      ),
    ).toBe(
      "The sub-budget for app nudge allows $60.00, higher than this budget's $50.00 limit, so this budget will always hit its limit first.",
    );
  });
});

describe("alertList", () => {
  it("names each alert by what it watches, in a sentence", () => {
    expect(
      alertList([
        { kind: "spent", percent: 80 },
        { kind: "spent", percent: 100 },
        { kind: "pace", percent: 120 },
      ]),
    ).toBe("80% spent, 100% spent, and on pace for 120%");
    expect(alertList([{ kind: "pace", percent: 100 }])).toBe("on pace for 100%");
    expect(alertList([])).toBe("none");
  });
});
