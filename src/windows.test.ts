import { describe, expect, it } from "vitest";
import type { WindowLength } from "./model.ts";
import { sameWindows, windowAt } from "./windows.ts";

const hour = 60 * 60 * 1000;
const utc = (iso: string) => Date.parse(iso);

function check(length: WindowLength, anchor: string, at: string, expected: [string, string]) {
  const window = windowAt(length, utc(anchor), utc(at));
  expect([new Date(window.start).toISOString(), new Date(window.end).toISOString()]).toEqual(
    expected.map((iso) => new Date(iso).toISOString()),
  );
}

describe("windowAt", () => {
  it("tiles duration windows from the anchor, in both directions", () => {
    const sixHours = { _tag: "Duration", milliseconds: 6 * hour } as const;
    check(sixHours, "2026-10-01T03:00Z", "2026-10-01T03:00Z", [
      "2026-10-01T03:00Z",
      "2026-10-01T09:00Z",
    ]);
    check(sixHours, "2026-10-01T03:00Z", "2026-10-02T08:59:59.999Z", [
      "2026-10-02T03:00Z",
      "2026-10-02T09:00Z",
    ]);
    check(sixHours, "2026-10-01T03:00Z", "2026-10-01T02:00Z", [
      "2026-09-30T21:00Z",
      "2026-10-01T03:00Z",
    ]);
  });

  it("starts month windows on the anchor's day and time, clamped to the month's last day", () => {
    const month = { _tag: "Months", count: 1 } as const;
    check(month, "2028-01-31T12:00Z", "2028-02-15T00:00Z", [
      "2028-01-31T12:00Z",
      "2028-02-29T12:00Z",
    ]);
    check(month, "2028-01-31T12:00Z", "2028-03-01T00:00Z", [
      "2028-02-29T12:00Z",
      "2028-03-31T12:00Z",
    ]);
    check(month, "2027-01-31T12:00Z", "2027-03-31T11:59Z", [
      "2027-02-28T12:00Z",
      "2027-03-31T12:00Z",
    ]);
    check(month, "2027-01-31T12:00Z", "2027-03-31T12:00Z", [
      "2027-03-31T12:00Z",
      "2027-04-30T12:00Z",
    ]);
  });

  it("finds the window before when the anchor's day falls later in the month", () => {
    const month = { _tag: "Months", count: 1 } as const;
    check(month, "2026-01-20T00:00Z", "2026-10-05T00:00Z", [
      "2026-09-20T00:00Z",
      "2026-10-20T00:00Z",
    ]);
    check(month, "2026-01-20T00:00Z", "2025-12-25T00:00Z", [
      "2025-12-20T00:00Z",
      "2026-01-20T00:00Z",
    ]);
  });

  it("stays exact and back to back at the largest anchor and lengths the model accepts", () => {
    const latest = Date.UTC(9999, 11, 31, 23, 59, 59, 999);
    const century = { _tag: "Duration", milliseconds: 100 * 366 * 24 * hour } as const;

    const window = windowAt(century, latest, 0);
    expect(window.end - window.start).toBe(century.milliseconds);
    expect(window.start <= 0 && 0 < window.end).toBe(true);
    expect(windowAt(century, latest, window.end - 1)).toEqual(window);
    expect(windowAt(century, latest, window.end).start).toBe(window.end);

    const months = windowAt({ _tag: "Months", count: 1200 }, latest, 0);
    expect(months.start <= 0 && 0 < months.end).toBe(true);
  });

  it("counts several months per window across years", () => {
    const quarter = { _tag: "Months", count: 3 } as const;
    check(quarter, "2026-02-01T00:00Z", "2027-01-31T23:59Z", [
      "2026-11-01T00:00Z",
      "2027-02-01T00:00Z",
    ]);
    check(quarter, "2026-02-01T00:00Z", "2026-01-31T00:00Z", [
      "2025-11-01T00:00Z",
      "2026-02-01T00:00Z",
    ]);
  });
});

describe("sameWindows", () => {
  const day = { _tag: "Duration", milliseconds: 24 * hour } as const;
  const month = { _tag: "Months", count: 1 } as const;
  const quarter = { _tag: "Months", count: 3 } as const;

  /** Whether the windows from both anchors agree at each hour of three years from `from`. */
  function agree(length: WindowLength, a: string, b: string): boolean {
    const from = utc("2026-01-01T00:00Z");
    for (let at = from; at < from + 3 * 366 * 24 * hour; at += hour) {
      const x = windowAt(length, utc(a), at);
      const y = windowAt(length, utc(b), at);
      if (x.start !== y.start || x.end !== y.end) return false;
    }
    return true;
  }

  it("agrees with the windows themselves", () => {
    for (const [length, a, b] of [
      [day, "2026-10-01T00:00Z", "2026-10-02T00:00Z"],
      [day, "2026-10-01T00:00Z", "2026-10-01T12:00Z"],
      [day, "2026-10-01T00:00Z", "2025-03-07T00:00Z"],
      [month, "2026-01-31T00:00Z", "2026-03-31T00:00Z"],
      // The window January 31's anchor starts on February 28 ends on March 31, not March 28.
      [month, "2026-01-31T00:00Z", "2026-02-28T00:00Z"],
      [month, "2026-01-30T00:00Z", "2026-01-31T00:00Z"],
      [month, "2026-01-15T00:00Z", "2026-01-15T09:00Z"],
      [quarter, "2026-01-15T00:00Z", "2026-04-15T00:00Z"],
      [quarter, "2026-01-15T00:00Z", "2026-02-15T00:00Z"],
    ] as const) {
      expect([a, b, sameWindows(length, utc(a), utc(b))]).toEqual([a, b, agree(length, a, b)]);
    }
  });
});
