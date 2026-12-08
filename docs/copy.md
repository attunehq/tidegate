# Writing UI Copy

Guidelines for user-facing text in Tidegate: the web app (`web/`), metadata (`index.html`), and
server-rendered HTML pages (`crates/domain/src/sign_in.rs`, `crates/server/src/slack.rs`).

## Voice

Write plain, modern product English: direct, concise, and scannable. Aim for the clarity of tools
like Linear or Stripe — never a literary essay, and never a raw echo of backend types or API method
names.

- Prefer everyday words and active verbs over formal or inverted phrasing.
- Address the user naturally ("you", "your organization", "your services") instead of distant
  third-person ("the person", "a reader", "one").
- Never write "This Tidegate" ("This Tidegate doesn't post to Slack"). Say what's true for the
  deployment: "Slack alerts aren't enabled on this server", "Email is off on this server", or
  "No GitHub App is configured on this server."

## Cut unneeded copy and eyebrows

Before writing a line of copy, check whether the layout or controls already communicate it.

- **Skip redundant eyebrows.** Don't place a muted label above something that already has context
  from navigation or hierarchy (for example, no `Settings` eyebrow above the Settings sub-nav when
  `Settings` is already active in the sidebar, and no `Within its limit` eyebrow above a budget's
  title when the gauge sits directly underneath).
- **Stay quiet when everything is fine.** Don't render positive status banners just to fill empty
  space (e.g. no "Every meter has a price and a budget." banner above the meters list).
- **Don't restate the controls below.** Omit dialog descriptions that merely summarize the two
  buttons underneath them (e.g. don't write "Have your agent set it up, or fill in the form
  yourself" above cards labeled `Set up with your agent` and `Set up manually`).
- **Don't recite refusal edge cases in confirmations.** A confirmation dialog should state what
  will happen if the action succeeds and whether it can be undone. If the server rejects the action
  (for example, removing a meter with recorded spend), let the error message explain why.
- **Avoid stacked onboarding layers.** Don't repeat the same setup instructions across a page
  subtitle, an inline banner, and an empty state.

## Patterns to avoid

| Avoid                                                                                 | Prefer                                                                        | Why                                   |
| ------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- | ------------------------------------- |
| `replaces the one of that provider linked before`                                     | `replaces the existing account for that provider`                             | Stacked pronouns and inverted clauses |
| `One lasts 30 days from when it last renewed its sign-in, which it does as it works.` | `…stay active for 30 days after their last use.`                              | Over-explained, unnatural cadence     |
| `each counted apart` / `apart for each member`                                        | `tracked separately` / `split by member`                                      | Archaic phrasing                      |
| `This Tidegate sends no mail`                                                         | `Email is off on this server`                                                 | Awkward product self-reference        |
| `Define app` / `Define budget` / `Define meter`                                       | `Create app` / `Create budget` / `Create meter`                               | Echoing API verbs in UI buttons       |
| `Nothing` (in dropdowns)                                                              | `None`                                                                        | Standard UI convention                |
| `Lasts until` (table header)                                                          | `Expires`                                                                     | Standard UI convention                |
| `Counting from` / `Each window lasts`                                                 | `Start time` / `Window length`                                                | Clearer field labels                  |
| `Vendor` + `Vendor's name`                                                            | `Vendor` + `Vendor meter`                                                     | Avoids looking like a duplicate field |
| `Duplicate as new`                                                                    | `Duplicate`                                                                   | Redundant                             |
| `Each day's numbers`                                                                  | `Daily totals`                                                                | Cleaner summary label                 |
| `Not here` / `Something broke`                                                        | `Page not found` / `Something went wrong`                                     | Clearer error headings                |
| `Tidegate answered in a way this page doesn't understand.`                            | `Received an unexpected response. Reload the page to get the latest version.` | Blaming "this page" reads robotically |

## Terminology and conventions

- **Casing:** Sentence case for headings, buttons, labels, table headers, and menu items. Always
  capitalize `ID` (not `Id`), `API`, `URL`, `UTC`, and `MCP`.
- **Action verbs:**
  - `Create` for new resources (`Create app`, `Create meter`, `Create budget`, `Create key`) and
    `Add` for attaching existing things (`Add person`, `Add channel`).
  - `Save` for editing existing settings (`Save limit`, `Save price`, `Save alerts`, `Save`).
  - `Remove` for deleting/detaching resources, `Revoke` for API keys, `Disconnect` for connected
    agents and GitHub installations, `Duplicate` for copying a budget.
- **Hierarchy & scope:** Use `Parent budget` / `Sub-budgets` (not `Within` / `Narrower`), `All`
  (not `Every`), `Selected` (not `Chosen`), and `None (organization-wide)` (not
  `None: the organization's`).
- **In-app navigation pointers:** Format paths as `Settings → Alerts`, `Settings → People`,
  `Settings → Your account`. Always verify the current route when referencing another page.

## By surface

- **Empty states:** Keep to one crisp sentence. When a non-admin can't act, say `Ask an admin to …`
  rather than `An admin defines them.`
- **Help popovers & field descriptions:** One or two sentences explaining _what it affects_ or
  _expected format_. Never restate the field label.
- **Confirmation dialogs:** Name the concrete side effects (e.g. `This will also remove 2 budgets
  and 1 price.`) and state `This can't be undone.` when irreversible.
- **Error messages (`web/lib/api.ts`, form validators):** Say what failed and what the user can do
  next in plain language. Use `Enter …` rather than `Write …` in input validation errors.
- **History / audit log (`web/app/history.tsx`):** Concise active past-tense phrases that read
  cleanly after the actor's name (e.g. `created budget daily on tokens with a $5.00 limit`,
  `changed ada@example.com's role from member to admin`).
- **Server-rendered pages (`crates/domain/src/sign_in.rs`, `crates/server/src/slack.rs`):** Match
  the web app's voice and navigation pointers so error and refusal screens feel like part of the
  same product.
