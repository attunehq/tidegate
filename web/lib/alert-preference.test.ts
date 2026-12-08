import { describe, expect, it } from "vitest";
import { type AlertDefaults, preferenceWords } from "./alert-preference.ts";

const admin: AlertDefaults = {
  role: "admin",
  organization: "Acme",
  confirmedAddress: null,
};
const member: AlertDefaults = { ...admin, role: "member" };
const withAddress: AlertDefaults = { ...admin, confirmedAddress: "alerts@acme.test" };

describe("preferenceWords", () => {
  it("follows the role's default until the person chooses", () => {
    expect(preferenceWords({ setting: null }, admin)).toEqual({
      on: true,
      why: "On (default for admins when no alert address is set)",
    });
    expect(preferenceWords({ setting: null }, member)).toEqual({
      on: false,
      why: "Off (default for members)",
    });
  });

  it("turns an admin's default off once the organization has a confirmed alert address", () => {
    expect(preferenceWords({ setting: null }, withAddress)).toEqual({
      on: false,
      why: "Off (alerts go to alerts@acme.test instead of admins by default)",
    });
  });

  it("keeps the person's own choice over either default", () => {
    expect(preferenceWords({ setting: true }, member)).toEqual({
      on: true,
      why: "On (your preference)",
    });
    expect(preferenceWords({ setting: false }, admin)).toEqual({
      on: false,
      why: "Off (your preference)",
    });
    expect(preferenceWords({ setting: true }, withAddress).on).toBe(true);
  });
});
