// The user guide's pages are in docs/user-guide. Attune's site fetches them from
// main when it builds and renders them at GUIDE: it reads each page's frontmatter, orders the pages
// by `order`, and turns a link to another page, such as `budgets.md`, into that page's address.
// The site's build doesn't run on this repository's pull requests, so a page that reads well here
// can still break the site's build, or a link on it. These checks guard that contract from this
// side.
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { GUIDE } from "./guide.ts";

const DIRECTORY = "docs/user-guide";
/** The guide's first page, which the site serves at the guide's own address. */
const FIRST = "_index";
/**
 * Every page whose address the site has published, in its llms.txt and its sitemap, for agents
 * and people to come back to. A page's file name is its address, so none of these is renamed or
 * removed; add a page here once it is published.
 */
const PUBLISHED = [
  "_index",
  "meters",
  "prices",
  "budgets",
  "apps",
  "environments",
  "spend",
  "reservations",
  "keys",
  "services",
  "agents",
  "people",
  "history",
  "retention",
  "getting-started",
  "organizations",
  "plans",
  "performance",
];

type Frontmatter = { title: string; summary: string; order: number };
type Page = { name: string; frontmatter: Frontmatter; prose: string };

/**
 * A page's frontmatter: exactly `title` and `summary`, each a double-quoted string, and `order`,
 * a whole number, one to a line. The site parses it as YAML; this is the part of YAML the guide
 * uses, so anything else is a mistake rather than a style.
 */
function frontmatter(name: string, block: string): Frontmatter {
  const fields = new Map<string, unknown>();
  for (const line of block.split("\n")) {
    const match = /^(\w+): (.+)$/.exec(line);
    if (match?.[1] === undefined || match[2] === undefined || fields.has(match[1])) {
      throw new Error(`${name}: frontmatter line ${JSON.stringify(line)} is not a new key: value`);
    }
    const value: unknown = JSON.parse(match[2]);
    fields.set(match[1], value);
  }
  const { title, summary, order } = Object.fromEntries(fields);
  if (
    fields.size !== 3 ||
    typeof title !== "string" ||
    title.trim() === "" ||
    typeof summary !== "string" ||
    summary.trim() === "" ||
    !Number.isInteger(order) ||
    typeof order !== "number"
  ) {
    throw new Error(
      `${name}: frontmatter must be exactly title (a string), summary (a string), and order (a whole number)`,
    );
  }
  return { title, summary, order };
}

/** The page's markdown with code blocks blanked, so no line in one is read as a heading or link. */
function prose(body: string): string {
  let fenced = false;
  return body
    .split("\n")
    .map((line) => {
      if (/^\s*(```|~~~)/.test(line)) {
        fenced = !fenced;
        return "";
      }
      return fenced ? "" : line;
    })
    .join("\n");
}

function pages(): Page[] {
  return readdirSync(DIRECTORY)
    .filter((file) => file.endsWith(".md"))
    .map((file) => {
      const source = readFileSync(join(DIRECTORY, file), "utf8");
      const match = /^---\n([\s\S]*?)\n---\n/.exec(source);
      if (match?.[1] === undefined) throw new Error(`${file}: no frontmatter`);
      return {
        name: file.slice(0, -3),
        frontmatter: frontmatter(file, match[1]),
        prose: prose(source.slice(match[0].length)),
      };
    });
}

/**
 * A heading's anchor, as the site makes it (rehype-slug, which slugs as GitHub does): the heading's
 * text, with code kept and emphasis and links' addresses dropped, lowercased, punctuation dropped,
 * spaces to hyphens, and a repeat suffixed -1, -2, and so on.
 */
function anchors(page: Page): Set<string> {
  const seen = new Map<string, number>();
  const result = new Set<string>();
  for (const [, heading] of page.prose.matchAll(/^#{1,6}\s+(.+?)\s*#*\s*$/gm)) {
    const text = (heading ?? "")
      .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
      .split(/(`[^`]*`)/)
      .map((part, index) => (index % 2 === 1 ? part.slice(1, -1) : part.replace(/[*_]+/g, "")))
      .join("");
    const slug = text
      .toLowerCase()
      .replace(/[^\p{L}\p{M}\p{N}\p{Pc} -]/gu, "")
      .replace(/ /g, "-");
    const count = seen.get(slug) ?? 0;
    seen.set(slug, count + 1);
    result.add(count === 0 ? slug : `${slug}-${count}`);
  }
  return result;
}

/**
 * Every link on a page, outside code: each inline link's destination, as written between its
 * parentheses, and each reference definition, which the site doesn't rewrite.
 */
function links(page: Page): { target: string; reference: boolean }[] {
  const text = page.prose.replace(/`[^`]*`/g, "");
  return [
    ...[...text.matchAll(/\]\(([^)]*)\)/g)].map(([, target]) => ({
      target: target ?? "",
      reference: false,
    })),
    ...[...text.matchAll(/^\s*\[[^\]]+\]:\s*(\S+)/gm)].map(([, target]) => ({
      target: target ?? "",
      reference: true,
    })),
  ];
}

describe("the user guide", () => {
  const guide = pages();
  const byName = new Map(guide.map((page) => [page.name, page]));

  it("has its first page, and gives every page a title, a summary, and an order", () => {
    // Reading the pages checks their frontmatter; this names the pages that were read.
    expect(byName.has(FIRST)).toBe(true);
    expect(guide.length).toBeGreaterThan(1);
  });

  it("orders its pages one way, with the first page first", () => {
    const orders = guide.map((page) => page.frontmatter.order);
    expect(new Set(orders).size, "two pages share an order").toBe(orders.length);
    expect(Math.min(...orders)).toBe(byName.get(FIRST)?.frontmatter.order);
  });

  it("links between its pages by file, and every link reaches a page and a heading on it", () => {
    const broken: string[] = [];
    for (const page of guide) {
      for (const { target, reference } of links(page)) {
        // A full address leaves the guide, and is the page's to get right.
        if (/^[a-z][a-z0-9+.-]*:\S*$/i.test(target)) continue;
        // The site rewrites exactly `](page.md)` and `](page.md#heading)`, nothing else: no title,
        // no angle brackets, no spaces, no reference definition.
        const match = reference ? null : /^(?:([\w-]+)\.md)?(?:#([^\s#]+))?$/.exec(target);
        const name = match?.[1] ?? page.name;
        const linked = byName.get(name);
        if (match === null || target === "") {
          // A path out of the guide works neither on the site nor, while this repository is
          // private, on GitHub; a path on the site breaks here. Link to those by full address.
          broken.push(
            `${page.name}.md: ${target} is not a plain inline link to a page's file, such as (budgets.md)`,
          );
        } else if (linked === undefined) {
          broken.push(`${page.name}.md: ${target} names no page`);
        } else if (match[2] !== undefined && !anchors(linked).has(match[2])) {
          broken.push(`${page.name}.md: ${target} names no heading on ${name}.md`);
        }
      }
    }
    expect(broken).toEqual([]);
  });

  it("keeps every page whose address is published", () => {
    expect(PUBLISHED.filter((name) => !byName.has(name))).toEqual([]);
  });

  it("has every page that the app, the server, and this repository's documents name", () => {
    // What ships and what people read: the code and the documents, tracked or new, and not
    // deleted from the working tree. Not the guide's own pages, which the test above checks, and
    // not the tests, whose page names can be made up to exercise the code.
    const files = execFileSync(
      "git",
      [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
        ":!docs/user-guide",
        ":!crates/tests",
        ":!e2e",
        ":!*.test.ts",
      ],
      { encoding: "utf8" },
    )
      .split("\0")
      .filter((file) => /\.(ts|tsx|rs|md)$/.test(file) && existsSync(file));
    const site = GUIDE.replace(/[.]/g, "\\.");
    const named = new Map<string, Set<string>>();
    for (const file of files) {
      const source = readFileSync(file, "utf8");
      const names = [
        // An address, such as https://attune.inc/tidegate/docs/budgets.md.
        ...[
          ...source.matchAll(new RegExp(`${site}(?:/([\\w-]+?))?(?:\\.md)?(?![\\w/-])`, "g")),
        ].map(([, name]) => name ?? FIRST),
        // A page by name, as the app's code links to it.
        ...[...source.matchAll(/guidePage\("([\w-]+)"\)/g)].map(([, name]) =>
          name === "introduction" ? FIRST : (name ?? ""),
        ),
        ...[...source.matchAll(/\$\{GUIDE\}\/([\w-]+?)(?:\.md)?(?![\w-])/g)].map(
          ([, name]) => name ?? "",
        ),
      ];
      for (const name of names) named.set(name, (named.get(name) ?? new Set()).add(file));
    }

    // The server's instructions to agents name pages; finding them shows the search still works.
    expect([...(named.get("budgets") ?? [])]).toContain("crates/server/src/mcp/mod.rs");
    const missing = [...named]
      .filter(([name]) => !byName.has(name))
      .map(([name, sources]) => `${name}.md, named in ${[...sources].join(", ")}`);
    expect(missing).toEqual([]);
  });
});
