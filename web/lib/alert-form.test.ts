import { Result } from "effect";
import { describe, expect, it } from "vitest";
import { readAlerts } from "./alert-form.ts";

/** A form with a row for each alert, as the Change alerts dialog sends it. */
function form(rows: readonly (readonly [string, string])[]): FormData {
  const data = new FormData();
  for (const [kind, percent] of rows) {
    data.append("kind", kind);
    data.append("percent", percent);
  }
  return data;
}

function check(rows: readonly (readonly [string, string])[]) {
  const read = readAlerts(form(rows));
  return Result.isSuccess(read) ? read.success : read.failure.message;
}

describe("readAlerts", () => {
  it("reads each row into the set the server keeps, dropping a repeat", () => {
    expect(
      check([
        ["pace", "120"],
        ["spent", "100"],
        ["spent", " 80 "],
        ["spent", "100"],
      ]),
    ).toEqual([
      { kind: "spent", percent: 80 },
      { kind: "spent", percent: 100 },
      { kind: "pace", percent: 120 },
    ]);
  });

  it("reads no rows as no alerts, which turns them off", () => {
    expect(check([])).toEqual([]);
  });

  it("refuses a percent that isn't a whole number from 1 to 1000", () => {
    const refused = "Enter a whole number between 1 and 1000 for each alert.";
    expect(check([["spent", "0"]])).toBe(refused);
    expect(check([["spent", "1001"]])).toBe(refused);
    expect(check([["spent", "12.5"]])).toBe(refused);
    expect(check([["spent", ""]])).toBe(refused);
    expect(check([["spent", "1"]])).toEqual([{ kind: "spent", percent: 1 }]);
    expect(check([["pace", "1000"]])).toEqual([{ kind: "pace", percent: 1000 }]);
  });
});
