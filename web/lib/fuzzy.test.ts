import { describe, expect, it } from "vitest";
import { fuzzyFilter, fuzzyScore } from "./fuzzy.ts";

describe("fuzzyScore", () => {
  it("matches a query's characters in order, not necessarily together, whatever their case", () => {
    expect(fuzzyScore("gpt5in", ["gpt-5-input"])).not.toBeNull();
    expect(fuzzyScore("GPT", ["gpt-5-input"])).not.toBeNull();
    expect(fuzzyScore("ni", ["gpt-5-input"])).toBeNull();
    expect(fuzzyScore("gpt6", ["gpt-5-input"])).toBeNull();
  });

  it("needs every word of the query, each in any of the item's names", () => {
    const names = ["gpt-5-input", "openai", "gpt-5 input tokens"];
    expect(fuzzyScore("openai input", names)).not.toBeNull();
    expect(fuzzyScore("  openai   input ", names)).not.toBeNull();
    expect(fuzzyScore("anthropic input", names)).toBeNull();
  });

  it("folds case beyond ASCII, and takes punctuation literally", () => {
    expect(fuzzyScore("ΟΣ", ["ΟΣΑ"])).not.toBeNull();
    expect(fuzzyScore("über", ["ÜBER-API"])).not.toBeNull();
    expect(fuzzyScore("a.b", ["a.b"])).not.toBeNull();
    expect(fuzzyScore("(", ["gpt-5"])).toBeNull();
    expect(fuzzyScore("[*", ["a[*]"])).not.toBeNull();
  });

  it("scores a word where it matches best, of every place it appears", () => {
    expect(fuzzyScore("tokens", ["xtokens-tokens"])).toBeGreaterThan(
      fuzzyScore("tokens", ["xtokens"]) ?? Infinity,
    );
  });

  it("matches everything for an empty query", () => {
    expect(fuzzyScore("", ["anything"])).toBe(0);
    expect(fuzzyScore("   ", ["anything"])).toBe(0);
  });

  it("scores characters together, and at the start of a word, above ones scattered", () => {
    const score = (query: string, name: string) => fuzzyScore(query, [name]) ?? -1;
    expect(score("input", "gpt-5-input")).toBeGreaterThan(score("input", "gpt-5-i-n-p-u-t"));
    expect(score("out", "opus-output")).toBeGreaterThan(score("out", "haiku-shout"));
    expect(score("opus", "opus")).toBeGreaterThan(score("opus", "opus-output"));
    expect(score("opus", "opus-output")).toBeGreaterThan(score("opus", "claude-opus-output"));
  });
});

describe("fuzzyFilter", () => {
  const meters = ["gpt-5-input", "gpt-5-output", "opus-input", "opus-output", "embeddings"];

  it("keeps the matches, the best first, and of those as good, the shorter", () => {
    // The scattered o-u-t in opus-input matches too, below the two that have it together.
    expect(fuzzyFilter(meters, "out", (each) => [each])).toEqual([
      "opus-output",
      "gpt-5-output",
      "opus-input",
    ]);
    expect(fuzzyFilter(meters, "opout", (each) => [each])).toEqual(["opus-output"]);
    expect(fuzzyFilter(meters, "emb", (each) => [each])).toEqual(["embeddings"]);
    // As well matched, the shorter first.
    expect(fuzzyFilter(["gpt-5-cached-input", "gpt-5-input"], "gpt5in", (each) => [each])).toEqual([
      "gpt-5-input",
      "gpt-5-cached-input",
    ]);
    expect(fuzzyFilter(meters, "xyz", (each) => [each])).toEqual([]);
  });

  it("keeps everything, in order, for an empty query", () => {
    expect(fuzzyFilter(meters, "", (each) => [each])).toEqual(meters);
  });
});
