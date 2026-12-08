import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { BudgetDefinition, MeterId, type SpendReport, type SpendRow } from "../../src/model.ts";
import { mostSpent, spentQuery } from "./already-spent.ts";

/** Friday, December 4, 2026, 3:30 PM UTC. */
const NOW = Date.UTC(2026, 11, 4, 15, 30);

function budget(fields: Record<string, unknown> = {}): BudgetDefinition {
  return Schema.decodeUnknownSync(BudgetDefinition)({
    id: "openai-monthly",
    name: "OpenAI monthly",
    meters: ["gpt.input", "gpt.output"],
    unit: "microdollars",
    limit: 1_000_000_000,
    app: null,
    environment: null,
    labels: {},
    splitBy: [],
    window: { length: { _tag: "Months", count: 1 }, anchor: Date.UTC(2026, 11, 1) },
    ...fields,
  });
}

function report(rows: Array<Partial<SpendRow>>): SpendReport {
  return {
    rows: rows.map((row) => ({
      group: [],
      period: 0,
      quantity: 0,
      microdollars: 0,
      unpriced: 0,
      ...row,
      meter: MeterId.make("gpt.input"),
    })),
    labelKeys: [],
    keptSince: null,
  };
}

describe("spentQuery", () => {
  it("asks for the current window, over the budget's meters, narrowed as it is", () => {
    const asked = spentQuery(
      budget({
        app: "summarizer",
        environment: "staging",
        labels: { feature: "digest" },
        splitBy: ["user"],
      }),
      NOW,
    );
    expect(asked?.window).toEqual({ start: Date.UTC(2026, 11, 1), end: Date.UTC(2027, 0, 1) });
    expect(asked?.query).toEqual({
      boundaries: [Date.UTC(2026, 11, 1), Date.UTC(2027, 0, 1)],
      filter: {
        meters: ["gpt.input", "gpt.output"],
        apps: ["summarizer"],
        environments: ["staging"],
        labels: { feature: ["digest"] },
      },
      groupBy: [{ _tag: "Label", key: "user" }],
    });
  });

  it("leaves out what the budget doesn't narrow by", () => {
    expect(spentQuery(budget(), NOW)?.query.filter).toEqual({
      meters: ["gpt.input", "gpt.output"],
    });
  });

  it("asks nothing of a budget that counts from its first reservation", () => {
    const length = { _tag: "Months", count: 1 };
    expect(spentQuery(budget({ window: { length, anchor: null } }), NOW)).toBeNull();
  });

  it("asks from 1970 for a window that starts before, and nothing for one past 9999", () => {
    const century = { _tag: "Months", count: 1200 };
    const asked = spentQuery(
      budget({ window: { length: century, anchor: Date.UTC(2027, 0, 1) } }),
      NOW,
    );
    expect(asked?.window.start).toBe(Date.UTC(1927, 0, 1));
    expect(asked?.query.boundaries).toEqual([0, Date.UTC(2027, 0, 1)]);
    const late = budget({ window: { length: century, anchor: Date.UTC(9999, 0, 1) } });
    expect(spentQuery(late, Date.UTC(9999, 6, 1))).toBeNull();
  });

  it("finds the window that holds now from an anchor in the past or the future", () => {
    const day = { _tag: "Duration", milliseconds: 86_400_000 };
    const later = Date.UTC(2026, 11, 20, 6);
    expect(spentQuery(budget({ window: { length: day, anchor: later } }), NOW)?.window).toEqual({
      start: Date.UTC(2026, 11, 4, 6),
      end: Date.UTC(2026, 11, 5, 6),
    });
  });
});

describe("mostSpent", () => {
  it("adds up every meter's dollars for a budget without a split", () => {
    const rows = report([{ microdollars: 300 }, { microdollars: 500, quantity: 9 }]);
    expect(mostSpent(rows, budget())).toBe(800);
  });

  it("counts units for a budget in units, priced or not", () => {
    const rows = report([{ quantity: 40, microdollars: 0, unpriced: 40 }, { quantity: 2 }]);
    expect(mostSpent(rows, budget({ meters: ["gpt.input"], unit: "units", limit: 100 }))).toBe(42);
  });

  it("is the most one split holds, leaving out reservations without the split label", () => {
    const rows = report([
      { group: ["ada"], microdollars: 100 },
      { group: ["grace"], microdollars: 150 },
      { group: ["ada"], microdollars: 100 },
      { group: [null], microdollars: 900 },
    ]);
    expect(mostSpent(rows, budget({ splitBy: ["user"] }))).toBe(200);
  });

  it("holds any number of splits", () => {
    const many = report(
      Array.from({ length: 200_000 }, (_, index) => ({
        group: [`u${index}`],
        microdollars: index,
      })),
    );
    expect(mostSpent(many, budget({ splitBy: ["user"] }))).toBe(199_999);
  });

  it("is nothing for nothing spent", () => {
    expect(mostSpent(report([]), budget())).toBe(0);
  });
});
