import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { Actor, ApiKey, BudgetState, HistoryEntry, Member } from "../../src/model.ts";
import { actorNames, budgetNames } from "./history.ts";

const actor = (value: unknown) => Schema.decodeUnknownSync(Actor)(value);

const entry = (sequence: number, actorValue: unknown, change: unknown) =>
  Schema.decodeUnknownSync(HistoryEntry)({ sequence, at: 0, actor: actorValue, change });

const ada = Schema.decodeUnknownSync(Member)({
  person: "user_ada",
  email: "ada@example.test",
  name: "Ada",
  role: "admin",
});

const ci = Schema.decodeUnknownSync(ApiKey)({
  id: "k1",
  name: "ci",
  role: "spender",
  app: null,
  environment: "production",
  createdAt: 0,
  lastUsedAt: null,
});

describe("actorNames", () => {
  it("names the deployment acting itself by its label, never as a member", () => {
    const of = actorNames([], [ada], [ci]);
    expect(of(actor({ _tag: "Deployment", label: "Maintenance job" }))).toBe("Maintenance job");
    expect(of(actor({ _tag: "Deployment", label: "Example Co" }))).toBe("Example Co");
  });

  it("names a person by their label, else their name or email, else their id, and a key by its name", () => {
    const left = entry(
      1,
      { _tag: "Person", user: "user_ada" },
      {
        _tag: "MemberRemoved",
        member: { person: "user_bo", email: "bo@example.test", role: "member" },
      },
    );
    const of = actorNames([left], [ada], [ci]);
    expect(of(actor({ _tag: "Person", user: "user_ada" }))).toBe("Ada");
    expect(of(actor({ _tag: "Person", user: "user_bo" }))).toBe("bo@example.test");
    expect(of(actor({ _tag: "Person", user: "user_cy" }))).toBe("user_cy");
    expect(of(actor({ _tag: "Person", user: "user_ada", label: "Sam Lee (Example staff)" }))).toBe(
      "Sam Lee (Example staff)",
    );
    expect(of(actor({ _tag: "Key", key: "k1" }))).toBe("The key ci");
    expect(of(actor({ _tag: "Key", key: "k2" }))).toBe("The key k2");
  });
});

describe("budgetNames", () => {
  const ada = { _tag: "Person", user: "user_ada" };
  const definition = (id: string, name?: string) => ({
    id,
    ...(name === undefined ? {} : { name }),
    meters: ["tokens"],
    unit: "units",
    limit: 1,
    app: null,
    environment: null,
    labels: {},
    splitBy: [],
    window: { length: { _tag: "Months", count: 1 }, anchor: null },
  });
  const state = (id: string, name: string) =>
    Schema.decodeUnknownSync(BudgetState)({
      definition: definition(id, name),
      status: "active",
      alerts: [],
      window: null,
      anchor: null,
      spend: [],
      limitMicrodollars: null,
    });

  it("names a budget by its name now, else the newest the history gives it, else its id", () => {
    // Newest first.
    const entries = [
      entry(4, ada, { _tag: "BudgetRemoved", budget: definition("bgt_gone", "Gone") }),
      entry(3, ada, {
        _tag: "BudgetRenamed",
        budget: "bgt_renamed",
        before: "Before",
        after: "After",
      }),
      entry(2, ada, { _tag: "BudgetDefined", budget: definition("bgt_renamed", "Before") }),
      // Recorded before budgets had names: named by its id.
      entry(1, ada, { _tag: "BudgetDefined", budget: definition("old") }),
    ];
    const of = budgetNames(entries, [state("bgt_now", "Now")]);
    expect(of("bgt_now")).toBe("Now");
    expect(of("bgt_gone")).toBe("Gone");
    expect(of("bgt_renamed")).toBe("After");
    expect(of("old")).toBe("old");
    expect(of("bgt_unknown")).toBe("bgt_unknown");
    expect(budgetNames(entries, [state("bgt_renamed", "Later")])("bgt_renamed")).toBe("Later");
  });
});
