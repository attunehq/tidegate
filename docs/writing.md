# Writing Tidegate documentation

Guidelines for writing and editing all Tidegate documentation: user-facing docs
(`docs/user-guide/`, `README.md`, `SUPPORT.md`, `docs/deploy.md`, `docs/operating.md`,
`docs/benchmarks.md`) and maintainer/agent docs (`DESIGN.md`, `AGENTS.md`). Read this before
drafting or updating any documentation.

## Voice and tone

Write in plain, direct, idiomatic US technical English, like a senior engineer explaining how the
system works to a smart teammate.

Avoid both extremes:

- **No marketing fluff or filler:** skip phrases like "empower your team", "seamlessly", "simply
  click", or "let's dive in".
- **No affected terseness or pseudo-literary prose:** prefer everyday phrasing over clipped or
  quirky constructions. Clarity beats cleverness.

## Phrasing patterns to avoid

| Avoid                                                                                     | Prefer                                                                                                | Why                                 |
| ----------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- | ----------------------------------- |
| "the pages" ("only on the pages", "sign in to the pages")                                 | "the web app" or the specific page name ("the Budgets page")                                          | Natural product terminology         |
| "a mail", "mail people", "mails nothing"                                                  | "an email", "email people", "sends no emails"                                                         | Standard US English                 |
| "the page's address", "the address your services call"                                    | "the URL", "the base URL"                                                                             | Standard developer terminology      |
| "answers `200`", "answers the budget's state"                                             | "returns `200`", "returns the budget's state"                                                         | Idiomatic HTTP/API language         |
| "names the budget", "names no page"                                                       | "identifies the budget", "doesn't match a page"                                                       | Avoids unnatural transitive "names" |
| "says so" ("the page says so", "its row says so")                                         | State what is actually shown ("the row shows **Not posting**", "the page notes this")                 | Specific and concrete               |
| "of its own" ("keys and budgets of its own", "a row of their own")                        | "its own keys and budgets", "a collapsible vendor row"                                                | Cuts filler phrasing                |
| "turns the sign-in away", "comes over unchecked", "leaves it to Tidegate"                 | "rejects the sign-in", "starts unchecked", "lets Tidegate generate one"                               | Plain, direct verbs                 |
| "ordinary rate" (for a tiered price's default rate)                                       | "base rate"                                                                                           | Standard pricing terminology        |
| "Pick a vendor to open its budgets, and again to fold them. Pick a budget for its panel." | "Click a vendor row to expand or collapse its budgets. Click any budget to open its detail panel."    | Clear UI actions                    |
| Fronted inversions ("Until a reservation has charged a meter, an admin can remove it.")   | Subject-first sentences ("An admin can delete a meter as long as no reservation has charged it yet.") | Easier to scan                      |

### Sentence clarity

- **Don't chain colons and semicolons.** If a sentence has three clauses glued together with
  colons, break it into two or three short sentences.
- **Don't stack vague pronouns.** Avoid repeating "it", "one", "ones", "that", and "there" across
  clauses when naming the thing ("the budget", "the meter", "the old key") removes ambiguity.
- **Go easy on em-dashes.** Use periods, commas, colons, and parentheses by default; keep
  em-dashes rare so paragraphs don't fall into a repetitive cadence.

## Structure and layout

- **Concepts first, reference tables at the bottom.** Put conceptual rules and workflows above
  long catalogs or changelogs (for example, `meters.md` explains units and mutability before the
  default meter tables; `deploy.md` keeps historical migration notes at the end).
- **Break up dense walls of text.** If a paragraph lists four or more vendor quirks, conditions,
  or error cases, use a bulleted list or table.
- **Group related micro-sections.** Prefer one `##` section with `###` subheadings over a flat
  sequence of tiny 3-line `##` sections (as in `budgets.md`'s `## Scoping and splitting`).
- **Keep each page in its lane.** Don't duplicate full explanations across pages; give one page
  ownership and link to it from others (for example, `organizations.md` owns sign-in, account
  linking, and invitations; `people.md` owns roles and team management).
- **Match the user journey.** The user guide's `_index.md` and `order` values flow from
  **Start here** to **Core concepts**, **Integrations**, and **Administration and billing**. When
  changing a feature's behavior, grep `docs/user-guide/` (including `_index.md`) so summaries and
  cross-references stay consistent.

## UI and accuracy conventions

- Format navigation paths as **Settings > Page** (such as **Settings > Keys**) and bold exact UI
  buttons, toggles, and labels (**New key**, **Duplicate as new**, **Not posting**).
- Quote user-facing error messages and banners verbatim when documenting troubleshooting flows.
- Never drop technical edge cases, limits, status codes, or invariants when simplifying wording.
- Keep `docs/user-guide/` oriented around Attune's hosted Tidegate (`tidegate.attune.inc`) and
  note self-hosted differences explicitly where relevant.

## Mechanical contracts enforced by tests

Several automated tests validate the docs directly. Respect these invariants:

1. **Published user guide URLs are permanent.** `src/guide.test.ts` checks `PUBLISHED`: never
   rename or delete a published file in `docs/user-guide/`. Add new published pages to `PUBLISHED`
   when introducing them.
2. **Strict frontmatter.** Every file in `docs/user-guide/` must start with `---` frontmatter
   containing exactly three fields, one per line: `title` (double-quoted string), `summary`
   (double-quoted string), and `order` (unique integer, with `_index.md` lowest).
3. **Plain inline links inside `docs/user-guide/`.** Attune's site rewrites only `(page.md)` and
   `(page.md#heading)` links: no reference-style links, titles, or relative `../` paths leaving
   `docs/user-guide/`. Use full `https://` URLs for links outside the guide. Preserve existing
   heading anchors when editing, or update every link that targets them.
4. **Default meter tables (`docs/user-guide/meters.md`).** `crates/tests/tests/it/domain_defaults.rs`
   asserts that every table row starting with ``| `id` |`` matches `default_meters()` exactly.
   Don't add non-meter table rows in that format or drop any meter row.
5. **Diagnostic SQL blocks (`docs/operating.md`).** `crates/tests/tests/it/store_operating.rs`
   extracts and executes every `sql` code block read-only against the live schema, and finds
   specific queries by their exact opening `--` comment line. Don't alter SQL blocks or their
   leading comments unless intentionally updating the query and its test.

## Verifying doc changes

Run `pnpm run fmt` and `pnpm run test` (which runs `src/guide.test.ts`), and run `pnpm signoff`
after committing and pushing (which also runs `domain_defaults` and `store_operating`).
