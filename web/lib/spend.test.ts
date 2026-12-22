import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { BudgetState } from "../../src/model.ts";
import {
  budgetPace,
  concern,
  concerning,
  fill,
  fullest,
  level,
  mayBeMore,
  pace,
  percent,
} from "./spend.ts";

describe("level", () => {
  it("is worth a look from four fifths of the limit, and to fix from the limit itself", () => {
    expect(level(0, 100, null)).toBe("fine");
    expect(level(79, 100, null)).toBe("fine");
    expect(level(80, 100, null)).toBe("look");
    expect(level(99, 100, null)).toBe("look");
    expect(level(100, 100, null)).toBe("fix");
    expect(level(101, 100, null)).toBe("fix");
  });

  it("is to fix, however little is spent, where its pace reaches the limit first", () => {
    expect(level(30, 100, { projected: 120, runsOutAt: 900 })).toBe("fix");
    expect(level(30, 100, { projected: 95, runsOutAt: null })).toBe("fine");
  });

  it("holds a limit of zero to nothing at all", () => {
    expect(level(0, 0, null)).toBe("fine");
    expect(level(1, 0, null)).toBe("fix");
  });
});

describe("pace", () => {
  const window = { start: 0, end: 1000 };

  it("projects the window's spend at its rate so far", () => {
    expect(pace(20, 100, window, 250)).toEqual({ projected: 80, runsOutAt: null });
  });

  it("says when a pace past the limit reaches it", () => {
    expect(pace(50, 100, window, 250)).toEqual({ projected: 200, runsOutAt: 500 });
  });

  it("says nothing before a tenth of the window, or of spend already at its limit", () => {
    expect(pace(5, 100, window, 50)).toBeNull();
    expect(pace(100, 100, window, 500)).toBeNull();
    expect(pace(5, 100, null, 500)).toBeNull();
  });
});

describe("percent", () => {
  it("reads 100 only for spend exactly at its limit", () => {
    expect(percent(0, 400)).toBe(0);
    expect(percent(326, 400)).toBe(81);
    expect(percent(399, 400)).toBe(99);
    expect(percent(400, 400)).toBe(100);
    expect(percent(401, 400)).toBe(101);
    expect(percent(10_850, 10_000)).toBe(109);
  });

  it("is exact where a ratio of doubles isn't", () => {
    // 29 / 100 * 100 is 28.999999999999996 in doubles.
    expect(percent(29, 100)).toBe(29);
    expect(percent(Number.MAX_SAFE_INTEGER - 1, Number.MAX_SAFE_INTEGER)).toBe(99);
  });

  it("is no share of a limit of zero", () => {
    expect(percent(0, 0)).toBeNull();
    expect(percent(5, 0)).toBeNull();
  });
});

describe("fill", () => {
  it("runs from empty to the limit, and no further", () => {
    expect(fill(0, 100)).toBe(0);
    expect(fill(25, 100)).toBe(0.25);
    expect(fill(250, 100)).toBe(1);
    expect(fill(0, 0)).toBe(0);
    expect(fill(1, 0)).toBe(1);
  });
});

function budget(
  id: string,
  limit: number,
  spend: readonly (readonly [Readonly<Record<string, string>>, number])[],
  status = "active",
  splits = spend.length,
): BudgetState {
  const splitBy = Object.keys(spend[0]?.[0] ?? {});
  return Schema.decodeUnknownSync(BudgetState)({
    status,
    alerts: [],
    definition: {
      id,
      name: id,
      meters: ["tokens"],
      unit: "units",
      limit,
      labels: {},
      splitBy,
      window: { length: { _tag: "Months", count: 1 }, anchor: 0 },
    },
    window: { start: 0, end: 1000 },
    anchor: 0,
    limitMicrodollars: null,
    spend: spend.map(([split, quantity]) => ({ split, quantity, microdollars: 0, unpriced: 0 })),
    splits,
    total: {
      quantity: spend.reduce((sum, [, quantity]) => sum + quantity, 0),
      microdollars: 0,
      unpriced: 0,
    },
  });
}

describe("fullest", () => {
  it("is the split that has spent the most", () => {
    const each = budget("each", 100, [
      [{ user: "alice" }, 40],
      [{ user: "bob" }, 97],
    ]);
    expect(fullest(each)?.split).toEqual({ user: "bob" });
    expect(fullest(budget("unspent", 100, []))).toBeUndefined();
  });
});

describe("mayBeMore", () => {
  const shown = [
    [{ user: "alice" }, 120],
    [{ user: "bob" }, 97],
  ] as const;

  it("is so of a count of every value shown, where the state leaves out others", () => {
    expect(mayBeMore(budget("each", 100, shown, "active", 5), 2)).toBe(true);
    expect(mayBeMore(budget("each", 100, shown, "active", 5), 1)).toBe(false);
    expect(mayBeMore(budget("each", 100, shown), 2)).toBe(false);
  });
});

describe("budgetPace", () => {
  it("is an active budget's pace in its window", () => {
    expect(budgetPace(budget("each", 100, [[{}, 20]]), 20, 250)).toEqual({
      projected: 80,
      runsOutAt: null,
    });
  });

  it("says nothing of a budget whose spend has stopped counting", () => {
    expect(budgetPace(budget("frozen", 100, [[{}, 20]], "frozen"), 20, 250)).toBeNull();
    expect(budgetPace(budget("archived", 100, [[{}, 20]], "archived"), 20, 250)).toBeNull();
  });
});

describe("concern", () => {
  it("is nothing for a budget well within its limit and its pace", () => {
    expect(concern(budget("quiet", 100, [[{}, 10]]), 500)).toBeNull();
    expect(concern(budget("unspent", 100, []), 500)).toBeNull();
  });

  it("is its spend at or past the limit before its pace, and its pace before 80%", () => {
    expect(concern(budget("over", 100, [[{}, 109]]), 500)?.kind).toBe("over");
    expect(concern(budget("at", 100, [[{}, 100]]), 500)?.kind).toBe("over");
    expect(concern(budget("racing", 100, [[{}, 85]]), 500)).toEqual({
      kind: "runs-out",
      row: { split: {}, quantity: 85, microdollars: 0, unpriced: 0 },
      at: (500 * 100) / 85,
      splits: 1,
    });
    // Near the end of its window, 85% finishes well within it, but is still worth a look.
    expect(concern(budget("late", 100, [[{}, 85]]), 950)?.kind).toBe("look");
  });

  it("is frozen for a frozen budget, whatever its spend, and nothing for an archived one", () => {
    expect(concern(budget("stopped", 100, [[{}, 109]], "frozen"), 500)).toEqual({
      kind: "frozen",
    });
    expect(concern(budget("shelved", 100, [[{}, 109]], "archived"), 500)).toBeNull();
  });

  it("is the most urgent split's, counting the splits that share it", () => {
    const each = budget("each", 100, [
      [{ user: "alice" }, 60],
      [{ user: "bob" }, 70],
      [{ user: "carol" }, 10],
    ]);
    const item = concern(each, 500);
    expect(item?.kind).toBe("runs-out");
    expect(item !== null && "row" in item ? [item.row.split, item.splits] : null).toEqual([
      { user: "bob" },
      2,
    ]);
  });
});

describe("concerning", () => {
  it("lists budgets at their limit, then running out, then frozen, then past 80%", () => {
    const list = concerning(
      [
        budget("quiet", 100, [[{}, 10]]),
        budget("look", 100, [[{}, 85]]),
        budget("frozen", 100, [], "frozen"),
        budget("slow", 100, [[{}, 92]]),
        budget("fast", 100, [[{}, 95]]),
        budget("over", 100, [[{}, 104]]),
        budget("further", 100, [[{}, 120]]),
      ],
      // Late enough that 85% finishes within its limit, and 92% and 95% don't.
      900,
    );
    expect(list.map((each) => each.budget.definition.id)).toEqual([
      "further",
      "over",
      "fast",
      "slow",
      "frozen",
      "look",
    ]);
  });
});
