import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { BudgetDefinition, type BudgetState, MeterDefinition, MeterId } from "../../src/model.ts";
import {
  type BudgetNode,
  byVendor,
  crowding,
  meterAnchors,
  sectionMeters,
  sectionSpend,
} from "./budget-tree.ts";

/** When budgets without an anchor of their own first reserved, unless a test says otherwise. */
const OCTOBER = Date.UTC(2026, 9, 1);

const DAY = { _tag: "Duration", milliseconds: 86_400_000 } as const;
const MONTH = { _tag: "Months", count: 1 } as const;

function meter(id: string, vendor: string) {
  return Schema.decodeUnknownSync(MeterDefinition)({ id, vendor, vendorMeter: id });
}

/**
 * A budget with no spend, on `openai` in its units unless it names a `meter`, or `meters` in
 * micro-dollars, monthly from its first use, which was in `OCTOBER` unless `startedAt` says
 * otherwise.
 */
function budget(fields: {
  id: string;
  /** Its name, or its id. */
  name?: string;
  limit?: number;
  meter?: string;
  meters?: string[];
  app?: string;
  environment?: string;
  labels?: Record<string, string>;
  splitBy?: string[];
  length?: typeof DAY | typeof MONTH;
  anchor?: number | null;
  startedAt?: number | null;
}): BudgetState {
  const definition = Schema.decodeUnknownSync(BudgetDefinition)({
    id: fields.id,
    name: fields.name ?? fields.id,
    ...(fields.meters === undefined
      ? { meters: [fields.meter ?? "openai"], unit: "units" }
      : { meters: fields.meters, unit: "microdollars" }),
    limit: fields.limit ?? 1000,
    app: fields.app ?? null,
    environment: fields.environment ?? null,
    labels: fields.labels ?? {},
    splitBy: fields.splitBy ?? [],
    window: { length: fields.length ?? MONTH, anchor: fields.anchor ?? null },
  });
  const anchor =
    definition.window.anchor ?? (fields.startedAt === undefined ? OCTOBER : fields.startedAt);
  return {
    definition,
    status: "active",
    alerts: [],
    window: null,
    anchor,
    limitMicrodollars: null,
    spend: [],
    splits: 0,
    total: { quantity: 0, microdollars: 0, unpriced: 0 },
  };
}

/** The ids of the meters a group of budgets counts. */
function ids(group: { readonly meters: readonly { readonly id: string }[] }): string[] {
  return group.meters.map((each) => each.id);
}

/** A tree as ids: each budget's, then those of the budgets under it. */
type Shape = [string, Shape[]];
function shape(node: BudgetNode): Shape {
  return [node.budget.definition.id, node.children.map(shape)];
}

describe("byVendor", () => {
  it("nests each budget under the narrowest budget that counts everything it counts", () => {
    const [openai] = byVendor(
      [meter("openai", "openai")],
      [
        budget({ id: "monthly" }),
        budget({ id: "bulk", labels: { kind: "bulk" } }),
        budget({ id: "interactive", labels: { kind: "interactive" } }),
        // Within both bulk and each user, which are as narrow: under the first by id.
        budget({ id: "bulk-user", labels: { kind: "bulk" }, splitBy: ["user"] }),
        budget({ id: "user", splitBy: ["user"] }),
        // Windows of another length limit other spans of time, so it nests under nothing.
        budget({ id: "daily", length: DAY, labels: { kind: "bulk" } }),
        // Windows that start elsewhere still limit spans of the same length.
        budget({ id: "anchored", labels: { kind: "background" }, anchor: Date.UTC(2026, 9, 1) }),
      ],
    );
    expect(openai?.groups.map((each) => each.roots.map(shape))).toEqual([
      [
        ["daily", []],
        [
          "monthly",
          [
            ["anchored", []],
            ["bulk", [["bulk-user", []]]],
            ["interactive", []],
            ["user", []],
          ],
        ],
      ],
    ]);
  });

  it("nests only budgets on the same meter, whose labels and split keys it has", () => {
    const [openai] = byVendor(
      [meter("openai", "openai"), meter("openai-tokens", "openai")],
      [
        budget({ id: "sorted", labels: { service: "sorted" } }),
        budget({ id: "resorted-bulk", labels: { service: "resorted", kind: "bulk" } }),
        budget({
          id: "tokens",
          meter: "openai-tokens",
          labels: { service: "sorted", kind: "bulk" },
        }),
        budget({ id: "by-user", splitBy: ["user"] }),
        budget({ id: "by-member", labels: { service: "sorted" }, splitBy: ["member"] }),
      ],
    );
    expect(openai?.groups.map((each) => [each.meters[0]?.id, each.roots.map(shape)])).toEqual([
      [
        "openai",
        [
          ["by-user", []],
          ["resorted-bulk", []],
          ["sorted", [["by-member", []]]],
        ],
      ],
      ["openai-tokens", [["tokens", []]]],
    ]);
  });

  it("nests an app's budget under the organization's, and never under another app's", () => {
    const [openai] = byVendor(
      [meter("openai", "openai")],
      [
        budget({ id: "everyone" }),
        budget({ id: "nudge", app: "nudge" }),
        budget({ id: "nudge-bulk", app: "nudge", labels: { kind: "bulk" } }),
        budget({ id: "tuna-bulk", app: "tuna", labels: { kind: "bulk" } }),
        // The only narrower budget above it is another app's, which counts none of what it counts.
        budget({ id: "tuna-user", app: "tuna", splitBy: ["user"] }),
        // As narrow as an app's own, so the app's bulk budget sits under the first by id.
        budget({ id: "bulk", labels: { kind: "bulk" } }),
      ],
    );
    expect(openai?.groups.map((each) => each.roots.map(shape))).toEqual([
      [
        [
          "everyone",
          [
            [
              "bulk",
              [
                ["nudge-bulk", []],
                ["tuna-bulk", []],
              ],
            ],
            ["nudge", []],
            ["tuna-user", []],
          ],
        ],
      ],
    ]);
  });

  it("nests an environment's budget under every environment's, and never under another's", () => {
    const [openai] = byVendor(
      [meter("openai", "openai")],
      [
        budget({ id: "everywhere" }),
        budget({ id: "staging", environment: "staging" }),
        budget({ id: "staging-user", environment: "staging", splitBy: ["user"] }),
        budget({ id: "production-user", environment: "production", splitBy: ["user"] }),
        // One app's in one environment is within both the app's and the environment's.
        budget({ id: "nudge", app: "nudge" }),
        budget({ id: "nudge-staging", app: "nudge", environment: "staging" }),
      ],
    );
    expect(openai?.groups.map((each) => each.roots.map(shape))).toEqual([
      [
        [
          "everywhere",
          [
            ["nudge", [["nudge-staging", []]]],
            ["production-user", []],
            ["staging", [["staging-user", []]]],
          ],
        ],
      ],
    ]);
  });

  it("orders siblings by name, ignoring case, then by id", () => {
    const vendors = byVendor(
      [meter("openai", "openai")],
      [
        budget({ id: "bgt_a", name: "Zeta" }),
        budget({ id: "bgt_d", name: "beta" }),
        budget({ id: "bgt_c", name: "Alpha" }),
        budget({ id: "bgt_b", name: "alpha" }),
      ],
    );
    expect(vendors[0]?.groups[0]?.roots.map((root) => root.budget.definition.id)).toEqual([
      "bgt_b",
      "bgt_c",
      "bgt_d",
      "bgt_a",
    ]);
  });

  it("groups meters by vendor, by name, and leaves out meters without budgets", () => {
    const vendors = byVendor(
      [meter("pipedream", "pipedream"), meter("maps", "google"), meter("autocomplete", "google")],
      [budget({ id: "credits", meter: "pipedream" }), budget({ id: "maps-daily", meter: "maps" })],
    );
    expect(vendors.map((each) => [each.vendor, each.groups.map(ids)])).toEqual([
      ["google", [["maps"]]],
      ["pipedream", [["pipedream"]]],
    ]);
  });

  it("groups budgets over several meters by them: first across vendors, then first in a vendor", () => {
    const vendors = byVendor(
      [meter("input", "openai"), meter("output", "openai"), meter("credits", "pipedream")],
      [
        budget({ id: "everything", meters: ["input", "output", "credits"] }),
        budget({ id: "openai-all", meters: ["output", "input"] }),
        budget({ id: "openai-bulk", meters: ["input", "output"], labels: { kind: "bulk" } }),
        budget({ id: "input-tokens", meter: "input" }),
        // In dollars, on one meter: in its group, apart from the budgets in its units.
        budget({ id: "input-dollars", meters: ["input"] }),
        budget({ id: "input-dollars-bulk", meters: ["input"], labels: { kind: "bulk" } }),
        budget({ id: "input-tokens-bulk", meter: "input", labels: { kind: "bulk" } }),
      ],
    );
    expect(
      vendors.map((each) => [
        each.vendor,
        each.groups.map((group) => [ids(group), group.roots.map(shape)]),
      ]),
    ).toEqual([
      [null, [[["credits", "input", "output"], [["everything", []]]]]],
      [
        "openai",
        [
          [["input", "output"], [["openai-all", [["openai-bulk", []]]]]],
          [
            ["input"],
            [
              ["input-tokens", [["input-tokens-bulk", []]]],
              ["input-dollars", [["input-dollars-bulk", []]]],
            ],
          ],
        ],
      ],
    ]);
  });
});

describe("meterAnchors", () => {
  it("lands a meter's link on the narrowest group that counts it", () => {
    const vendors = byVendor(
      [meter("input", "openai"), meter("output", "openai"), meter("credits", "pipedream")],
      [
        budget({ id: "everything", meters: ["input", "output", "credits"] }),
        budget({ id: "openai-all", meters: ["input", "output"] }),
        budget({ id: "input-tokens", meter: "input" }),
      ],
    );
    const anchors = meterAnchors(vendors);
    expect(
      vendors.flatMap((vendor) => vendor.groups.map((group) => [ids(group), anchors.get(group)])),
    ).toEqual([
      [["credits", "input", "output"], ["credits"]],
      [["input", "output"], ["output"]],
      [["input"], ["input"]],
    ]);
  });
});

/** The crowding of the first of `budgets`, among them all. */
function crowdingOf([broad, ...rest]: BudgetState[]) {
  if (broad === undefined) throw new Error("no budgets");
  return crowding(broad, [broad, ...rest]);
}

describe("sectionSpend", () => {
  const meters = [
    meter("gpt-in", "openai"),
    meter("gpt-out", "openai"),
    meter("claude-in", "anthropic"),
    meter("claude-out", "anthropic"),
    meter("searches", "serpapi"),
  ];
  /** A month's spend on one meter, as a report that doesn't group returns it. */
  const row = (id: string, microdollars: number, unpriced = 0) => ({
    group: [],
    period: 0,
    meter: MeterId.make(id),
    quantity: microdollars + unpriced,
    microdollars,
    unpriced,
  });
  const sections = byVendor(meters, [
    budget({ id: "everything", meters: ["gpt-in", "claude-in"] }),
    budget({ id: "gpt-in", meter: "gpt-in" }),
    budget({ id: "claude", meters: ["claude-in", "claude-out"] }),
  ]);

  it("adds up a vendor's spend on every one of its meters, budgeted or not", () => {
    const spent = sectionSpend(sections, meters, [
      row("gpt-in", 1_000_000),
      row("gpt-out", 2_500_000),
      row("claude-in", 4_000_000),
      row("searches", 9_000_000, 30),
    ]);
    expect(sections.map((each) => each.vendor)).toEqual([null, "anthropic", "openai"]);
    expect(spent.get("openai")).toEqual({ microdollars: 3_500_000, unpriced: false });
    expect(spent.get("anthropic")).toEqual({ microdollars: 4_000_000, unpriced: false });
    // Across vendors: only the meters its budgets count.
    expect(spent.get(null)).toEqual({ microdollars: 5_000_000, unpriced: false });
    // A vendor without budgets has no section to add up.
    expect(spent.has("serpapi")).toBe(false);
  });

  it("says when some of a section's spend had no price", () => {
    const spent = sectionSpend(sections, meters, [row("claude-out", 0, 12)]);
    expect(spent.get("anthropic")).toEqual({ microdollars: 0, unpriced: true });
    expect(spent.get("openai")).toEqual({ microdollars: 0, unpriced: false });
  });

  it("names the meters each section adds up, once each, by id", () => {
    expect(sections.map((each) => sectionMeters(each, meters))).toEqual([
      ["claude-in", "gpt-in"],
      ["claude-in", "claude-out"],
      ["gpt-in", "gpt-out"],
    ]);
  });
});

describe("crowding", () => {
  it("adds up the budgets on each value of one label, past the limit above them", () => {
    expect(
      crowdingOf([
        budget({ id: "all", limit: 1000 }),
        budget({ id: "bulk", limit: 500, labels: { kind: "bulk" } }),
        budget({ id: "background", limit: 250, labels: { kind: "background" } }),
        budget({ id: "interactive", limit: 300, labels: { kind: "interactive" } }),
        // A split counts apart what the budget above counts together, so it isn't added.
        budget({ id: "user", limit: 900, splitBy: ["user"] }),
      ]),
    ).toEqual([
      {
        each: { _tag: "Label", key: "kind" },
        values: ["background", "bulk", "interactive"],
        together: 1050n,
        limit: 1000,
      },
    ]);
  });

  it("adds up the budgets that are each one app's, apart from those on a label", () => {
    expect(
      crowdingOf([
        budget({ id: "everyone", limit: 1000 }),
        budget({ id: "nudge", limit: 600, app: "nudge" }),
        budget({ id: "nudge-tight", limit: 500, app: "nudge" }),
        budget({ id: "tuna", limit: 501, app: "tuna" }),
        // One app's and one label's at once counts less than either, so it is added to neither.
        budget({ id: "sorted-bulk", limit: 900, app: "sorted", labels: { kind: "bulk" } }),
        // A label named `app` is a label, not an app.
        budget({ id: "labeled", limit: 1001, labels: { app: "nudge" } }),
      ]),
    ).toEqual([
      { each: { _tag: "App" }, values: ["nudge", "tuna"], together: 1001n, limit: 1000 },
      { each: { _tag: "Label", key: "app" }, values: ["nudge"], together: 1001n, limit: 1000 },
    ]);
    // Within one app's budget, its narrower budgets are on labels alone.
    expect(
      crowdingOf([
        budget({ id: "nudge", limit: 600, app: "nudge" }),
        budget({ id: "nudge-bulk", limit: 601, app: "nudge", labels: { kind: "bulk" } }),
        budget({ id: "tuna", limit: 5000, app: "tuna" }),
      ]),
    ).toEqual([
      { each: { _tag: "Label", key: "kind" }, values: ["bulk"], together: 601n, limit: 600 },
    ]);
  });

  it("adds up the budgets that are each one environment's, apart from apps' and labels'", () => {
    expect(
      crowdingOf([
        budget({ id: "everywhere", limit: 1000 }),
        budget({ id: "production", limit: 900, environment: "production" }),
        budget({ id: "staging", limit: 200, environment: "staging" }),
        budget({ id: "nudge", limit: 100, app: "nudge" }),
        // One app's in one environment counts less than either, so it is added to neither.
        budget({ id: "nudge-dev", limit: 900, app: "nudge", environment: "development" }),
      ]),
    ).toEqual([
      {
        each: { _tag: "Environment" },
        values: ["production", "staging"],
        together: 1100n,
        limit: 1000,
      },
    ]);
  });

  it("finds nothing when they fit, exactly or with room", () => {
    expect(
      crowdingOf([
        budget({ id: "all", limit: 1000 }),
        budget({ id: "bulk", limit: 500, labels: { kind: "bulk" } }),
        budget({ id: "background", limit: 500, labels: { kind: "background" } }),
      ]),
    ).toEqual([]);
  });

  it("counts a value once, at its tightest limit, and compares split budgets per value", () => {
    expect(
      crowdingOf([
        budget({ id: "user", limit: 50, splitBy: ["user"] }),
        budget({ id: "user-bulk", limit: 40, labels: { kind: "bulk" }, splitBy: ["user"] }),
        budget({ id: "user-bulk-tight", limit: 20, labels: { kind: "bulk" }, splitBy: ["user"] }),
        budget({ id: "user-batch", limit: 31, labels: { kind: "batch" }, splitBy: ["user"] }),
      ]),
    ).toEqual([
      { each: { _tag: "Label", key: "kind" }, values: ["batch", "bulk"], together: 51n, limit: 50 },
    ]);
  });

  it("counts every budget within it, wherever the page draws them", () => {
    const budgets = [
      budget({ id: "a-loose", limit: 1000 }),
      budget({ id: "z-tight", limit: 10 }),
      budget({ id: "bulk", limit: 50, labels: { kind: "bulk" } }),
      budget({ id: "interactive", limit: 50, labels: { kind: "interactive" } }),
    ];
    // Drawn under a-loose, the first by id, but within z-tight too.
    const [loose, tight] =
      byVendor([meter("openai", "openai")], budgets)[0]?.groups[0]?.roots ?? [];
    expect(loose?.children.map((child) => child.budget.definition.id)).toEqual([
      "bulk",
      "interactive",
    ]);
    expect(loose?.crowding).toEqual([]);
    expect(tight?.crowding).toEqual([
      {
        each: { _tag: "Label", key: "kind" },
        values: ["bulk", "interactive"],
        together: 100n,
        limit: 10,
      },
    ]);
  });

  it("leaves out values of a key the budget above splits by, which each have its whole limit", () => {
    expect(
      crowdingOf([
        budget({ id: "user", limit: 50, splitBy: ["user"] }),
        budget({ id: "alice", limit: 40, labels: { user: "alice" }, splitBy: ["user"] }),
        budget({ id: "bob", limit: 40, labels: { user: "bob" }, splitBy: ["user"] }),
      ]),
    ).toEqual([]);
  });

  it("compares budgets whose anchors are whole windows apart, which share their windows", () => {
    expect(
      crowdingOf([
        budget({ id: "all", limit: 50, length: DAY, anchor: Date.UTC(2026, 9, 1) }),
        budget({
          id: "bulk",
          limit: 60,
          length: DAY,
          labels: { kind: "bulk" },
          anchor: Date.UTC(2026, 9, 2),
        }),
      ]),
    ).toEqual([
      { each: { _tag: "Label", key: "kind" }, values: ["bulk"], together: 60n, limit: 50 },
    ]);
  });

  it("leaves out budgets whose windows aren't the ones above, which count other spans", () => {
    const midnight = Date.UTC(2026, 9, 29);
    expect(
      crowdingOf([
        budget({ id: "all", limit: 500, length: DAY, anchor: midnight }),
        // Resets at noon, so it can run out while the budget above has room.
        budget({
          id: "noon",
          limit: 600,
          length: DAY,
          labels: { kind: "bulk" },
          anchor: midnight + 12 * 3_600_000,
        }),
        // Starts its windows at its next reservation, which may come at any time.
        budget({
          id: "later",
          limit: 600,
          length: DAY,
          labels: { kind: "batch" },
          startedAt: null,
        }),
      ]),
    ).toEqual([]);
  });

  it("finds a lone budget past the limit above it, and sums past the largest safe integer", () => {
    expect(
      crowdingOf([
        budget({ id: "all", limit: 500 }),
        budget({ id: "bulk", limit: 600, labels: { kind: "bulk" } }),
      ]),
    ).toEqual([
      { each: { _tag: "Label", key: "kind" }, values: ["bulk"], together: 600n, limit: 500 },
    ]);
    const max = Number.MAX_SAFE_INTEGER;
    expect(
      crowdingOf([
        budget({ id: "all", limit: max }),
        budget({ id: "a", limit: max, labels: { kind: "a" } }),
        budget({ id: "b", limit: 1, labels: { kind: "b" } }),
      ]),
    ).toEqual([
      {
        each: { _tag: "Label", key: "kind" },
        values: ["a", "b"],
        together: BigInt(max) + 1n,
        limit: max,
      },
    ]);
  });
});
