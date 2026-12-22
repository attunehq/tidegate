import { describe, expect, it } from "vitest";
import { Result } from "effect";
import { addressee, memberRequest, shownAddress } from "./people.ts";

describe("what an admin types to add a person", () => {
  it("is an email when it has an @ inside it, in lower case", () => {
    expect(addressee(" Ada@Example.com ")).toEqual({ email: "ada@example.com" });
  });

  it("is otherwise a GitHub username, with or without its @, in lower case", () => {
    expect(addressee("@Ada-L")).toEqual({ github: "ada-l" });
    expect(addressee("ada")).toEqual({ github: "ada" });
  });
});

describe("a request to add a person", () => {
  it("names them, with their role", () => {
    expect(
      Result.getOrThrow(
        memberRequest({ email: "ada@example.com" }, { role: "member", mail: false }),
      ),
    ).toEqual({ email: "ada@example.com", role: "member", mail: false });
    expect(Result.getOrThrow(memberRequest({ github: "ada" }, { role: "admin" }))).toEqual({
      github: "ada",
      role: "admin",
    });
  });

  it("is refused for the name the admin typed, in plain words", () => {
    const refusal = (typed: string) =>
      Result.getOrThrow(Result.flip(memberRequest(addressee(typed), { role: "member" }))).message;
    expect(refusal("Ada <ada@example.com>")).toBe(
      "Enter a plain email address, such as ada@example.com",
    );
    expect(refusal("ada_l")).toBe("Enter a GitHub username, such as ada");
  });
});

describe("how a member is shown", () => {
  it("names a GitHub account's no-reply address by its login", () => {
    expect(shownAddress("583231+ada@users.noreply.github.com")).toBe("@ada on GitHub");
  });

  it("shows any other email as it is", () => {
    expect(shownAddress("ada@example.com")).toBe("ada@example.com");
    expect(shownAddress("ada+tidegate@users.noreply.github.com")).toBe(
      "ada+tidegate@users.noreply.github.com",
    );
  });
});
