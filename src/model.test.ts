import { Option, Schema } from "effect";
import { describe, expect, it } from "vitest";
import {
  Actor,
  BudgetDefinition,
  BudgetName,
  Change,
  MAX_LABELS,
  NewBudget,
  SpendQuery,
} from "./model.ts";

const hour = 60 * 60 * 1000;
const day = 24 * hour;
const october = Date.parse("2026-10-01T00:00Z");

describe("BudgetDefinition", () => {
  it("refuses anchors and window lengths past those whose windows stay exact", () => {
    const accepts = (window: unknown) =>
      Option.isSome(
        Schema.decodeUnknownOption(BudgetDefinition)({
          id: "b",
          name: "B",
          meters: ["tokens"],
          unit: "units",
          limit: 1,
          labels: {},
          splitBy: [],
          window,
        }),
      );
    const month = { _tag: "Months", count: 1 };

    expect(accepts({ length: month, anchor: Date.UTC(9999, 11, 31, 23, 59, 59, 999) })).toBe(true);
    expect(accepts({ length: month, anchor: Date.UTC(10000, 0, 1) })).toBe(false);
    expect(
      accepts({ length: { _tag: "Duration", milliseconds: 100 * 366 * day }, anchor: null }),
    ).toBe(true);
    expect(
      accepts({ length: { _tag: "Duration", milliseconds: 100 * 366 * day + 1 }, anchor: null }),
    ).toBe(false);
  });

  const budget = (fields: Record<string, unknown>) => ({
    id: "b",
    limit: 1,
    labels: {},
    splitBy: [],
    window: { length: { _tag: "Months", count: 1 }, anchor: null },
    ...fields,
  });
  const accepts = (fields: Record<string, unknown>) =>
    Option.isSome(Schema.decodeUnknownOption(BudgetDefinition)(budget({ name: "B", ...fields })));

  it("counts one meter in its units, and any number in micro-dollars, each once", () => {
    expect(accepts({ meters: ["tokens"], unit: "units" })).toBe(true);
    expect(accepts({ meters: ["tokens"], unit: "microdollars" })).toBe(true);
    expect(accepts({ meters: ["input", "output"], unit: "microdollars" })).toBe(true);
    expect(accepts({ meters: ["input", "output"], unit: "units" })).toBe(false);
    expect(accepts({ meters: [], unit: "microdollars" })).toBe(false);
    expect(accepts({ meters: ["input", "input"], unit: "microdollars" })).toBe(false);
    expect(accepts({ meter: "tokens" })).toBe(false);
  });

  it("reads a budget the history recorded with one meter as that meter's, in its units, named by its id", () => {
    const change = Schema.decodeUnknownSync(Change)({
      _tag: "BudgetDefined",
      budget: budget({ meter: "tokens" }),
    });
    expect(change).toEqual({
      _tag: "BudgetDefined",
      budget: {
        ...budget({ meters: ["tokens"], unit: "units" }),
        name: "b",
        app: null,
        environment: null,
      },
    });
    expect(Schema.encodeSync(Change)(change)).toEqual(change);
  });

  it("reads a budget the history recorded before budgets had names as named by its id", () => {
    const recorded = budget({ meters: ["input", "output"], unit: "microdollars" });
    const change = Schema.decodeUnknownSync(Change)({ _tag: "BudgetRemoved", budget: recorded });
    expect(change).toMatchObject({ budget: { id: "b", name: "b" } });
    const named = Schema.decodeUnknownSync(Change)({
      _tag: "BudgetRemoved",
      budget: { ...recorded, name: "OpenAI" },
    });
    expect(named).toMatchObject({ budget: { id: "b", name: "OpenAI" } });
  });
});

describe("BudgetName", () => {
  const accepts = (name: string) => Option.isSome(Schema.decodeUnknownOption(BudgetName)(name));

  it("takes free text on one line, without space around it, up to 128 characters", () => {
    expect(accepts("OpenAI – monthly, per user")).toBe(true);
    expect(accepts("openai-monthly")).toBe(true);
    expect(accepts("x")).toBe(true);
    expect(accepts("x".repeat(128))).toBe(true);
    expect(accepts("x".repeat(129))).toBe(false);
    expect(accepts("")).toBe(false);
    expect(accepts(" padded")).toBe(false);
    expect(accepts("padded ")).toBe(false);
    expect(accepts("two\nlines")).toBe(false);
    expect(accepts("two\u2028lines")).toBe(false);
  });
});

describe("NewBudget", () => {
  const request = (fields: Record<string, unknown>) => ({
    meters: ["tokens"],
    unit: "units",
    limit: 1,
    labels: {},
    splitBy: [],
    window: { length: { _tag: "Months", count: 1 }, anchor: null },
    ...fields,
  });
  const decode = Schema.decodeUnknownOption(NewBudget);

  it("needs a name, an id, or both", () => {
    expect(decode(request({ name: "Tokens" }))._tag).toBe("Some");
    expect(decode(request({ id: "tokens" }))._tag).toBe("Some");
    expect(decode(request({ id: "tokens", name: "Tokens" }))._tag).toBe("Some");
    expect(decode(request({}))._tag).toBe("None");
  });

  it("reads a request with one meter and an id as that meter's, in its units", () => {
    const { meters: _, unit: __, ...rest } = request({ id: "tokens" });
    expect(Option.getOrThrow(decode({ ...rest, meter: "tokens" }))).toMatchObject({
      id: "tokens",
      meters: ["tokens"],
      unit: "units",
    });
  });
});

describe("SpendQuery", () => {
  const decode = Schema.decodeUnknownOption(SpendQuery);

  it("takes 2 to 401 boundaries, each after the one before", () => {
    expect(decode({ boundaries: [october, october + hour] })._tag).toBe("Some");
    expect(decode({ boundaries: [october] })._tag).toBe("None");
    expect(decode({ boundaries: [october, october] })._tag).toBe("None");
    expect(decode({ boundaries: [october + hour, october] })._tag).toBe("None");
    const periods = (count: number) =>
      Array.from({ length: count + 1 }, (_, index) => october + index * hour);
    expect(decode({ boundaries: periods(400) })._tag).toBe("Some");
    expect(decode({ boundaries: periods(401) })._tag).toBe("None");
  });

  it("groups by each facet at most once, and by no more label keys than a reservation carries", () => {
    const query = (groupBy: unknown) =>
      decode({ boundaries: [october, october + hour], groupBy })._tag;
    const labels = (count: number) =>
      Array.from({ length: count }, (_, index) => ({ _tag: "Label", key: `k${index}` }));
    expect(query([])).toBe("Some");
    expect(query([{ _tag: "App" }, { _tag: "Label", key: "member" }])).toBe("Some");
    expect(query([{ _tag: "App" }, { _tag: "Vendor" }, { _tag: "Meter" }])).toBe("Some");
    expect(
      query([
        { _tag: "App" },
        { _tag: "Environment" },
        { _tag: "Vendor" },
        { _tag: "Meter" },
        ...labels(MAX_LABELS),
      ]),
    ).toBe("Some");
    expect(query(labels(MAX_LABELS + 1))).toBe("None");
    expect(query([{ _tag: "App" }, { _tag: "App" }])).toBe("None");
    expect(
      query([
        { _tag: "Label", key: "job" },
        { _tag: "Label", key: "job" },
      ]),
    ).toBe("None");
  });

  it("refuses an empty list for a facet, which would match nothing", () => {
    expect(decode({ boundaries: [october, october + hour], filter: { apps: [] } })._tag).toBe(
      "None",
    );
  });
});

describe("Actor", () => {
  it("reads a person recorded before they carried what they acted through, or a label", () => {
    const old = { _tag: "Person", user: "user_a" };
    expect(Schema.encodeSync(Actor)(Schema.decodeUnknownSync(Actor)(old))).toEqual(old);
    const standingIn = {
      _tag: "Person",
      user: "user_s",
      through: { _tag: "Deployment", kind: "staff" },
      label: "Sam Lee (Example staff)",
    };
    expect(Schema.decodeUnknownSync(Actor)(standingIn)).toEqual(standingIn);
    expect(Schema.decodeUnknownExit(Actor)({ ...old, label: "two\nlines" })._tag).toBe("Failure");
  });

  it("reads the deployment acting itself, by its label alone", () => {
    const job = { _tag: "Deployment", label: "Maintenance job" };
    expect(Schema.encodeSync(Actor)(Schema.decodeUnknownSync(Actor)(job))).toEqual(job);
    expect(Schema.decodeUnknownExit(Actor)({ _tag: "Deployment" })._tag).toBe("Failure");
    expect(Schema.decodeUnknownExit(Actor)({ _tag: "Deployment", label: "" })._tag).toBe("Failure");
    // Rows recorded before it read as they were.
    for (const old of [
      { _tag: "Person", user: "user_a" },
      { _tag: "Key", key: "k1" },
    ]) {
      expect(Schema.encodeSync(Actor)(Schema.decodeUnknownSync(Actor)(old))).toEqual(old);
    }
  });
});

describe("Change", () => {
  it("reads a deployment's entry, with its subject in a field of its own", () => {
    const entry = {
      _tag: "Deployment",
      kind: "access.granted",
      summary: "granted {subject} read access",
      subject: "ana@example.test",
      details: { role: "admin" },
    };
    expect(Schema.decodeUnknownSync(Change)(entry)).toEqual(entry);
    expect(Schema.decodeUnknownSync(Change)({ ...entry, subject: null })).toMatchObject({
      subject: null,
    });
    expect(Schema.decodeUnknownExit(Change)({ ...entry, details: ["x"] })._tag).toBe("Failure");
  });
});
