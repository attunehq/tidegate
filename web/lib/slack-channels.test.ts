import { describe, expect, it } from "vitest";
import { AppId, BudgetId } from "../../src/model.ts";
import { channelGets, channelPosts, listed } from "./slack-channels.ts";

describe("what a Slack channel gets", () => {
  const chosen = (budgets: string[], apps: string[]) =>
    ({
      _tag: "Chosen",
      budgets: budgets.map((id) => BudgetId.make(id)),
      apps: apps.map((id) => AppId.make(id)),
    }) as const;

  it("says every budget's, or the chosen budgets' and apps'", () => {
    expect(channelGets({ _tag: "All" })).toBe("all budgets");
    expect(channelGets(chosen(["daily"], []))).toBe("daily");
    expect(channelGets(chosen(["daily", "search"], ["web"]))).toBe(
      "daily and search, plus all budgets for app web",
    );
    expect(channelGets(chosen([], ["web", "mobile", "api"]))).toBe(
      "all budgets for apps web, mobile, and api",
    );
  });

  it("says a chosen budget by its name, where it finds one, else by its id", () => {
    const names: Record<string, string> = { bgt_0123456789: "OpenAI monthly" };
    const nameOf = (id: string) => names[id] ?? id;
    expect(channelGets(chosen(["bgt_0123456789", "gone"], ["web"]), nameOf)).toBe(
      "OpenAI monthly and gone, plus all budgets for app web",
    );
  });

  it("says when every choice was removed, apart from a channel set to get none", () => {
    expect(channelGets(chosen([], []))).toBe("nothing (selected budgets and apps were removed)");
    expect(channelGets({ _tag: "None" })).toBe("none");
  });

  it("says access changes beside budget alerts, or alone", () => {
    expect(channelPosts({ _tag: "All" }, false)).toBe("all budgets");
    expect(channelPosts({ _tag: "All" }, true)).toBe("all budgets and access changes");
    expect(channelPosts({ _tag: "None" }, true)).toBe("access changes");
    expect(channelPosts(chosen(["daily", "search"], []), true)).toBe(
      "daily and search, and access changes",
    );
  });

  it("lists words as a sentence does", () => {
    expect(listed([])).toBe("");
    expect(listed(["a"])).toBe("a");
    expect(listed(["a", "b"])).toBe("a and b");
    expect(listed(["a", "b", "c"])).toBe("a, b, and c");
  });
});
