import { describe, expect, it } from "vitest";
import { alertSet, allowsAlerts, windowElapsed } from "./alerts.ts";
import type { Alert } from "./model.ts";

const hour = 60 * 60 * 1000;
const day = 24 * hour;

describe("allowsAlerts", () => {
  it("allows windows of a day or longer, and of calendar months, as the server does", () => {
    expect(allowsAlerts({ _tag: "Duration", milliseconds: day })).toBe(true);
    expect(allowsAlerts({ _tag: "Duration", milliseconds: day - 1 })).toBe(false);
    expect(allowsAlerts({ _tag: "Duration", milliseconds: hour })).toBe(false);
    expect(allowsAlerts({ _tag: "Months", count: 1 })).toBe(true);
  });
});

describe("alertSet", () => {
  it("orders spent before pace, each by percent, and keeps each alert once", () => {
    const alerts: Alert[] = [
      { kind: "pace", percent: 100 },
      { kind: "spent", percent: 100 },
      { kind: "pace", percent: 80 },
      { kind: "spent", percent: 50 },
      { kind: "spent", percent: 100 },
    ];
    expect(alertSet(alerts)).toEqual([
      { kind: "spent", percent: 50 },
      { kind: "spent", percent: 100 },
      { kind: "pace", percent: 80 },
      { kind: "pace", percent: 100 },
    ]);
  });
});

describe("windowElapsed", () => {
  // A ten-day window, so a tenth of it is one day.
  const window = { start: 0, end: 10 * day };

  it("is the share of the window that has passed", () => {
    expect(windowElapsed(window, 2.5 * day)).toBe(0.25);
    expect(windowElapsed(window, 5 * day)).toBe(0.5);
  });

  it("waits for a tenth of the window, as the server's pace alert does", () => {
    expect(windowElapsed(window, day - 1)).toBeNull();
    expect(windowElapsed(window, day)).toBe(0.1);
  });

  it("reads a window that has just ended as wholly passed", () => {
    expect(windowElapsed(window, 11 * day)).toBe(1);
  });
});
