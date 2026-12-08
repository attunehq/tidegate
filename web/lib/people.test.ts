import { describe, expect, it } from "vitest";
import { addressee, shownAddress } from "./people.ts";

describe("what an admin types to add a person", () => {
  it("is an email when it has an @ inside it, in lower case", () => {
    expect(addressee(" Ada@Example.com ")).toEqual({ email: "ada@example.com" });
  });

  it("is otherwise a GitHub username, with or without its @, in lower case", () => {
    expect(addressee("@Ada-L")).toEqual({ github: "ada-l" });
    expect(addressee("ada")).toEqual({ github: "ada" });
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
