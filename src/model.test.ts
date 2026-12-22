import { Option, Schema } from "effect";
import { describe, expect, it } from "vitest";
import openapi from "../crates/server/assets/openapi.json" with { type: "json" };
import emails from "./email-cases.json" with { type: "json" };
import {
  BudgetDefinition,
  BudgetName,
  Change,
  Email,
  MAX_LABELS,
  Member,
  NewBudget,
  SpendQuery,
} from "./model.ts";

const hour = 60 * 60 * 1000;
const october = Date.parse("2026-10-01T00:00Z");

describe("Email", () => {
  const isEmail = Schema.is(Email);
  // The server publishes its rule in the API's description, which is generated from it.
  const published = new RegExp(openapi.components.schemas.Email.pattern);

  it.each(emails.addresses)("takes %j, as the server and its published pattern do", (address) => {
    expect(isEmail(address)).toBe(true);
    expect(published.test(address)).toBe(true);
  });

  it.each(emails.longLocals)("refuses %j, whose length the pattern leaves to words", (address) => {
    expect(isEmail(address)).toBe(false);
    expect(published.test(address)).toBe(true);
  });

  it.each(emails.others)("refuses %j, as the server and its published pattern do", (other) => {
    expect(isEmail(other)).toBe(false);
    expect(published.test(other)).toBe(false);
  });

  it("is at most 254 characters", () => {
    const labels = "a.".repeat(125);
    expect(isEmail(`a@${labels}co`)).toBe(true);
    expect(isEmail(`aa@${labels}co`)).toBe(false);
    expect(openapi.components.schemas.Email.maxLength).toBe(254);
  });
});

describe("an email on file", () => {
  // Recorded under an older rule than the one a new address keeps.
  const email = "ü@example.com";

  it("is read as it was recorded, in a list of people or the history", () => {
    const member = { person: "user_1", email, name: null, role: "member" };
    expect(Schema.decodeUnknownSync(Member)(member)).toEqual(member);
    const change = {
      _tag: "Deployment",
      kind: "invitation.sent",
      summary: "invited {subject}",
      subject: email,
      details: {},
    };
    expect(Schema.decodeUnknownSync(Change)(change)).toEqual(change);
  });
});

describe("BudgetDefinition", () => {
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

  it("counts one meter in its units, and any number in micro-dollars", () => {
    expect(accepts({ meters: ["tokens"], unit: "units" })).toBe(true);
    expect(accepts({ meters: ["tokens"], unit: "microdollars" })).toBe(true);
    expect(accepts({ meters: ["input", "output"], unit: "microdollars" })).toBe(true);
    expect(accepts({ meters: ["input", "output"], unit: "units" })).toBe(false);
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
});
