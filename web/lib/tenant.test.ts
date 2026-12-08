import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import { Account } from "../../src/model.ts";
import { membership } from "./tenant.ts";

const account = (organizations: ReadonlyArray<unknown>) =>
  Schema.decodeUnknownSync(Account)({
    person: { id: "user_ada", email: "ada@example.test", name: "Ada", providers: ["google"] },
    organizations,
  });

describe("the organization the pages show", () => {
  it("is, by default, the one the person is in", () => {
    expect(membership(account([{ id: "org_default", name: "Acme", role: "member" }]))).toEqual({
      id: "org_default",
      name: "Acme",
    });
  });

  it("is none for someone in no organization", () => {
    expect(membership(account([]))).toBeNull();
  });
});
