import { describe, expect, it } from "vitest";
import { boundaries } from "./calendar.ts";

const utc = (iso: string) => Date.parse(`${iso}Z`);
const iso = (at: number) => new Date(at).toISOString().replace(".000Z", "");

describe("boundaries", () => {
  it("cuts a range at each UTC midnight, keeping its partial first and last days", () => {
    const cut = boundaries(
      utc("2026-11-01T12:00:00"),
      utc("2026-11-04T06:00:00"),
      "day",
      "utc",
      400,
    );
    expect(cut?.map(iso)).toEqual([
      "2026-11-01T12:00:00",
      "2026-11-02T00:00:00",
      "2026-11-03T00:00:00",
      "2026-11-04T00:00:00",
      "2026-11-04T06:00:00",
    ]);
  });

  it("starts weeks on Monday, and a range from a Monday midnight starts on it", () => {
    // November 2, 2026 is a Monday.
    const cut = boundaries(
      utc("2026-11-02T00:00:00"),
      utc("2026-11-20T00:00:00"),
      "week",
      "utc",
      400,
    );
    expect(cut?.map(iso)).toEqual([
      "2026-11-02T00:00:00",
      "2026-11-09T00:00:00",
      "2026-11-16T00:00:00",
      "2026-11-20T00:00:00",
    ]);
    // From a Sunday, the next day starts a week.
    expect(
      boundaries(utc("2026-11-01T00:00:00"), utc("2026-11-03T00:00:00"), "week", "utc", 400)?.map(
        iso,
      ),
    ).toEqual(["2026-11-01T00:00:00", "2026-11-02T00:00:00", "2026-11-03T00:00:00"]);
  });

  it("cuts at the first of each month, across a year's end", () => {
    const cut = boundaries(
      utc("2026-11-15T00:00:00"),
      utc("2027-02-01T00:00:00"),
      "month",
      "utc",
      400,
    );
    expect(cut?.map(iso)).toEqual([
      "2026-11-15T00:00:00",
      "2026-12-01T00:00:00",
      "2027-01-01T00:00:00",
      "2027-02-01T00:00:00",
    ]);
  });

  it("makes one period of the whole range in total", () => {
    const from = utc("2026-01-01T00:00:00");
    const to = utc("2026-11-20T00:00:00");
    expect(boundaries(from, to, "total", "utc", 400)).toEqual([from, to]);
  });

  it("stops counting past the most periods it may cut", () => {
    const from = utc("2026-01-01T00:00:00");
    expect(boundaries(from, utc("2026-01-04T00:00:00"), "day", "utc", 3)).toHaveLength(4);
    expect(boundaries(from, utc("2026-01-05T00:00:00"), "day", "utc", 3)).toBeUndefined();
    expect(boundaries(from, utc("9999-01-01T00:00:00"), "day", "utc", 400)).toBeUndefined();
  });

  it("cuts at local midnights in the local time zone", () => {
    const from = new Date(2026, 10, 1, 9).getTime();
    const to = new Date(2026, 10, 3, 9).getTime();
    expect(boundaries(from, to, "day", "local", 400)).toEqual([
      from,
      new Date(2026, 10, 2).getTime(),
      new Date(2026, 10, 3).getTime(),
      to,
    ]);
  });
});
