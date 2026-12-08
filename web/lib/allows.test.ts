import { describe, expect, it } from "vitest";
import type { Capability } from "../../src/model.ts";
import { allows } from "./allows.ts";

const ADMIN: readonly Capability[] = ["read", "define", "audit", "keys", "members", "leave"];

describe("allows", () => {
  it("answers as the API does", () => {
    expect(allows(ADMIN, {}, "define")).toBe(true);
    expect(allows(["read", "audit", "leave"], {}, "define")).toBe(false);
  });

  it("allows nothing until the answer arrives", () => {
    expect(allows(undefined, {}, "read")).toBe(false);
  });

  it("allows only reading in an organization shown read-only", () => {
    const readOnly = { readOnly: true };
    expect(allows(ADMIN, readOnly, "read")).toBe(true);
    expect(allows(ADMIN, readOnly, "audit")).toBe(true);
    for (const change of ["define", "keys", "members", "leave"] as const)
      expect(allows(ADMIN, readOnly, change)).toBe(false);
  });
});
