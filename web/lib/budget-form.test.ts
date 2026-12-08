import { Result, Schema } from "effect";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { BudgetDefinition, MeterDefinition, NewBudgetFields, Price } from "../../src/model.ts";
import { dollars } from "./format.ts";
import {
  anchorAt,
  anchorText,
  type BudgetContext,
  type BudgetDraft,
  draftOf,
  labelText,
  newDraft,
  writable,
  readAnchor,
  readBudget,
  nameKey,
  suggestName,
  windowWord,
} from "./budget-form.ts";

/** When the tests' budgets are defined: Friday, December 4, 2026, 3:30 PM UTC. */
const NOW = Date.UTC(2026, 11, 4, 15, 30);

/**
 * The New budget form, filled with `fields` over its defaults. A list is a field with a value for
 * each, as a checkbox for each meter checked sends.
 */
function filled(fields: Record<string, string | string[]>): FormData {
  const form = new FormData();
  const values = {
    name: "summaries",
    meters: ["tokens"],
    limit: "1000",
    window: "monthly",
    count: "1",
    unit: "days",
    anchor: "",
    zone: "utc",
    labels: "",
    splitBy: "",
    ...fields,
  };
  for (const [name, value] of Object.entries(values)) {
    for (const each of typeof value === "string" ? [value] : value) form.append(name, each);
  }
  return form;
}

/** $2.50 per million tokens. */
const tokens = Schema.decodeUnknownSync(Price)({
  meter: "tokens",
  startsAt: 0,
  microdollars: 2_500_000,
  units: 1_000_000,
});

const priced: BudgetContext = { priceNow: () => tokens, now: NOW };

function read(fields: Record<string, string | string[]>, context: BudgetContext = priced) {
  const result = readBudget(filled(fields), context);
  if (Result.isFailure(result)) throw result.failure;
  return result.success;
}

function refusal(
  fields: Record<string, string | string[]>,
  context: BudgetContext = priced,
): string {
  const result = readBudget(filled(fields), context);
  if (Result.isSuccess(result)) throw new Error("the form was accepted");
  return result.failure.message;
}

describe("readBudget", () => {
  it("reads the defaults as monthly, from the start of this month in UTC", () => {
    expect(read({})).toEqual({
      name: "summaries",
      meters: ["tokens"],
      unit: "microdollars",
      limit: 1_000_000_000,
      app: null,
      environment: null,
      labels: {},
      splitBy: [],
      window: { length: { _tag: "Months", count: 1 }, anchor: Date.UTC(2026, 11, 1) },
    });
  });

  it("is for the app the form names, or for every app when it names none", () => {
    expect(read({ app: "nudge" }).app).toBe("nudge");
    expect(read({ app: "" }).app).toBeNull();
  });

  it("is for the environment the form names, or for every environment when it names none", () => {
    expect(read({ environment: "staging" }).environment).toBe("staging");
    expect(read({ environment: "" }).environment).toBeNull();
  });

  it("reads labels and split keys separated by commas, around any spaces", () => {
    const budget = read({ labels: "job=summary, team = search ,", splitBy: " member, region " });
    expect(budget.labels).toEqual({ job: "summary", team: "search" });
    expect(budget.splitBy).toEqual(["member", "region"]);
  });

  it("keeps a label named __proto__, as the request sends it", () => {
    const budget = read({ labels: "__proto__=internal" });
    expect(Object.entries(budget.labels)).toEqual([["__proto__", "internal"]]);
    expect(JSON.stringify(Schema.encodeSync(NewBudgetFields)(budget).labels)).toBe(
      '{"__proto__":"internal"}',
    );
  });

  it("reads a comma or a backslash in a value written after a backslash, as it writes them", () => {
    const labels = { region: "us, team=search", path: "C:\\temp", job: "summary" };
    expect(labelText(labels)).toBe("region=us\\, team=search, path=C:\\\\temp, job=summary");
    expect(read({ labels: labelText(labels) }).labels).toEqual(labels);
    expect(read({ labels: "region=us\\,ca" }).labels).toEqual({ region: "us,ca" });
  });

  it("keeps any other backslash typed by hand as it is", () => {
    expect(read({ labels: "path=C:\\temp, eq=a\\=b, end=x\\" }).labels).toEqual({
      path: "C:\\temp",
      eq: "a\\=b",
      end: "x\\",
    });
  });

  it("takes a duplicated budget's labels the text can't hold as they were", () => {
    const labels = { region: " us , ca ", note: "a\nb" };
    expect(writable(labels)).toBe(false);
    expect(writable({ region: "us, ca", path: "C:\\" })).toBe(true);
    // The text the form shows for them is set aside: the exact labels are what's sent.
    expect(read({ labels: "ignored=yes", exactLabels: JSON.stringify(labels) }).labels).toEqual(
      labels,
    );
  });

  it("sends the name trimmed, and leaves the id to Tidegate", () => {
    const budget = read({ name: "  OpenAI – monthly " });
    expect(budget.name).toBe("OpenAI – monthly");
    expect(budget).not.toHaveProperty("id");
  });

  it("refuses a label that isn't key=value", () => {
    expect(refusal({ labels: "job" })).toBe('Enter labels as key=value, not "job".');
    expect(refusal({ labels: "=summary" })).toBe('Enter labels as key=value, not "=summary".');
  });

  it("refuses what the API's schema refuses, saying where", () => {
    expect(refusal({ name: "" })).toContain('["name"]');
    expect(refusal({ name: "two\nlines" })).toContain('["name"]');
    expect(refusal({ limit: "" })).toContain('["limit"]');
    expect(refusal({ window: "custom", count: "0", unit: "months" })).toContain('["count"]');
    expect(refusal({ window: "custom", count: "1.5", unit: "months" })).toContain('["count"]');
    expect(refusal({ window: "custom", anchor: "soon" })).toContain("Start time is invalid");
    expect(refusal({ splitBy: "member, member" })).toContain('["splitBy"]');
  });
});

describe("a budget in dollars", () => {
  const some: BudgetContext = {
    priceNow: (meter) => (meter === "credits" ? null : tokens),
    now: NOW,
  };

  it("counts one meter in dollars, the limit in micro-dollars", () => {
    expect(read({ limit: "$1,000" })).toMatchObject({
      meters: ["tokens"],
      unit: "microdollars",
      limit: 1_000_000_000,
    });
    expect(read({ limit: "0.000003" }).limit).toBe(3);
  });

  it("counts several meters, of any vendors", () => {
    expect(read({ meters: ["tokens", "output"], limit: "50" })).toMatchObject({
      meters: ["tokens", "output"],
      unit: "microdollars",
      limit: 50_000_000,
    });
  });

  it("is refused with no meter checked", () => {
    expect(refusal({ meters: [] })).toBe("Select at least one meter.");
  });

  it("is refused for a meter with no price now, or past what a limit holds", () => {
    expect(refusal({ meters: ["credits"] }, some)).toBe(
      "credits doesn't have a price yet. Set a price on the Meters page first.",
    );
    expect(refusal({ meters: ["tokens", "credits"], limit: "5" }, some)).toMatch(
      /^credits doesn't/,
    );
    expect(refusal({ limit: "five" })).toMatch(/in dollars/);
    expect(refusal({ limit: "0.0000001" })).toBe("Dollar limits support up to six decimal places.");
    expect(refusal({ limit: "9".repeat(400) })).toBe(
      "Limit is too large (maximum $9,007,199,254.740991).",
    );
  });
});

describe("dividing evenly", () => {
  it("gives each value of the split its share, rounded down", () => {
    expect(read({ limit: "500", among: "10", splitBy: "user" }).limit).toBe(50_000_000);
    // To the micro-dollar.
    expect(read({ limit: "0.000005", among: "3", splitBy: "user" }).limit).toBe(1);
  });

  it("divides exactly, a total past what a budget holds into shares that fit", () => {
    expect(read({ limit: "$20,000,000,000", among: "4", splitBy: "user" }).limit).toBe(
      5_000_000_000_000_000,
    );
  });

  it("needs a split, and a whole number of at least one", () => {
    expect(refusal({ limit: "500", among: "10" })).toBe(
      "Enter a “Split by” key (such as user) to divide the limit evenly.",
    );
    expect(refusal({ limit: "500", among: "0", splitBy: "user" })).toBe(
      "Enter a whole number of 1 or more.",
    );
    expect(refusal({ limit: "500", among: "2.5", splitBy: "user" })).toBe(
      "Enter a whole number of 1 or more.",
    );
    // Not divided toward a valid zero.
    expect(refusal({ limit: "-1", among: "2", splitBy: "user" })).toBe(
      'Enter the limit in dollars, such as 2.50, not "-1".',
    );
  });
});

describe("a window by name", () => {
  it("anchors each preset at the start of the window that holds now, in UTC", () => {
    const window = (name: string) => read({ window: name, count: "3", unit: "hours" }).window;
    expect(window("monthly")).toEqual({
      length: { _tag: "Months", count: 1 },
      anchor: Date.UTC(2026, 11, 1),
    });
    // The Monday of the week, November 30.
    expect(window("weekly")).toEqual({
      length: { _tag: "Duration", milliseconds: 7 * 86_400_000 },
      anchor: Date.UTC(2026, 10, 30),
    });
    expect(window("daily")).toEqual({
      length: { _tag: "Duration", milliseconds: 86_400_000 },
      anchor: Date.UTC(2026, 11, 4),
    });
  });

  it("starts a preset's window at now, when now is where one starts", () => {
    const at = (now: number, window: string) =>
      readBudget(filled({ window }), { priceNow: () => tokens, now }).pipe(Result.getOrThrow).window
        .anchor;
    expect(at(Date.UTC(2026, 10, 30), "weekly")).toBe(Date.UTC(2026, 10, 30));
    expect(at(Date.UTC(2026, 11, 6, 23, 59), "weekly")).toBe(Date.UTC(2026, 10, 30));
    expect(at(Date.UTC(2027, 0, 1), "monthly")).toBe(Date.UTC(2027, 0, 1));
  });
});

describe("a custom window", () => {
  const custom = (fields: Record<string, string>) => read({ window: "custom", ...fields }).window;

  it("lasts hours, days, and weeks as a duration, and months and years as calendar months", () => {
    const length = (count: string, unit: string) => custom({ count, unit }).length;
    expect(length("2", "hours")).toEqual({ _tag: "Duration", milliseconds: 2 * 3_600_000 });
    expect(length("3", "days")).toEqual({ _tag: "Duration", milliseconds: 3 * 86_400_000 });
    expect(length("2", "weeks")).toEqual({ _tag: "Duration", milliseconds: 14 * 86_400_000 });
    expect(length("3", "months")).toEqual({ _tag: "Months", count: 3 });
    expect(length("2", "years")).toEqual({ _tag: "Months", count: 24 });
    // A fraction of an hour, as a budget duplicated with a shorter window has.
    expect(length("1.5", "hours")).toEqual({ _tag: "Duration", milliseconds: 90 * 60_000 });
  });

  it("starts where it says, read in UTC", () => {
    expect(custom({ anchor: "2026-10-01T00:00" }).anchor).toBe(Date.UTC(2026, 9, 1));
    expect(custom({ anchor: "2026-10-01T09:30" }).anchor).toBe(Date.UTC(2026, 9, 1, 9, 30));
    expect(custom({ anchor: "2026-10-01T09:30:15.250" }).anchor).toBe(
      Date.UTC(2026, 9, 1, 9, 30, 15, 250),
    );
  });

  it("starts at the budget's first reservation where it says nothing", () => {
    expect(custom({ anchor: "" }).anchor).toBeNull();
  });

  describe("in the browser's time zone", () => {
    // Node reads the time zone again as `TZ` changes.
    beforeAll(() => {
      vi.stubEnv("TZ", "America/Los_Angeles");
    });
    afterAll(() => {
      vi.unstubAllEnvs();
    });

    it("reads the start in local time, sending the same moment", () => {
      // Pacific Daylight Time, seven hours behind UTC, then Pacific Standard Time, eight.
      expect(custom({ anchor: "2026-10-01T09:30", zone: "local" }).anchor).toBe(
        Date.UTC(2026, 9, 1, 16, 30),
      );
      expect(custom({ anchor: "2026-12-05T00:00", zone: "local" }).anchor).toBe(
        Date.UTC(2026, 11, 5, 8),
      );
    });

    it("shows one moment in either zone, and reads each back as it", () => {
      const at = Date.UTC(2026, 9, 1, 16, 30);
      expect(anchorText(at, "utc")).toBe("2026-10-01T16:30");
      expect(anchorText(at, "local")).toBe("2026-10-01T09:30");
      expect(anchorAt(anchorText(at, "local"), "local")).toBe(at);
      expect(anchorAt(anchorText(at, "utc"), "utc")).toBe(at);
      // Midnight UTC is the evening before in Los Angeles.
      expect(anchorText(Date.UTC(2026, 11, 5), "local")).toBe("2026-12-04T16:00");
    });

    it("refuses a local time the clocks skip, rather than moving it on an hour", () => {
      // On March 8, 2026, Los Angeles's clocks go from 2:00 to 3:00.
      expect(readAnchor("2026-03-08T02:30", "local")).toBeNaN();
      expect(readAnchor("2026-03-08T03:30", "local")).toBe(Date.UTC(2026, 2, 8, 10, 30));
      expect(readAnchor("2026-03-08T02:30", "utc")).toBe(Date.UTC(2026, 2, 8, 2, 30));
      expect(refusal({ window: "custom", anchor: "2026-03-08T02:30", zone: "local" })).toBe(
        "Start time is invalid or skipped by daylight saving time. Pick another time or leave it blank.",
      );
    });

    it("reads a local time the clocks go back over as the first, and shows each moment apart", () => {
      // On November 1, 2026, Los Angeles's clocks go from 2:00 back to 1:00.
      const first = Date.UTC(2026, 10, 1, 8, 30);
      const second = Date.UTC(2026, 10, 1, 9, 30);
      expect(readAnchor("2026-11-01T01:30", "local")).toBe(first);
      // Both read 01:30 there, which is why the form keeps the moment, not the text, as the zone
      // switches, and sends it in UTC.
      expect(anchorText(first, "local")).toBe("2026-11-01T01:30");
      expect(anchorText(second, "local")).toBe("2026-11-01T01:30");
      expect(anchorText(second, "utc")).toBe("2026-11-01T09:30");
    });
  });

  it("shows seconds and milliseconds only where a moment has them", () => {
    expect(anchorText(Date.UTC(2026, 9, 1, 9, 30), "utc")).toBe("2026-10-01T09:30");
    expect(anchorText(Date.UTC(2026, 9, 1, 9, 30, 15), "utc")).toBe("2026-10-01T09:30:15");
    expect(anchorText(Date.UTC(2026, 9, 1, 9, 30, 0, 5), "utc")).toBe("2026-10-01T09:30:00.005");
    expect(anchorAt("", "utc")).toBeUndefined();
  });
});

describe("newDraft", () => {
  it("starts monthly, in dollars, with a custom window of a day from today's midnight in UTC", () => {
    expect(newDraft(["tokens"], NOW)).toMatchObject({
      name: null,
      meters: ["tokens"],
      unit: "microdollars",
      window: "monthly",
      count: 1,
      per: "days",
      anchor: Date.UTC(2026, 11, 4),
    });
  });
});

describe("suggestName", () => {
  const meter = (id: string, vendor: string) =>
    Schema.decodeUnknownSync(MeterDefinition)({ id, vendor, vendorMeter: id });
  const input = meter("gpt-input", "openai");
  const output = meter("gpt-output", "openai");
  const opus = meter("opus-output", "anthropic");
  const none = new Set<string>();

  it("names the vendor the meters share, or the one meter, then the window", () => {
    expect(suggestName({ meters: [input, output], app: null, window: "monthly" }, none)).toBe(
      "openai monthly",
    );
    expect(suggestName({ meters: [opus], app: null, window: "daily" }, none)).toBe(
      "opus-output daily",
    );
    expect(suggestName({ meters: [input, opus], app: null, window: "weekly" }, none)).toBe(
      "all vendors weekly",
    );
  });

  it("starts with the app, and leaves out a window with no word yet", () => {
    expect(suggestName({ meters: [input, output], app: "nudge", window: "" }, none)).toBe(
      "nudge openai",
    );
    expect(suggestName({ meters: [], app: null, window: "" }, none)).toBe("Budget");
  });

  it("numbers one a budget has, whatever its case", () => {
    const taken = new Set(["OpenAI monthly", "openai monthly 2"].map(nameKey));
    expect(suggestName({ meters: [input], app: null, window: "monthly" }, taken)).toBe(
      "gpt-input monthly",
    );
    expect(suggestName({ meters: [input, output], app: null, window: "monthly" }, taken)).toBe(
      "openai monthly 3",
    );
  });
});

describe("windowWord", () => {
  it("names a preset, or a custom window's length", () => {
    expect(windowWord("weekly", 3, "days")).toBe("weekly");
    expect(windowWord("custom", 1, "hours")).toBe("hourly");
    expect(windowWord("custom", 1, "years")).toBe("yearly");
    expect(windowWord("custom", 3, "days")).toBe("every 3 days");
    expect(windowWord("custom", 0, "days")).toBe("");
    expect(windowWord("custom", Number.NaN, "days")).toBe("");
  });
});

describe("draftOf", () => {
  const meter = (id: string, vendor: string) =>
    Schema.decodeUnknownSync(MeterDefinition)({ id, vendor, vendorMeter: id });
  const meters = [meter("gpt-input", "openai"), meter("gpt-output", "openai")];
  const none = new Set<string>();
  const definition = (fields: Record<string, unknown>) =>
    Schema.decodeUnknownSync(BudgetDefinition)({
      id: "bgt_0000000001",
      name: "summaries",
      meters: ["gpt-input"],
      unit: "units",
      limit: 1000,
      app: null,
      environment: null,
      labels: {},
      splitBy: [],
      window: { length: { _tag: "Months", count: 1 }, anchor: Date.UTC(2026, 11, 1) },
      ...fields,
    });
  const draft = (fields: Record<string, unknown>, anchor: number | null = null, taken = none) =>
    draftOf({ definition: definition(fields), anchor }, meters, taken);

  /** The form a draft fills, as the New budget form sends it. */
  function sent(from: BudgetDraft, name: string): FormData {
    const form = new FormData();
    const fields = {
      name,
      // As the limit field shows it: units, or dollars.
      limit: from.unit === "units" ? String(from.limit) : dollars(from.limit ?? 0).slice(1),
      window: from.window,
      count: String(from.count),
      unit: from.per,
      anchor: from.anchor === null ? "" : anchorText(from.anchor, "utc"),
      zone: "utc",
      app: from.app,
      environment: from.environment,
      labels: from.labels,
      splitBy: from.splitBy,
      among: "",
    };
    for (const each of from.meters) form.append("meters", each);
    for (const [name, value] of Object.entries(fields)) form.append(name, value);
    return form;
  }

  it("fills every field from the definition, and reads back as it", () => {
    const original = definition({
      name: "bulk per user",
      meters: ["gpt-input", "gpt-output"],
      unit: "microdollars",
      limit: 5_000_000,
      app: "nudge",
      environment: "staging",
      labels: { job: "bulk", team: "search" },
      splitBy: ["user", "region"],
      window: {
        length: { _tag: "Duration", milliseconds: 3 * 86_400_000 },
        anchor: Date.UTC(2026, 9, 1, 9, 30),
      },
    });
    const filled = draftOf({ definition: original, anchor: null }, meters, none);
    expect(filled).toEqual({
      name: "bulk per user",
      meters: ["gpt-input", "gpt-output"],
      unit: "microdollars",
      limit: 5_000_000,
      app: "nudge",
      environment: "staging",
      labels: "job=bulk, team=search",
      exactLabels: null,
      splitBy: "user, region",
      window: "custom",
      count: 3,
      per: "days",
      anchor: Date.UTC(2026, 9, 1, 9, 30),
    });
    const priced: BudgetContext = { priceNow: () => tokens, now: NOW };
    const { id: _, ...counting } = original;
    expect(readBudget(sent(filled, "bulk per user 2"), priced).pipe(Result.getOrThrow)).toEqual({
      ...counting,
      name: "bulk per user 2",
    });
  });

  it("names a preset where the windows are one, so it reads back anchored now", () => {
    expect(draft({}).window).toBe("monthly");
    expect(
      draft({
        window: {
          length: { _tag: "Duration", milliseconds: 7 * 86_400_000 },
          anchor: Date.UTC(2026, 10, 30),
        },
      }).window,
    ).toBe("weekly");
    expect(
      draft({
        window: { length: { _tag: "Duration", milliseconds: 86_400_000 }, anchor: 0 },
      }).window,
    ).toBe("daily");
  });

  it("counts a custom window in the largest unit that divides it", () => {
    const custom = (length: object) =>
      draft({ window: { length, anchor: Date.UTC(2026, 11, 4, 9) } });
    expect(custom({ _tag: "Months", count: 1 })).toMatchObject({
      window: "custom",
      count: 1,
      per: "months",
    });
    expect(custom({ _tag: "Months", count: 24 })).toMatchObject({ count: 2, per: "years" });
    expect(custom({ _tag: "Duration", milliseconds: 14 * 86_400_000 })).toMatchObject({
      count: 2,
      per: "weeks",
    });
    expect(custom({ _tag: "Duration", milliseconds: 36 * 3_600_000 })).toMatchObject({
      count: 36,
      per: "hours",
    });
    // Shorter than an hour, as the form once offered, in a fraction of one.
    expect(custom({ _tag: "Duration", milliseconds: 90 * 60_000 })).toMatchObject({
      count: 1.5,
      per: "hours",
    });
  });

  it("starts a budget without an anchor's windows where its own repeat from, or at the new one's first reservation before it has any", () => {
    const unanchored = { window: { length: { _tag: "Months", count: 1 }, anchor: null } };
    const first = Date.UTC(2026, 10, 4, 15, 32, 11, 482);
    expect(draft(unanchored, first)).toMatchObject({
      window: "custom",
      count: 1,
      per: "months",
      anchor: first,
    });
    expect(draft(unanchored, Date.UTC(2026, 10, 1))).toMatchObject({ window: "monthly" });
    expect(draft(unanchored, null)).toMatchObject({ window: "custom", anchor: null });
  });

  it("keeps labels the text can't hold apart, exactly, and writes the rest as text", () => {
    expect(draft({ labels: { region: " us " } })).toMatchObject({
      exactLabels: { region: " us " },
    });
    expect(draft({ labels: { region: "us, ca" } })).toMatchObject({
      labels: "region=us\\, ca",
      exactLabels: null,
    });
  });

  it("suggests a name where the budget's was a suggestion, and numbers its own otherwise", () => {
    // Suggested from what's chosen, which the form numbers past the ones taken.
    expect(draft({ name: "gpt-input monthly" }).name).toBeNull();
    expect(draft({ name: "gpt-input monthly 3" }).name).toBeNull();
    // As ids were suggested, for a budget defined before budgets had names.
    expect(draft({ name: "gpt-input-monthly" }).name).toBeNull();
    expect(draft({ name: "gpt-input-monthly-3" }).name).toBeNull();
    const taken = (...names: string[]) => new Set(names.map(nameKey));
    expect(draft({ name: "Summaries" }, null, taken("summaries")).name).toBe("Summaries 2");
    expect(draft({ name: "summaries" }, null, taken("summaries", "summaries 2")).name).toBe(
      "summaries 3",
    );
    expect(
      draft({ name: "gpt-input monthly old" }, null, taken("gpt-input monthly old")).name,
    ).toBe("gpt-input monthly old 2");
    // A name no budget has is the budget's own.
    expect(draft({ name: "summaries" }).name).toBe("summaries");
  });
});
