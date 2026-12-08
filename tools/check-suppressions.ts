// Rejects a suppression that does not say why it is safe, since a bare suppression opens the same
// hole as a cast. It runs outside the linter because a lint directive can silence any lint rule,
// including one that checks directives. `typescript/ban-ts-comment` owns the reasons on
// TypeScript's own `@ts-expect-error`.
//
// It reads every line as text rather than parsing comments: tsc-rs honors Effect's directives
// anywhere in a file, string literals included. A string that only mentions a directive fails too;
// give it a reason or reword it.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

// `[s]` keeps the Effect pattern from matching this line.
const SUPPRESSION =
  /(?:oxlint|eslint)-disable(?:-next-line|-line)?\b|@effect-diagnostic[s](?:-next-line)?\b/g;
const REASON = /\s--\s+\S/;
// Every extension oxlint lints.
const SOURCES = ["ts", "mts", "cts", "tsx", "js", "mjs", "cjs", "jsx"].map((ext) => `*.${ext}`);

const git = (...args: string[]) =>
  execFileSync("git", args, { encoding: "utf8" })
    .split("\n")
    .filter((file) => file !== "");
// Tracked files deleted from the working tree are listed as cached but cannot be read.
const deleted = new Set(git("ls-files", "--deleted"));
const files = git(
  "ls-files",
  "--cached",
  "--others",
  "--exclude-standard",
  "--",
  ...SOURCES,
  ":!.agents",
  ":!.claude",
).filter((file) => !deleted.has(file));

const problems: string[] = [];
for (const file of files) {
  readFileSync(file, "utf8")
    .split("\n")
    .forEach((line, index) => {
      for (const match of line.matchAll(SUPPRESSION)) {
        if (!REASON.test(line.slice(match.index + match[0].length))) {
          problems.push(`${file}:${index + 1}: \`${match[0]}\` needs a reason after \` -- \``);
        }
      }
    });
}

if (problems.length > 0) {
  console.error(problems.join("\n"));
  process.exitCode = 1;
}
