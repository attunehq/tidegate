# Design

Services that call usage-priced APIs (model providers, Pipedream, Google Maps) need a way to cap
spend and track where it goes. Tidegate holds those budgets. Before making a paid call, a service
reserves the estimated cost in Tidegate and then makes the vendor call directly. Tidegate grants or
denies the reservation and records the spend; all vendor request details stay with the caller.

The ledger and HTTP API are built: API keys, apps, environments, meters, prices, budgets,
reservations, settlements, and change history, stored in Postgres (see [Storage](#storage)).
Services authenticate with API keys, and people sign in with Google or GitHub (see
[Trust](#trust)). A single container image serves the API, organization and role management (see
[Server](#server)), the web app (see [Web app](#web-app)), and the MCP server for agents acting on
behalf of users (see [MCP](#mcp)). Vendor usage reconciliation is designed but not yet built.

## Model

- **Tenant.** An organization (the company running Tidegate). The community binary holds a single
  organization (see [One organization](#one-organization)). All tenant state lives in Postgres rows
  keyed by tenant ID: name, members, API keys, apps, meters, budgets and alerts, prices,
  reservations, alert address, Slack channels, outbound email and Slack queues, and change history.
- **Person.** A user who signs in, identified by email and linked sign-in accounts (Google, and
  GitHub when linked or added by an admin). A person can belong to the organization as an admin or
  member, or belong to no organization after removal. People are global to Tidegate rather than
  scoped to a tenant: a person's row outlives their membership, which is stored in a separate table.
- **App.** A service or product within an organization whose spend is tracked separately. An app is
  an internal cost center, not a separate tenant, and consists solely of its ID. Meters and prices
  are organization-wide because they describe vendors; API keys and budgets can be scoped to an app
  or to the entire organization. An admin can remove an app (along with its budgets) as long as no
  API key or reservation references it, freeing its ID for reuse. Once any reservation belongs to
  an app, deletion is rejected so historical spend never loses its app attribution.
- **Environment.** Where a service runs, such as `production`, `staging`, or `development`.
  Environments are just names and don't need to be created or deleted beforehand: an organization's
  environments are `production` plus every environment referenced by an API key, budget, or
  reservation, queried directly from those tables. Like apps, environments come from the API key
  rather than the request body, so a service can't bypass production budgets by claiming to run in
  another environment. Services use a separate API key per environment, just as they use separate
  secrets. Keys and reservations created before environments existed belong to `production`. Unlike
  apps, every key and reservation has an environment, so it is never null.
- **API key.** Credentials that let a service act for an organization. A `spender` key can reserve,
  settle, and read apps, meters, prices, budgets, and spend. A `manager` key can also create and
  manage apps, meters, prices, and budgets. No API key can view or manage API keys. Each key is
  permanently bound at creation to one app (or none, meaning organization-wide, as with keys
  created before apps existed) and one environment (`production` by default). Keys never expire;
  Tidegate records when each key was last used.
- **History.** An ordered, append-only audit log of every change to an organization's apps, meters,
  prices, budgets, alerts, alert address, Slack channels, keys, and members. Each entry records the
  actor (a person, an API key, or the deployment itself), the timestamp, and what changed (for
  example, a budget limit's old and new values). The only mutation allowed on history is person
  erasure, which redacts the erased person's email and label (see [Ending](#ending)). Reservations
  and settlements are spend records rather than configuration changes and are not logged in history.
  Deleting a meter records the cascading removal of each of its budgets (by ID) and prices (by start
  time) before the meter's own removal; deleting an app records each of its budgets' removals before
  its own. A custom deployment can also append its own entries (see [Trust](#trust)).
- **Meter.** A billable unit from a vendor, counted in whole integers such as model tokens,
  Pipedream credits, or API calls. Vendors that bill directly in currency use a meter counted in
  micro-dollars (millionths of a dollar), which provides enough precision for fractional per-call
  rates such as Cloud KMS's $0.000015 per operation. A meter's ID, vendor, and vendor meter name
  are immutable once created. Tidegate does not store a unit label (the unit is implicitly whatever
  reservations report), so if a vendor changes billing units, you must create a new meter. Unit costs
  are stored separately as prices (below) and can change over time. An admin can delete a meter
  (with its budgets and prices) as long as no reservation has charged it, freeing its ID; once any
  reservation charges it (settled or not), deletion is rejected to preserve spend history.

  Every organization starts with **default meters** covering widely used usage-priced APIs
  (`crates/domain/src/defaults.rs`, listed in the user guide's Meters page). Once created, default
  meters belong to the organization like custom meters, can be deleted normally, and appear in
  history as created by Tidegate (`Actor::Deployment`, labeled `Tidegate`). They are stored as data
  rather than code fallbacks because services and budgets reference concrete meter rows. Default
  meters ship in append-only revisions so every organization receives every revision regardless of
  when it was created (decided 2026-12-04): new organizations receive all revisions at creation, and
  existing organizations receive newly appended revisions during `tidegate migrate` on deploy.
  Always append a new revision rather than editing an existing one. `tenants.defaults` tracks how
  many revisions each organization has received so revisions are never re-applied and deleted
  default meters are never re-added. A revision only creates meters the organization doesn't already
  have; any existing meter with the same ID keeps its own definition and prices. Revisions define
  meters only: revision 1 defines vendor meters, revision 2 adds GitHub Actions runner meters (one
  per SKU), and revision 3 is an empty placeholder kept for revision numbering after list prices
  moved to the deployment level (below).

- **Labels.** Arbitrary string key-value pairs attached to a reservation, such as `member` or
  `job`.
- **Budget.** A spend cap per time window, denominated either in a single meter's units or in
  micro-dollars across one or more meters (where each reservation line is priced at its meter's rate
  at reservation time). Multi-meter budgets always use micro-dollars because different meters' units
  can't be summed directly; a dollar budget across a vendor's meters caps total vendor spend
  regardless of which model a call uses.

  Budgets can be scoped to the whole organization or a single app, and to all environments or a
  single environment. Overlapping scopes apply simultaneously, so an app's reservation must satisfy
  both the app's budgets and organization-wide budgets. Budgets can also filter on exact label
  values (`job=summary`) and split by label keys to enforce the limit independently per value (for
  example, splitting by `member` caps each member individually). Reservations missing a required
  split label are ignored by that budget. A rate limit is simply a unit budget on a call-counting
  meter. Tidegate does not support splitting a single budget across apps or environments; create
  separate budgets instead, since limits for production and development rarely match anyway.

  Every budget has an immutable **ID** (used by the API, agents, links, and ledger: either
  caller-supplied or generated as `bgt_` followed by 10 random base-36 characters) and a mutable
  display **name** (single-line text, 1 to 128 trimmed characters, case-insensitively unique among
  non-archived budgets, renamable with history). Budgets created before names existed use their ID
  as their name (decided 2026-12-05). A budget's meters (stored as a sorted set of IDs), unit, app,
  environment, labels, split keys, and window are immutable; changing any of them requires archiving
  the budget and creating a new one with a new ID. Limits can be updated at any time and apply to
  subsequent reservations.

  A budget's status is `active`, `frozen`, or `archived`. A frozen budget denies every matching
  reservation regardless of current spend, allowing an admin to halt spend immediately without
  losing the budget definition. An archived budget does not track or deny reservations, but retains
  its ID and definition for historical reference; restoring it resumes tracking from the next
  reservation. Budgets are never deleted standalone; they are only deleted when a meter or app they
  depend on is deleted.

- **Alerts.** Notifications sent when a budget's spend approaches its limit (see [Alerts](#alerts)).
  Each alert triggers at a threshold between 1% and 1000% of the limit, either when actual spend
  reaches that percentage (`spent`) or when projected spend at the current window's pace would reach
  it before the window resets (`pace`). A budget can have up to 10 unique alerts, ordered by kind
  and then percent. New budgets default to `spent` at 100% and `pace` at 100%, except for budgets
  with windows shorter than a day (rate limits reset too quickly for alerts to be useful, so alerts
  are disallowed on them). An organization can configure one shared alert email address (such as a
  team mailing list), which receives alerts once confirmed via a verification link. Each member can
  also opt in or out of email alerts: by default, admins receive email alerts when no confirmed
  organization alert address is set, and non-admin members do not. Users who have never signed in
  never receive alert emails.
- **Window.** Budgets evaluate spend across contiguous repeating windows anchored at a timestamp.
  Callers specify a window length (either a fixed duration or a number of calendar months) and an
  optional anchor. If omitted, the window defaults to one calendar month anchored at the budget's
  first reservation. Calendar-month windows calculate boundaries in UTC and clamp to the last day of
  shorter months (a January 31 anchor starts windows on February 28/29, then March 31). Explicit
  anchors repeat both forward and backward, allowing future anchors; first-reservation anchors have
  no prior windows, so a concurrent reservation with an earlier timestamp still counts in the first
  window. All splits of a budget share the same windows.
- **Price.** The dollar cost of a meter's units, used for dollar spend reports and micro-dollar
  budgets (unit budgets ignore prices). Prices are specified as micro-dollars per N units (matching
  vendor rate cards, such as $2.50 per million tokens as `2,500,000` micro-dollars per `1,000,000`
  units), so individual units can cost fractions of a micro-dollar. Each price has a start timestamp
  and stays in effect until the meter's next price starts, so prices never overlap. Spend before a
  meter's earliest price is unpriced. Spend is priced dynamically at read time using the price active
  when each reservation was made, so adding or removing a price retroactively reprices spend in both
  reports and dollar budgets. Setting a different price at an existing start timestamp is rejected;
  removing a price extends the preceding price forward. A meter's earliest price cannot be removed
  while any micro-dollar budget tracks that meter, ensuring every charged line remains priceable.

  **List prices** (decided 2026-12-07) are deployment-managed public rates for default meters,
  stored in `default_prices` alongside `default_meters` and synced from the binary
  (`defaults::default_prices`) by `tidegate migrate` on every deploy rather than copied into each
  tenant. Tenant prices are read through the `tenant_prices` view, which combines the organization's
  own `prices` rows with any list prices (marked `list_price = true`) for matching default meters
  (same ID, vendor, and vendor meter) that start before the organization's earliest own price. Once
  an organization sets its own price for a meter, its prices take over from that start time onward
  regardless of later list price updates; removing all of the organization's prices reverts the
  meter to list prices. Custom meters and redefined default meters have no list prices. Tenants
  override list prices rather than deleting them; all price writes go to `prices`, while all reads
  go through `tenant_prices`.

  List prices and default meters are append-or-correct only (never deleted or redefined) because
  dollar budgets may rely on them. If a build drops a previously written default meter or list
  price, `tidegate migrate` fails with `DefaultsError` before modifying the database. Vendor rate
  changes are added as new rows with their effective start date, while mistakes are corrected in
  place. Syncing takes a `SHARE ROW EXCLUSIVE` lock on `default_meters` and `default_prices` so
  concurrent `migrate` runs serialize without blocking reads, then marks affected dollar budgets
  across all tenants due for reconciliation in `(tenant_id, id)` order without locking tenant rows
  (preventing deadlocks with tenant writes).

  Tidegate ships a list price only when a vendor publishes a single public pay-as-you-go rate for
  all customers (issue #3). Meters whose pricing varies by plan, volume tier, country, or unmodeled
  request attributes (Twilio, Pipedream, Google Maps tiers, time-of-day pricing, languages, search
  types) are left unpriced. For model providers, list prices reflect standard rates; batch,
  priority, regional, and long-prompt pricing differences are documented per vendor in the user
  guide. GitHub Actions runner list prices start on GitHub's effective date; other default list
  prices start on 2026-12-01 (when organizations opened to everyone), with announced future changes
  included as later entries (such as Gemini 3.8 Flash on 2027-01-01).

  **Price tiers** (decided 2026-12-07) model higher rates for large requests, such as long-prompt
  pricing from model providers. A tiered price specifies `over` (1 to 16 meter IDs, stored sorted,
  which need not include the priced meter (for example, output token prices can depend on input
  prompt length) and 1 to 8 `steps`, each with a strictly increasing `from >= 1` threshold and a
  rate. Tidegate sums a single reservation's quantities across `over`; every unit of the priced
  meter is billed at the rate of the highest step reached, or at the base rate if no step is
  reached. This whole-request pricing matches how model providers bill long prompts (rather than
  marginal brackets). Tiers belong on prices rather than separate meters because settlement can't
  move usage between meters once actual prompt length is known. Tiers are evaluated against
  estimated quantities at reservation time and re-evaluated against actual quantities at settlement,
  repricing the reservation in full if settlement crosses a threshold in either direction. Because
  thresholds are evaluated per reservation, services must make one reservation per model call. Later
  prices do not inherit earlier prices' tiers in the API (though the web app's **Set price** form
  pre-fills the latest price's tiers), and setting a price at an existing timestamp with different
  tiers returns a conflict. Every meter in `over` must exist when the price is created
  (`UnknownMeter`); if one is deleted later, it simply contributes `0`. Request variants chosen
  explicitly by the caller (batch, priority, regional endpoints, search types) should be separate
  meters rather than tiers. A unit budget's dollar limit display (`limit_microdollars`) always uses
  the base rate, since a limit does not correspond to a single request.

- **Reservation.** A hold for a call's estimated usage across one or more meters, charged atomically
  against every matching budget when granted. Reserving returns either a grant or a denial naming
  the blocking budget (with no side effects). Reservations never expire, though retention purges
  eventually delete old ones (below). App and environment are inherited from the API key and cannot
  be specified in the request (labels named `app` or `environment` are ordinary labels). Callers
  supply the reservation ID so retrying after a network timeout returns the original grant without
  double-charging; reusing a granted ID with different quantities, labels, app, or environment is
  rejected. Denied reservations write no row to `reservations` (retrying a denied ID evaluates
  budgets fresh) and leave only a row in `denials` for request counting.
- **Request.** The billable usage metric shown by `show-organization` and used by hosted plans:
  every reservation evaluated by budgets, whether granted or denied (decided 2026-12-04). Each
  granted reservation counts once (its row in `reservations`), so idempotent retries of an existing
  grant do not count again. Each denial counts once (a row written to `denials` with only tenant ID
  and timestamp in a separate statement after the reservation rolls back), so retrying a denied ID
  counts again because budgets are evaluated fresh. Requests rejected before budget evaluation
  (unknown meter, unpriced meter on a dollar budget, ID conflict, invalid key, malformed payload, or
  load-gate `503`), settlements, reads, and configuration changes are not counted. `denials` is
  indexed by timestamp first for fast range counting and purging; `organizations::request_count`
  sums both tables over a time range.
- **New budgets.** A budget created with an explicit anchor counts matching spend already in its
  current window from `keptSince` onward (and ignores earlier windows). An unanchored budget begins
  its first window at its next reservation and counts no prior spend. Creating a micro-dollar budget
  over a meter with no current price is rejected. Dollar budgets skip spend recorded before a
  meter's first price (logged during reconciliation) so unpriceable lines are never counted, and
  deny any reservation hitting an unpriced meter (which can only occur if a clock lags behind a
  price's start time).
- **Settlement.** Optional, at most once per reservation, at any time. Settling replaces the
  reservation's estimated quantities with actual usage across the exact same meters, retroactively
  adjusting spend in the reservation's original window. Dollar budgets adjust by the cost delta at
  reservation-time prices, re-evaluating any tiered prices against actual quantities. Any spender
  key in the organization can settle any of its reservations regardless of app. Retrying with
  identical quantities returns the original settlement. Settling above the estimate can push a
  budget over its limit, causing subsequent reservations against that budget to be denied.
- **Retention.** Organizations retain spend for their configured retention window, or forever by
  default. The deployment's retention policy (`Deployment::retention`) determines each
  organization's cutoff; in the community binary, operators configure it with `set-retention`. Once
  per hour, each replica purges reservations (along with their lines and charges) and `denials` rows
  older than the cutoff, clamped so it never deletes past the start of the previous calendar month in
  any time zone (14 hours before the previous UTC month, or an extra month during the first 12 hours
  of a UTC month while UTC-12 is still in the prior month). This keeps both the current and previous
  months intact for UTC billing and local-timezone presets on the Spend page. Reservations counted
  by any budget's current window are pinned until that window ends so live budget totals never drop.
  Before deleting rows, the purge advances `keptSince` to the cutoff; spend reports exclude anything
  before `keptSince` so reports never show half-deleted periods, and `GET /tenants/{tenant}/retention`,
  spend reports, the Spend page, and MCP's `spend_report` all surface `keptSince`. Only spend data
  is purged. Apps, meters, prices, budgets, keys, people, and history remain until the organization
  itself is purged (see [Ending](#ending)). Once a reservation is purged, its ID becomes available
  again.
- **Consistency.** Reservations are atomic across replicas: a reservation either charges every
  matching budget within its limit or charges nothing (see [Storage](#storage)). Concurrent calls
  only block on shared written rows (such as two reservations hitting the same budget spend row);
  reads never block. Configuration changes apply to writes starting after they commit, so an
  in-flight reservation is evaluated against the limit and status it read. A newly created budget
  accounts for all in-flight reservations before its API call returns; a price change reprices
  in-flight reservations on the next reconciliation pass (~10 seconds later).

### One organization

The community `tidegate` binary holds a single organization (decided 2026-12-07). Within a company,
apps serve as cost centers, so self-hosted deployments only need one organization and expose no
commands, routes, or UI for creating, listing, or switching between multiple organizations.
`create-organization` creates the single organization with the fixed ID `org_default`
(`TenantId::default_organization`), so the primary key on `tenants` prevents duplicates even under
concurrent runs and leaves the existing organization untouched. Other CLI commands
(`show-organization`, `set-retention`, `purge-spend`) operate on `org_default` implicitly. The web
app opens the user's single membership (`membership` in `web/lib/tenant.ts`) with no org switcher,
and connected agents act in that organization.

The database schema, store layer, HTTP API paths (`/tenants/{tenant}/...`), and account memberships
list remain tenant-keyed for two reasons: the `tenants` row anchors per-organization concurrency
state (admin counts and history sequence numbers; see [Concurrency](#concurrency)), and keeping one
wire API lets clients, MCP agents, and the GitHub Action work identically against single-org and
multi-org deployments. Multi-organization deployments generate org IDs with
`credentials::new_organization_id` and plug into existing extension seams: custom CLI commands via
`Deployment::command` (calling the shared tenant-parameterized functions in
`crates/server/src/cli.rs`) and web app extensions for organization selection, user menu items, and
agent consent (see [Web app](#web-app)).

## Trust

Tidegate is advisory, not an inline proxy. A service can skip reserving or ignore a denial, so
accuracy depends on callers using it consistently. Callers also decide their own fallback behavior
when Tidegate is unreachable; client libraries should not make that choice for them.

Every tenant API endpoint requires a bearer token in the `Authorization` header, which is never
logged by the server or load balancer and never accepted in URLs. Cookies are never used for API
authentication (eliminating CSRF on API routes); the only cookies used are short-lived state cookies
during OAuth flows. The reservation and settlement request paths make no outbound network calls.
Only interactive flows call external services: Google sign-in (one call), GitHub sign-in (two
calls), and connecting a GitHub App installation (ownership check; see
[GitHub Actions](#github-actions)). None of them holds a database slot while it waits for the other
service (see [Load](#load)).

All Tidegate tokens are opaque random byte strings with type-identifying prefixes: `tg_` for API
keys, `tgs_` for user sessions, `tga_` and `tgr_` for agent OAuth access and refresh tokens, and
`tgc_` for OAuth authorization codes. Tidegate stores only the SHA-256 hash of each token (high
entropy makes slow password hashing unnecessary), so revoking any token is a single row delete and
no signing keys need to be managed or rotated.

- **Services** authenticate with organization API keys (`tg_` + 32 random bytes, displayed once on
  creation). The server hashes the token and passes the hash to the tenant store, which validates
  the key, updates its last-used timestamp, and checks its role. Reservations and settlements
  re-verify the key with a row share lock inside the write statement itself, ensuring key revocation
  waits for in-flight writes to commit and revoked keys can never write afterward. Raw secrets never
  reach storage. Revoking deletes the key row; rotation is create-deploy-revoke.
- **People** authenticate with sessions (`crates/store/src/accounts.rs`) valid for 30 days or until
  sign-out. Each session records the identity claims from sign-in: provider, verified email (which
  may differ from the person's primary email), and managing domain (Google's `hd`), so policies can
  evaluate them later (sessions created before schema 7 lack these fields). Each request resolves
  the session's person and looks up their current tenant membership and role (inside the transaction
  for writes), so role changes and removals take effect immediately. Signed-in non-members receive
  `403` unless admitted as a stand-in by the deployment's admission policy (below). Roles are
  organization-wide (never scoped to one app): `admin` can read everything except secrets and manage
  apps, meters, prices, budgets, keys, and people; `member` has read-only access (excluding
  secrets). Any member except the last admin can leave the organization. People cannot make
  reservations or settlements.
- **Agents** act on behalf of a person through the MCP server (see [Agents](#agents)).

### Identity providers and sign-in policies

People sign in with Google via Tidegate's built-in OpenID Connect client
(`crates/server/src/google.rs` and `sign_in.rs`, with pure logic in `crates/domain/src/`). It uses
authorization code flow with PKCE and exchanges the code directly with Google's token endpoint over
TLS using the client secret; per the OIDC spec for direct token endpoint responses, it validates
issuer, audience, and expiry without re-verifying the JWT signature. Google must report a verified
email. Sign-in also captures the hosted domain (`hd`, present for Google Workspace accounts and
absent for consumer accounts) in `GoogleAccount` (`crates/domain/src/google.rs`).

Tidegate matches returning Google users by `sub`, or on first sign-in by an email an admin
previously added (linking that email to the Google account once). Matching by email requires an
account that proves the person holds the address today. Google documents when it is authoritative
for an email, and `google::is_authoritative` is that rule: the address ends in `@gmail.com`, or the
account has an `hd`. The `hd` is the Workspace's primary domain, so it doesn't have to match the
email's domain. A consumer Google account can also be registered with an address elsewhere, which
Google verified once, when the account was created, and someone else may hold the address since. An
account like that (`ProviderAccount::proves_email` is false) only signs in the person it's already
linked to. Tidegate never matches it to a person by email and never creates a person from it under
any policy. The refusal page explains which accounts work, and is the same whether or not Tidegate
knows the email. An email already linked to another Google account cannot be claimed by a second
account. Display names refresh from the most recent sign-in provider.

Linked sign-in accounts live in `person_identities` (unique per `(provider, subject)` and at most
one per `(person, provider)`). Google sign-ins also dual-write `people.google_subject` for rolling
deploy compatibility with pre-schema-9 replicas, and backfill `person_identities` if a user is found
only via `google_subject`. Matching by email is restricted to Google accounts that prove their email
and to people who have no linked identity yet, because only an authoritative provider may claim an
unlinked email address.

GitHub is an optional second provider (`crates/server/src/github.rs`, pure logic in
`crates/domain/src/github.rs`), enabled by setting `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET`
(otherwise its routes report it disabled and the sign-in page hides the button). It uses OAuth with
PKCE, exchanges the code for an access token, makes a single `GET /user` call requesting no scopes
(reading only numeric ID, username, and display name), and immediately discards the access token
without storing or logging it. Because GitHub profile emails are not authoritative for organization
membership, GitHub accounts use `<id>+<username>@users.noreply.github.com` as their Tidegate email.
If a returning GitHub user still has that noreply address and their GitHub username changed,
Tidegate updates it unless another person already uses the new address. Under the default `Closed`
policy, GitHub only signs in users who already linked GitHub or were added by GitHub username;
otherwise the refusal page directs them to ask an admin to add their GitHub username or sign in with
Google first and link GitHub under **Settings > Your account**.

Admins can add members by GitHub username (`POST /members` with `github` instead of `email`). After
verifying the caller has permission and the sign-in policy allows direct membership creation, the
server resolves the username via `GET /users/{login}` using the OAuth app's client credentials as
Basic auth (raising GitHub's rate limit from 60 to 5,000 requests/hour without spending quota on
unauthorized requests). Unknown usernames or GitHub organizations return `422 GitHubAccountNotFound`,
GitHub API failures return `502 GitHubUnavailable` (with details logged), and disabled GitHub
returns `404 ProviderOff`. Tidegate then finds or creates the person by immutable GitHub user ID
(`find_or_make_github_person` in `crates/store/src/accounts.rs`), storing their noreply email,
display name, and `person_identities` row (or attaching the identity to an existing unlinked person
matching that noreply address). No invitation email is sent for GitHub-added members. The operator's
`create-organization` command also accepts `@<github-login>` for the initial admin.

Linking an additional provider (`POST /account/links/{provider}`) requires a session created within
the last 10 minutes (`409 SignInAgain` otherwise, prompting re-authentication) so a stolen 30-day
session cannot permanently attach an attacker's account. Starting a link stores a 10-minute row in
`identity_links` keyed by the SHA-256 of the OAuth `state` and returns the provider authorization
URL. The callback looks up and atomically deletes that row rather than trusting browser parameters,
preventing replay or cross-user linking. Linking replaces any existing account for that provider,
rejects accounts belonging to another person, and (for Google) rejects accounts whose email belongs
to another person. A signed-in person can link a Google account that doesn't prove its email, since
Tidegate finds the account by `sub` from then on and linking never changes the person's email. The
email a session records is therefore what the provider reported, and a policy that relies on it must
check `google::is_authoritative` with the session's hosted domain. Linking Google allows a user
originally created via GitHub to sign in with Google as well. GitHub is never matched by email.

Sign-in admission rules are encapsulated in `SignInPolicy` (`crates/domain/src/policy.rs`), held in
server state and evaluated synchronously without I/O. It controls:

- `admit`: whether a `ProviderAccount` (provider, subject, email, name, hosted domain) may sign in
  or link at all, returning a user-facing reason if rejected.
- `Unmatched`: whether an unknown account is rejected as uninvited or creates a new person record
  (valid for any provider, including GitHub). Not asked for a Google account that doesn't prove its
  email, which is always rejected.
- Membership joining: whether `POST /members` creates an active membership immediately or rejects
  with `409 MembershipNeedsAcceptance` (`Joining::WhenAccepted`, worded via
  `SignInPolicy::add_member_refusal`) so the deployment can handle invitation acceptance through its
  own flow (`Tenant::for_person`).
- `refusal_message`: deployment-specific copy for sign-in refusal screens.

The community binary uses `Closed` (uninvited accounts rejected; adding a member activates
membership immediately). Custom deployments supply their own policy via
`Deployment::sign_in_policy` (`crates/server/src/deployment.rs`). After authentication, the callback
renders a page that stores the session token in browser storage and redirects to a validated local
path within Tidegate. All browser tabs share storage and reload when another tab signs in or out so
no tab displays stale user state. For Google, the OAuth consent screen controls which accounts can
attempt sign-in (an Internal consent screen restricts attempts to your Google Workspace).

`create-organization` (`docs/deploy.md`) creates the organization, its initial admin, and all
default meter revisions in a single transaction (`find_or_make_person` and `create_organization` in
`crates/store/src/accounts.rs`), passing `defaults::revisions` (or none, letting `give_defaults` on
the next `migrate` apply them). Admins manage team membership from the People page; operators can
inspect the organization with `show-organization` and scrub non-members with `erase-person` (see
[Ending](#ending)). An organization must always retain at least one admin. Local dev (`pnpm dev`),
contract tests, and browser E2E tests authenticate through a local stub (`tools/dev-identity.ts`)
requiring no OAuth credentials.

### Access control and deployment extensions

Every tenant API URL includes the tenant ID. The server identifies the session's person or hashes
the API key, then dispatches through `Tenants` (`crates/store/src/tenants.rs`), which checks
membership or key validity and issues a typed capability grant.

Role permissions map to seven capabilities (`crates/domain/src/access.rs`): `read`, `spend`,
`define`, `audit` (viewing keys, members, and history), `keys`, `members`, and `leave`. Every
operation requires exactly one capability. `GET .../access` returns the caller's full capability
set so clients gate UI controls by capability rather than hard-coding role names. Callers also carry
sign-in metadata (`Caller` and `SignedIn` in `access.rs`: API key, browser session with creation
time, provider, verified email, and hosted domain, or agent token with client info) for policy
evaluation.

Each tenant call also passes through the deployment's admission policy (`Admission` in
`crates/store/src/admission.rs`, configured via `Deployment::admission`, defaulting to `AdmitAll`):

- **Stand-in access.** For signed-in non-members, the policy can grant a `CapabilitySet` (restricted
  to `read`, `define`, `audit`, and `keys`, never `spend`, `leave`, or `members`) along with an actor
  kind and history label. The policy may query deployment tables, taking a share lock during writes
  so revoking stand-in access waits for in-flight changes. `GET .../access` reports this set so the
  web app renders the exact controls permitted.
- **Call admission.** Once authorized, the policy returns either a concurrency permit (held until
  the database connection returns to the pool or closes (handled explicitly in a task because sqlx
  returns connections asynchronously, and closed immediately on client disconnect) or a refusal
  (`403 NotAdmitted` or `503 Unavailable` with `Retry-After`). Admission checks are synchronous with
  no database round trip; table-backed policies refresh an in-memory snapshot. This enables policies
  like read-only maintenance windows or per-tenant concurrency caps.
- **Post-admission hook.** For stand-in calls only, an optional hook runs on the call's connection
  (or write transaction) to update deployment tables and append custom history entries.

Custom deployments can also run their own tenant operations through the same authorization and
transaction runner (`Tenant::extend`, `extend_then`, `extend_read`), plus two Rust-only entry points
unreachable from community HTTP routes: `Tenant::vouched` (for deployment-initiated actions using
`access::vouch` without a user session) and `Tenant::for_person` (for custom flows involving a
signed-in non-member, such as accepting an invitation via `ForPerson::add_member`).

History entries record how an actor acted when not using an ordinary user session: agent client
name, stand-in access kind, or an explicit display label (such as `"Sam Lee (Example staff)"`) shown
directly on the History page instead of resolving a member row. Automated or operator-run deployment
actions record `Actor::Deployment` with a label (such as `"Maintenance job"`). Custom
`DeploymentEntry` records carry a kind, a single-line summary containing `{subject}` when a subject
is present, an optional subject email, and a JSON details object, numbered in the same history
sequence. Keeping all names and emails in structured fields ensures person erasure can reliably
redact them. An entry that changes who can use the organization (such as an invitation sent,
declined, or withdrawn) is marked with `DeploymentEntry::access_change` before it is noted, and
then posts to the Slack channels that get access changes, in the transaction that records it, as
the built-in member and key changes do (see [Slack](#slack)). The mark is not recorded in history.

### Agents

AI agents (such as Claude Code) connect to `/mcp` using OAuth 2.1, with Tidegate acting as the
authorization server (`crates/server/src/oauth.rs`). `/mcp` advertises its protected resource
metadata at `/.well-known/oauth-protected-resource/mcp` (RFC 9728) via `401 WWW-Authenticate`
headers, and authorization server metadata lives at `/.well-known/oauth-authorization-server`
(RFC 8414). Agents dynamically register as public clients with no secret at `/oauth/register`
(RFC 7591) and send the user to `/oauth/authorize` in the web app.

On the consent page, the user signs in if needed, reviews the agent's name and redirect URI, selects
an organization (on multi-org deployments), and approves or denies access. The server validates the
client ID and registered redirect URI before rendering consent so users are never redirected to
unregistered URLs; other OAuth errors display on the page with a manual return button rather than
auto-redirecting (preventing open-redirect abuse via public client registration). Consent pages
prohibit framing (`frame-ancestors 'none'`) to prevent clickjacking. Loopback redirect URIs allow
arbitrary ports (RFC 8252) for local CLI agents.

Approving consent issues a single-use authorization code valid for 2 minutes, which the agent
exchanges at `/oauth/token` with its PKCE verifier (S256 only) for a 1-hour access token and a
30-day sliding refresh token. Each refresh rotates both tokens; presenting an already-rotated
refresh token revokes the entire grant to detect token theft (RFC 9700). Access tokens are strictly
bound to `/mcp` (RFC 8707) and carry only the person and organization. Every MCP request verifies
current membership and role, and removing a member cascades deletion of their agent grants and codes
immediately. There are no OAuth scopes: an agent inherits its user's exact permissions in that
organization.

Registration needs no credential, because an agent registers before anyone has signed in (RFC 7591
calls this open registration). Each registration adds a row, so its size, rate, and number are all
bounded:

- **Size:** Each redirect URI may be up to 2,000 bytes, and all of a registration's URIs together up
  to 4,096. A name is cut to 200 bytes. A registration therefore takes at most about 4.5 KB.
- **Rate:** Each replica accepts one registration a second from an IP address (bursts of 30) and 20
  a second in total (bursts of 100), counted in memory (`crates/server/src/load/registrations.rs`).
  Past either, registration returns `429` with `Retry-After` and writes nothing.
- **Number:** Tidegate deletes a client that has gone unused, meaning it has had no code or grant,
  for at least a day (`CLIENT_LIFETIME_MS`) by the time another agent registers. It never deletes
  one with a code or a grant. Agents store their client ID and present it again when they reconnect,
  so on a deployment where few agents register, one that was disconnected can usually reconnect with
  the ID it has. Of the unused clients, however recent, Tidegate keeps only the 10,000 that have
  been unused for the shortest time (`MAX_UNUSED_CLIENTS`).

`oauth_clients.unused_since` records when a client was first seen to have no code or grant. The
clearing task described below sets it, and issuing a code clears it. The task also clears it for a
client that has a code or a grant after all, because a replica on an older schema doesn't, and a
code issued while the client is being marked can't. An agent whose client was deleted sees "This
agent isn't registered with Tidegate" on the consent page and has to register again.

Grants and codes are bounded for each member of an organization. The member keeps the 100 grants
renewed most recently (`MAX_GRANTS_PER_MEMBER`), and the statement that adds a grant deletes any
others, since the agents that held them have been idle longest. Codes work the same way.
`GET /account/agents` returns at most the newest 1,000 connections across a person's organizations.

A background task does the deleting (`crates/store/src/clearing.rs` and
`crates/server/src/clearing.rs`), along with expired sessions, account links in progress, codes, and
grants. It runs every minute on every replica, in batches of 1,000 rows that skip rows another
transaction has locked. No request deletes expired rows, so the number waiting to be deleted never
affects how long a registration or sign-in takes. Every query that reads one of these rows checks
its expiry, so a row that is past its expiry but not yet deleted is already refused.

Users manage connected agents across all organizations from **Settings > Your account**
(`GET /account/agents` and `DELETE /account/agents/{id}`). Disconnecting a grant deletes it
immediately, causing subsequent MCP calls to return `401` and refreshes to fail with
`invalid_grant`. Deletion scopes by both person ID and grant ID, returning `404 AgentNotFound` for
missing or other users' grants without leaking existence. Connecting or disconnecting an agent is
not recorded in organization history (grants belong to the user, like sessions, while actions taken
through the agent are attributed to the user and agent in history). Last-used timestamps are not
recorded for grants to avoid writing on every MCP call; the sliding 30-day expiry already approximates
recent activity since active agents refresh hourly.

## Storage

A single Postgres database stores all tenants (`crates/store/src/migrations.rs`). Every tenant ledger
table includes `tenant_id` as the leading key column and in every foreign key, making cross-tenant
references structurally impossible. Global account tables sit alongside the ledger: `people`,
`person_identities` (linked provider accounts), `identity_links` (in-progress link flows),
`memberships` (user roles per tenant), `sessions`, and agent OAuth tables (`oauth_clients`,
`oauth_codes`, `oauth_grants`, where codes and grants reference `memberships` with cascading
deletes). Cross-organization reads (`crates/store/src/organizations.rs` and `accounts.rs`: listing
organizations, admins, member counts, request counts, active session domains, and person lookups)
each run as a single lock-free snapshot statement so no code outside `crates/store` writes SQL
against these tables. Timestamps are epoch milliseconds and quantities are 64-bit integers, keeping
window math exact and failing on overflow rather than rounding. Text columns use bytewise collation
(`COLLATE "C"`) so SQL sorting matches Rust's UTF-8 byte ordering regardless of database locale.

### Concurrency

No request takes a tenant-wide lock. Before schema 6, every tenant call started a transaction that
locked the `tenants` row, serializing an entire organization at ~85 two-meter reservations per
second, queuing reads behind writes, and allowing one slow request to stall the organization. Today,
every concurrent invariant maps to one of three mechanisms (`crates/store/src/ledger/mod.rs`), and
calls lock only the specific rows they modify (the sole exception is creating a budget, which
briefly fences reservations):

- **Bounded counters live on one row and update via guarded arithmetic (`x = x + n`).** Budget spend
  advances only while within its limit (compared in `numeric` to prevent overflow), `tenants.admins`
  decrements only while above zero, and `tenants.last_change` increments atomically to keep history
  gapless and in commit order.
- **Cross-row invariants are enforced by constraints.** Reservation IDs are primary keys (so racing
  retries serialize and replay cleanly), reservation meters and apps are foreign keys (blocking
  concurrent deletion), charges are unique per `(line, budget)`, and dollar-budget meters store
  `budget_meters.price_from` as a foreign key to `prices` (null when the earliest price is a list
  price, which is never deleted). Rare constraint races (such as deleting an app while a reservation
  uses it) roll back and return `500` ("changed meanwhile"); retrying gets the normal response.
- **Recomputed values are repaired asynchronously.** Each charge stores its contribution
  (`charges.amount`), updated in the same statement as its `spend` row so `spend` always equals the
  sum of its charges. Price changes update affected charges asynchronously via the reconciliation
  job (below).

A reservation takes three round trips regardless of complexity: authenticate the caller, read all
required state (existing reservation ID, meters, prices, matching budgets, and
`tenants.last_change`) in one statement, and execute one write statement inserting the reservation,
lines, charges, and spend updates. The write takes a `FOR KEY SHARE` lock on the `tenants` row and
proceeds only if `last_change` matches the read; if a config change committed meanwhile, it writes
nothing and re-plans. The first reservation on an unanchored budget locks that budget in ID order to
anchor it once.

On the happy path, the reservation write executes as a single auto-committed statement without an
explicit transaction block, holding spend row locks only during statement execution and commit
rather than across an extra network round trip. Because every organization-wide reservation contends
on organization-wide spend rows, eliminating that extra round trip raised single-organization
throughput from ~175 to ~250 settled reservations/second (`docs/benchmarks.md`). To preserve
atomicity, the statement ends with `abort_unless` (schema 12), which raises SQLSTATE `TG001` and
rolls back everything if the reservation wasn't inserted or any budget lacked room. On `TG001`, the
ledger retries inside an explicit `BEGIN` transaction without `abort_unless`, inspects the exact
outcome in Rust (budget denial, stale `last_change`, or ID conflict/replay), and commits or rolls
back accordingly. Because grants dominate in practice, nearly every reservation saves two round
trips while refusals pay one extra statement (plus one statement to record a denial).

Racing retries preserve idempotency: the write inserts the reservation ID before modifying spend, so
a concurrent retry blocks on the primary key until the first attempt commits or rolls back. If the
first attempt commits, the retry hits `TG001` and its fallback transaction returns the original
grant (or a conflict for mismatched parameters); if the first attempt rolls back, the ID is freed
for the next attempt. The one reservation path that still starts in an explicit transaction is the
very first reservation on an unanchored budget, because Rust must verify the anchored window before
committing (at most once per budget lifetime).

`Ledger::record_spent` records spend that has already happened: it writes a reservation that is
already settled, charging every budget that counts it even if the budget has no room or is frozen,
because refusing can't undo the spend. It plans, locks, and re-plans exactly as a reservation does,
but uses its own statement (always inside a transaction) so the reservation write stays as small as
it is. Only Tidegate's own Rust code can call it (the GitHub App counting jobs that ran); no
endpoint or MCP tool reaches it.

A settlement takes two statements: authenticate the caller, then run a single auto-committed write
statement updating the reservation, affected charges, and spend deltas. Charges whose amount didn't
change and spend rows with a net-zero delta (for example, when actuals match estimates or two meters
offset) are neither locked nor rewritten.

Configuration changes (apps, meters, prices, budgets, keys, members) run in a transaction that
updates tables and appends history. User-initiated writes take a share lock on the caller's
membership row (or the rows read by the admission policy for a stand-in) so concurrent demotion or
removal waits for in-flight changes to finish. Membership mutations lock both actors' rows in person
ID order to prevent two admins from simultaneously demoting each other; leaving locks and deletes
only the caller's row. Multi-statement reads (budgets list, single budget, spend report) run in a
`READ ONLY REPEATABLE READ` transaction for a consistent lock-free snapshot.

Configuration changes apply to writes starting after commit (in-flight reservations see the limit
and status they read ~1 ms earlier, or up to the lock timeout if queued on a spend row). Creating a
budget is stricter because missing an in-flight reservation would leave it permanently uncounted:
right before appending history, budget creation locks the `tenants` row `FOR UPDATE`, conflicting
with reservations' `FOR KEY SHARE` locks. Reservations that acquired the key-share lock earlier
commit before the budget's backfill pass starts (so the pass counts them); reservations reaching
their write afterward wait for the fence, observe the incremented `last_change`, and re-plan with
the new budget. Reservations already acquire the tenant key-share lock for the foreign key anyway
(simply taking it first), and budget creation takes the fence last after its own locks, preventing
lock cycles. Under extreme contention, budget creation may hit the lock timeout and need a retry.
Other changes do not fence because they lock rows reservations wait on (budgets, reconcile marks),
which would deadlock; price changes rely on reconciliation instead.

**The reconciling job** (`crates/store/src/ledger/reconcile.rs`) brings one budget at a time into
agreement with its reservations: in the current window, it adds missing charges from `keptSince`
onward if `backfill_allowed` is true, corrects charges whose amounts differ from current prices
(adjusting `spend` in the same statement), and updates `budget_meters.price_from` to each meter's
earliest tenant price (or null if a list price is earliest). The job maintains no outbox or cursor
table. All work is derived from live rows using guarded writes, so overlapping passes across replicas
are idempotent.

Reconciliation scans each window in O(N) time using keyset pagination (2,000 lines per page, taking
~2 seconds for 300,000 lines compared to ~45 seconds when joined in one query). Budgets with
`backfill_allowed = true` paginate `reservations_by_time` and fetch lines/charges by key in a
separate query; other budgets paginate their own charges via `charges_by_spend`. Queries avoid
optional `$n IS NULL OR ...` predicates so Postgres always uses an index seek. A page's queries find
each charge by its line's key and carry the page's rows from one step to the next. A new budget's
statistics say that it has almost no charges and the planner guesses that a page is a few rows, so
queries written any other way read all of the budget's charges, or join the page to itself row by
row, on every page. Counting 500,000 existing lines into a new budget takes about 20 seconds. Once a
pass scans the entire window without skipping any lines, it clears `backfill_allowed` (safe because
the creation fence guaranteed all prior reservations committed first). Exceptions: passes during the
last minute of a window leave `backfill_allowed` enabled for clock skew, and dollar budgets that
skip pre-first-price lines keep it enabled until a price covers them.

Reconciliation claims only budgets that need work. Mutations that require reconciliation set
`reconcile_due = true`, increment `due_marks`, and set `due_at` to 10 seconds ahead (giving
5-second-bounded in-flight reservations time to commit before the pass runs). Budget creation runs
its own synchronous backfill pass immediately and clears its mark on success. Every 2 seconds, each
replica (`crates/server/src/lib.rs`) claims the due budget with the oldest `reconciled_at`, leasing
it for 1 minute via `due_at`. A clean pass clears only the `due_marks` count it started with; a
failed or racy pass leaves the budget due for retry after the lease expires without starving other
budgets. If a pass adds any charges, it re-marks the budget due so any concurrent settlement that
missed the new charge gets reconciled on the next pass. When nothing is due, replicas audit the
budget with the oldest `reconciled_at` over 24 hours old as a safety net. Idle ticks scan only the
`budgets_by_turn` index. Archived unit budgets are never claimed, and closed windows are never
repriced.

Additional storage safeguards and hot-path optimizations:

- **Per-replica verified cache** (`crates/store/src/cache.rs`): each replica keeps a bounded
  in-memory cache of API key metadata (4,096 keys) and tenant configuration snapshots (1,024
  tenants: `tenants.last_change`, meters, effective price schedules, budgets, alerts, and each
  budget's `due_marks`). The cache is strictly an advisory planner — Postgres remains the sole
  source of truth:
  - Warm reservations execute a single auto-committed statement (`reserve_cached` in
    `crates/store/src/ledger/reserve.rs`) that re-verifies `tenants.last_change` (`FOR KEY SHARE`),
    `api_keys` (`FOR KEY SHARE`), `budgets.status = 'active'`, `amount <= limit_quantity`, dollar
    budgets' `due_marks` (catching cross-replica `write_defaults` list-price updates), reservation
    ID uniqueness, and guarded `spend` updates atomically, rolling back via `abort_unless` and
    falling back to the full diagnostic path on any mismatch, denial, replay, unanchored budget, or
    revocation. Cold reservations fold key lookup, existing-ID check, and snapshot load into one
    statement (`cold_reserve_load`), granting in two statements total.
  - Warm settlements and key-authenticated reads (`apps`, `environments`, `meters`, `prices`,
    `retention`, `budgets`, `budget`) verify the key (and for budget states, `tenants.last_change`,
    unanchored budgets' `first_charged_at`, and dollar budgets' `due_marks`) in one statement,
    avoiding `BEGIN`/`COMMIT` and redundant definition/price reads. Settlements materialize
    per-meter prices once per distinct micro-dollar meter (`meter_prices AS MATERIALIZED`).
  - Spend reports don't use the cache. A spend report prices every meter it covers, and a list-price
    change by another replica's `tidegate migrate` changes neither `tenants.last_change` nor this
    process's defaults generation; `due_marks` catches it only on meters a dollar budget counts.
    So each report reads its prices and `kept_since` in its own snapshot, in the same statement
    that sets its `statement_timeout`. That costs one round trip against a scan of hundreds of
    milliseconds.
  - `api_keys.last_used_at` refreshes once per minute by falling through to a separate `use_key`
    statement rather than combining `FOR KEY SHARE` and `UPDATE` on the same row (which would
    deadlock concurrent requests on the same key at the minute boundary). Local writes invalidate
    the tenant snapshot on commit and evict tenant keys on revocation; cross-replica changes are
    caught immediately by `last_change`, `due_marks`, and `api_keys` checks.
- **Clean-connection reuse shelf** (`crates/store/src/tenants.rs`): sqlx's `PoolConnection::drop`
  unconditionally runs an async `ping()` round trip before returning a connection to `PgPool`. For
  calls that finish cleanly with no deployment permit awaiting `return_to_pool`, `Tenants` hands
  clean connections directly to waiting calls or holds them on a brief (~10–20 ms) reuse shelf
  once `pool.size()` reaches `max_connections`, eliminating per-request `ping()` RTTs under load.
  Every 256th reuse returns through `PgPool` so `max_lifetime` and health checks still apply, and a
  reaper returns idle or closing-pool connections back to `PgPool` within 20 ms.
- `lock_timeout`, `statement_timeout`, and `idle_in_transaction_session_timeout` bound how long any
  stuck query can hold row locks.
- API key `last_used` timestamps update at one-minute granularity to avoid write contention on hot
  keys.
- No read scales with total tenant history: environment listing uses an index skip-scan over
  reservations, and spend reports scan only the requested time range.
- A spend report (`crates/store/src/ledger/spend.rs`) groups its range's lines by each
  reservation's part number joined to the list of part numbers, not by `width_bucket` alone:
  knowing there are only as many groups as parts, the planner hashes them in memory instead of
  sorting every line on disk. Its label keys stay a scan of their own, because grouping by
  distinct `labels` objects in the same pass made one group per reservation for a label unique to
  each (docs/benchmarks.md). With the caller found, the prices read, and the commit, a report
  takes 5 statements.
- A budget's state holds the splits that spent the most, not all of them: up to 1,000 in one answer
  (`MAX_SPLITS` in `crates/domain/src/rules/budget.rs`). A budget can split by a label with many
  values, and its state would otherwise grow with its window. `splits` and `total` cover every
  split, so no count or sum is short because of the limit.
  - A list ranks each budget's splits by spend and takes the first 1,000 over all of its budgets by
    rank: each budget's highest, then each one's second, and so on. So a list that fits is complete,
    however unevenly its budgets split. One that doesn't fit is shared equally among the budgets
    with more to show. Dividing the 1,000 by the number of budgets instead would cut a budget short
    while others left their shares unused. A list of more than 1,000 budgets still has each one's
    highest split, since that split is how near the budget is to refusing something.
  - Postgres reads all of the window's `spend` rows to count them, add them up, and keep the highest
    (`spend_in` in `crates/store/src/ledger/budgets.rs`), and sends only those. That takes 90 to
    150 ms for 500,000 splits, and about a millisecond for a list of 98 budgets with 4 splits each.
  - No index orders `spend` by quantity. Every reservation changes the quantity, so such an index
    would stop Postgres from updating those rows in place. Measured on the write that reservations
    use, it cost 8% of the throughput and 74% more write-ahead log for each update, and the read
    would still have to count and add up the whole window.
  - A window whose price changes inside it, or whose price has tiers, is priced from its charges.
    Those of the splits left out are added up together in Postgres, not split by split in the
    server.
- A spend report's rows and label keys are read from Postgres one at a time and counted as they
  arrive. A report may take 32 MiB (`MAX_REPORT_BYTES` in `crates/domain/src/rules/spend.rs`),
  counting the JSON it is sent as plus a fixed amount for each group value and label key. The caller
  chooses the grouping, so without a limit a label with a different value on every reservation would
  make a report as large as the organization's history. A larger report is refused with
  `422 SpendReportTooLarge`, and its connection is closed rather than returned to the pool, which
  ends the statement without reading the rest of its rows. Memory use therefore depends on the
  limit, not on how much the query matches.
  - The limit is on bytes, not rows, because rows are what a report is for. Three months by day of
    600 customers on three meters is 162,000 rows and about 23 MB.
  - Rows share the text of their groups, which is one string for the whole report
    (`crates/domain/src/model/groups.rs`). Storing each group as its own list of strings took
    several times the memory, and glibc keeps the memory of many small allocations for the thread
    that freed them.
  - The `spend_report` MCP tool has a lower limit, 2 MiB (`MCP_REPORT_BYTES`, about 14,000 rows),
    because an agent reads the whole answer into its context, and an MCP result carries its JSON
    twice.
- Adding an agent's grant or code locks the member's `memberships` row (`FOR KEY SHARE`) before it
  deletes the member's oldest ones, the order that removing a member takes them in. It skips a row
  another call has locked instead of waiting for it. Calls made at once don't see each other's
  additions, so together they can leave a few more than 100, which the next one deletes.
- Calls targeting nonexistent tenants or using unauthorized credentials perform no writes.

**The retention purge** (`crates/store/src/ledger/purge.rs`, orchestrated by
`crates/store/src/retention.rs` and `crates/server/src/retention.rs`) deletes expired reservations
in 1,000-row batches, each in a short two-statement transaction. Each batch locks only its target
reservations with `FOR UPDATE SKIP LOCKED` (letting multiple replicas parallelize and skipping rows
being settled or reconciled), takes share locks on referenced budgets in ID order (avoiding
deadlocks with budget deletion), decrements ended-window `spend` rows in key order, and deletes
emptied spend rows. It never touches current budget windows, so live reservations never block on
purges. Settling a reservation being purged waits for the batch and returns `404`. Batches retry on
FK/deadlock races and advance a per-run cursor past pinned rows. Expired `denials` rows are deleted
similarly in 1,000-row `SKIP LOCKED` batches (never pinned by windows). `purge-spend --dry-run`
counts eligible rows in a single read-only snapshot.

Concurrency guarantees are tested under real multi-pool contention in `crates/tests`:
`store_concurrency` (limits, multi-budget atomicity, retries, deadlock freedom, budget-creation
fencing, `abort_unless` rollback, concurrent settlements, last-admin protection, timestamp
acquisition after pool wait), `store_cache` (cross-replica limit reductions, freezes, new budget
fencing, key revocations across every endpoint, list-price `due_marks` updates, first-charge
anchoring, and 60-second `last_used_at` refresh), `store_reconcile`, `store_ending`,
`store_retention`, `store_clearing` (batches, how long and how many unused clients are kept,
replicas clearing at once), `store_accounts` (grants made at once, and while their member is
removed), and `store_statements` (query count assertions).

### Schema migrations

Tidegate runs forward-only migrations with its own runner (`migrate` in
`crates/store/src/migrations.rs`) rather than sqlx's runner. Each version runs in a transaction that
records its version in `schema_migrations`, preventing concurrent runs from double-applying a
migration. By default, every migration must stay backward-compatible with the immediately preceding
release so old replicas can keep serving during a rolling deploy.

The runner accepts any `Migrations` sequence beyond Tidegate's built-in `TIDEGATE` sequence. A
custom deployment with its own tables defines a separate `Migrations` sequence stored in its own
Postgres schema and version table (created automatically). `migrate` applies it after Tidegate's,
and `serve` and `/ready` verify all sequences. Deployment tables may reference Tidegate tables via
foreign keys, but deployment migrations must never alter Tidegate tables.

There are 26 schema versions:

- **Versions 1–4:** Migrated verbatim from the original TypeScript server (`schema_migrations`
  compatibility lets existing databases upgrade seamlessly): ledger and account tables (1–2),
  micro-dollar budgets (`budget_meters`, nullable `budgets.meter_id`, 3), and `budgets.status` (4).
- **Version 5 (breaking for Node replicas):** Added with the Rust port; converts `spend.split` and
  `charges.split` from `text` (canonicalized `JSON.stringify`) to `jsonb` so Postgres compares
  splits by content rather than byte-exact JavaScript key order/escaping. Rewrites both tables in
  one transaction (up to 30-minute timeout) and rejects databases missing `budgets.status` (from
  early prototype builds). Breaking for pre-Rust Node replicas; rolling back to Node is unsupported
  (`docs/deploy.md`).
- **Version 6 (breaking; requires `Recreate` rollout):** Removes per-tenant locking and backfills
  counter/derived columns (`charges.amount` verified against `spend`, `tenants.admins`,
  `tenants.last_change`, `budgets.backfill_allowed`/`reconcile_due`/`reconciled_at`,
  `budget_meters.price_from`, widened `charges_by_spend`). Pre-version-6 replicas do not maintain
  these columns and would corrupt state, so migration 6 refuses to run while any `tidegate` session
  is connected. From version 6 onward, replicas set `application_name` to `tidegate-<version>`.
  Rollback requires restoring a pre-migration snapshot.
- **Versions 7–10:** Session provider claims (`sessions.provider`, `email`, `hosted_domain`, 7),
  `retention` table (8), `person_identities` (backfilled from `people.google_subject`) and
  `identity_links` (9), and `tenants.purged_at` (10). All rolling-compatible.
- **Versions 11–16:** Targeted reconciliation (`budgets.due_at`, `due_marks`, non-null
  `reconciled_at`, `budgets_by_turn` index, 11), `abort_unless` / `TG001` (12), budget alerts
  (`budget_alerts` backfilled with defaults for daily-or-longer budgets, `alert_firings`, `outbox`,
  `alert_addresses`, `memberships.budget_alerts`, 13), `denials` table for request counting (14),
  invitation email tracking (`outbox.requested_by` and daily cap index, 15), and Slack alert tables
  (`slack_channels`, `slack_channel_budgets`, `slack_channel_apps`, `slack_installs`,
  `slack_outbox`, 16). All rolling-compatible (`outbox`, `alert_addresses`, `slack_channels`, and
  `slack_installs` reference `tenants` without cascade because `tenants` rows are never deleted).
- **Versions 17–19:** `tenants.defaults` revision counter (backfilled to 1 for orgs with default
  meters and 0 otherwise, 17), GitHub App tables (`github_installations`, `github_runs`,
  `github_jobs`, `github_durations`, 18), and budget display names (`budgets.name`, lowercase
  `name_key`, partial unique index `budgets_names_in_effect` for non-archived budgets, and
  `budgets_named_by_id` trigger for rolling compatibility with pre-19 inserts, 19).
- **Version 20:** Deployment-managed list prices (`default_meters`, `default_prices`,
  `tenant_prices` view, nullable `budget_meters.price_from` for list-priced meters). Old replicas
  continue reading the revision-3 copies in `prices` during rollout; version 22 cleans up those
  copies once no pre-20 replicas remain.
- **Version 21:** Price tiers (`tier_meters`, `tier_from`, `tier_microdollars`, `tier_units` nullable
  array columns on `prices` and `default_prices`, appended to `tenant_prices`, plus `price_step` SQL
  function). Storing steps as arrays keeps each price a single row and leaves pre-21 statements
  valid during rollout (old replicas write untiered prices and evaluate reservations at the base
  rate until rollout finishes).
- **Version 22:** Deletes the list-price copies revision 3 wrote into each organization's
  `prices`, so those meters read the deployment's list prices (kept current, tiers included). A
  copy is an untiered price whose `PriceSet` Tidegate's history records at that start and cost,
  with no later set or removal by anyone else. Only meters whose own prices are all copies lose
  them: `tenant_prices` shows list prices only before an organization's first own price, so
  deleting a copy beside an own price would hide later list prices. Budgets holding a copy switch
  to the list prices (`price_from` null) and are marked due for a recount. History keeps the
  original `PriceSet` entries. Pre-20 replicas read only `prices` and would see those meters
  unpriced, so the first statement refuses while a `tidegate-19` session is connected; 20 and 21
  price spend the same either way.
- **Version 23:** Slack access changes and no-budget channels (`slack_channels.access_changes`,
  `slack_channels.no_budgets`, `slack_installs.access_changes`, all `NOT NULL DEFAULT false`, so
  every existing channel keeps getting exactly what it did). Rolling-compatible: pre-23 replicas
  ignore the columns, post no access changes, and keep a channel's flags when they re-add or change
  it (choice rows outrank `no_budgets`). An addition set to `None` that Slack's callback brings to
  a pre-23 replica fails to decode there, and the admin adds the channel again.
- **Version 24:** The mailbox each email goes to (nullable `outbox.mailbox`), which the daily email
  caps count by. Rolling-compatible: pre-24 replicas leave it null, and the caps count those rows by
  recipient.
- **Version 25:** `github_jobs.cancelled_at` (nullable) and `github_jobs.force_cancelled`
  (`NOT NULL DEFAULT false`), which time a denied run's forced cancellation, and
  `github_jobs.default_branch` (nullable), which tells whether another caller's reservation is the
  job's. Rolling-compatible: pre-25 replicas ignore all three, and new ones keep writing the older
  `cancelled` flag, which nothing else reads anymore.
- **Version 26:** `oauth_clients.unused_since` (nullable), and indexes for finding and deleting
  unused client registrations (`oauth_clients_by_time`, `oauth_clients_unused`,
  `oauth_codes_by_client`, `oauth_grants_by_client`). Rolling-compatible: pre-26 replicas ignore the
  column, and the clearing task corrects it within a minute for a client approved on one. They still
  delete expired rows during requests, including any client over a day old with no code or grant.

SQL queries are compile-time type-checked against the schema via sqlx macros using committed
metadata in `.sqlx/` so builds don't need a live database. The sole exception is the spend report,
whose SQL is built dynamically based on requested filters and groupings.

### Ending

Tidegate supports two irreversible deletion operations (`crates/store/src/ending.rs`), each an
explicit, tightly scoped exception to normal append-only/immutability rules: erasing a person (run
via `tidegate erase-person`) and purging an organization (exposed only to multi-org deployments via
Rust, never in the community binary, because purging `org_default` would leave an unusable
tombstone; self-hosters retiring Tidegate drop the database instead). Neither has an HTTP endpoint
or UI.

**Purging an organization** deletes all tenant data in short batched transactions while keeping the
`tenants` row as a tombstone renamed `"Deleted organization"` (preserving `last_change` as a
high-water mark and keeping foreign keys valid). The first transaction sets `tenants.purged_at` (the
authoritative purged flag checked by `Organization::purged_at`, `organizations::is_purged`, and the
retention purge, never inferred from the name). Deletion follows a strict safe order:

1. Delete all API keys and memberships (cascading agent grants/codes) in a loop until empty,
   decrementing `tenants.admins` to zero. Share locks held by in-flight reservations/settlements on
   keys and by user writes on memberships ensure active writes finish before deletion and no new
   writes can commit afterward.
2. Delete budgets' charges in batches (decrementing spend rows in lockstep), then delete each budget
   with its meters and spend so overlapping reconciliation passes safely fail on FK checks.
3. Delete `denials` and `reservations` (with lines) using the retention purge batches with no
   current-window pinning.
4. Delete prices, meters, apps, retention settings, alert address, email outbox, Slack channels and
   outbox/installs, and history (oldest first).
5. Rename the `tenants` row to `"Deleted organization"` last.

Purges are stateless and idempotent: an interrupted purge resumes cleanly on re-run. Callers must
block incoming requests for the organization before starting; any write already in flight either
fails a later FK check or gets swept up on retry and is unreadable with all keys/members gone.

**Erasing a person** applies only to someone who belongs to no organization (rejecting active
members so organizations never end up with anonymous members or admins). In a single transaction, it
replaces their `people` row with non-colliding placeholders (`crates/domain/src/ending.rs`):
name `"Deleted person"`, email `deleted-<sha256-of-id-hex>@deleted.invalid`, and `google_subject`
`deleted:<id>`, ensuring no future sign-in or email link can match the row while preserving the row
ID for historical audit references. It deletes their sessions, `person_identities`,
`identity_links`, queued/sent emails addressed to them, invitations they sent, and Slack access-change
posts whose text contains their escaped email (`Erased::posts`). Organization
alert addresses are left untouched because they are organization settings confirmed by their
recipients. Across every organization's history, guarded statements redact the erased person's email
(in member changes and deployment entry subjects) and replace custom actor labels with
`"Deleted person"`; deployment JSON details are untouched because they contain no PII by contract.

Concurrency against erasure is prevented by locking the `people` row in the erasure's first
statement (updating the unique email), which blocks concurrent membership additions, sign-ins, and
account links until erasure finishes; only then does a fresh-snapshot check verify zero memberships
and roll back if any exist. Membership creation, `create_organization`, `ForPerson::add_member`,
sign-in name refreshes, session creation, and account linking all re-check `people` under a row lock
for non-erased status, so operations waiting behind an erasure safely see the erased state and
either create a fresh person or abort. Custom deployments must revoke any active stand-in access
before erasing a person, since stand-in writes don't lock `people`.

## Server

Tidegate ships as one Rust binary (`tidegate`) in a single container image (`Dockerfile`) with
subcommands defined in `crates/server/src/cli.rs`: `serve` (default), `migrate`,
`create-organization`, `show-organization`, `set-retention`, `purge-spend`, `erase-person`,
`check-ready` (built-in container health check since distroless has no shell or `curl`), and `help`.
Each replica holds only its Postgres connection pool and in-memory load-gate state (see
[Load](#load)), so any number of replicas run statelessly behind a load balancer. Configuration is
read once from environment variables at startup (`crates/server/src/config.rs`, parsed in
`crates/domain/src/config.rs`), failing fast and listing every missing or invalid variable.

Key runtime behaviors:

- **HTTP & web app serving:** `routes` (`crates/server/src/lib.rs`) handles all API, OAuth, MCP,
  and system routes. Static web app files from `CLIENT_DIR` are loaded once at startup with
  pre-compressed Brotli and gzip variants generated by `vite.config.ts`. Content-hashed files under
  `assets/` are cached immutably; unknown paths outside reserved server namespaces (`/tenants`,
  `/account/`, `/auth/`, `/.well-known/`, enforced by `ServerPath` in `crates/domain/src/paths.rs`)
  serve the SPA shell unchanged so one image works for any deployment. Responses set
  `frame-ancestors 'none'` and `X-Frame-Options` to protect OAuth consent.
- **Health checks & schema gating:** `/health` returns `204` without touching Postgres (liveness).
  `/ready` returns `200` only when Postgres is reachable and all required schema versions (Tidegate
  and deployment extensions) are applied, returning `503` once shutdown starts (readiness). `/ready`
  is public and bypasses the load gate, so each replica runs one readiness check at a time and
  reuses its result for one second. Any number of probes takes at most one pool connection, and the
  start of shutdown overrides a result still in use. `serve` refuses to start against an outdated
  schema; `migrate` runs as a pre-deploy step.
- **Background tasks:** Every replica runs the reconciliation loop (every 2 s), alert evaluator
  (every 1 min when email or Slack is enabled), email and Slack outbox senders (every 5 s when
  enabled), the deletion of expired sign-in and agent rows (every 1 min; see [Agents](#agents)),
  hourly outbox/GitHub cleaners, and hourly retention purge (first run 5 minutes after startup,
  logging deleted counts and errors).
- **Graceful shutdown:** On `SIGTERM` or `SIGINT`, `/ready` immediately returns `503` while the
  server continues handling requests for `SHUTDOWN_DRAIN_MS` so the load balancer drains traffic. It
  then stops accepting connections, waits up to `SHUTDOWN_TIMEOUT_MS` for in-flight requests and
  background tasks (reconciliation pass, purge batch, deployment tasks), closes the pool, and exits
  `0`.
- **Logging:** Structured JSON lines on stdout (`crates/server/src/log.rs`) with `timestamp`,
  `level`, `message`, request method/path (without query string), status, `duration_ms`, and error
  `cause` chains on `5xx`. Handlers return typed errors rather than logging directly so each failure
  logs once. Headers and bearer tokens are never logged. Successful `/health` and `/ready` probes
  are suppressed (they previously accounted for 94% of log volume). Startup errors print plain-text
  `ERROR:` lines to stderr and exit `1`.
- **Terminal output:** Names and emails come from users, so everything the CLI and the logger print
  goes through `crates/server/src/printable.rs`, which escapes control characters and
  text-direction marks. Command tables are built only from `table_row`, which escapes each value.
- **TLS:** The container image bundles Amazon RDS CA certificates via `PGSSLROOTCERT`, enabling
  `sslmode=verify-full` against RDS out of the box.

The process wires four runtime capabilities in `AppState` (`crates/server/src/lib.rs`): `Clock`
(trait object newtype in `crates/store/src/clock.rs`), identity provider configuration, Postgres
pool, and optional `Mailer` (trait object newtype backed by `Smtp` in `crates/server/src/mail.rs`
when `SMTP_HOST` is set and `MAIL` is not `off`). It also holds `SlackApp` config, `Outside` (the
only way to the shared HTTP client; see [Load](#load)), `Log` (trait object newtype for test
inspection), `SignInPolicy` (default `Closed`), and `Admission` (default `AdmitAll`). Tests swap
capabilities directly via constructors, intentionally avoiding a DI framework (the TypeScript
version used Effect layers; Rust equivalents like `aerosol` would add indirection for four
capabilities). `clippy.toml` enforces this boundary by banning direct wall-clock reads, env reads,
HTTP client construction, and SMTP transport construction outside the designated wiring modules.

Custom binaries extend Tidegate without forking by passing a `Deployment` implementation
(`crates/server/src/deployment.rs`) to `cli::main` (the community `main.rs` passes `()`). A
`Deployment` can supply custom sign-in and admission policies, extra migration sequences, custom or
overridden CLI subcommands, additional HTTP routes (automatically claiming their paths from SPA
fallback, with standard logging and panic handling), background tasks (participating in graceful
shutdown), and a custom retention policy (still clamped to keep the previous month whole across all
time zones).

For local development, `pnpm dev` launches Postgres, Mailpit, the Rust server, the local identity
stub, and Vite via `.eph` (`vite.config.ts` proxies backend paths to Rust). `compose.yaml` runs the
production container image with Postgres, `migrate`, and Mailpit locally. See
[docs/deploy.md](docs/deploy.md) for deployment requirements and
[docs/operating.md](docs/operating.md) for troubleshooting.

### Load

Every database-backed route passes through an in-memory per-replica load gate
(`crates/server/src/load.rs`, rules in `crates/domain/src/load.rs`) that limits concurrent in-flight
calls rather than requests per second. Concurrency limits track actual pool and Postgres saturation
directly, preventing one bursty caller or slow spend report from exhausting a replica's connections.
Client registration is the one route with a rate limit as well (see [Agents](#agents)). It needs no
credential and every call adds a row, so limiting how many run at once wouldn't limit how many rows
they add.

- **Slots:** Each replica allows as many concurrent DB calls as its pool size, and each caller is
  capped at `LOAD_PER_CALLER` slots (default `ceil(pool_size / 3)`, e.g., 4 of 10), so at least
  three callers are needed to saturate a replica. Slots are held until the response is ready or the
  client disconnects, except while a call waits on another service (see **Outside calls** below).
  Per-caller semaphores are allocated lazily only when a caller saturates its slots, and the
  hold-time EWMA is updated lock-free.
- **Caller identification:** Identified synchronously from the request before any DB query. A
  request with a Tidegate-prefixed bearer token (API key, session, or agent token) is its own caller
  only if this replica has seen that token authenticate in the last hour (`load/proven.rs`). The
  replica remembers the hashes of the last 4,096 such tokens. The set affects only which slots a
  call uses; the database still checks every token. Every other request is identified by client IP:
  OAuth callbacks, token exchange, client registration, and any token the replica hasn't seen
  authenticate, since a well-formed token alone doesn't identify anyone. The code that looks a token
  up is what reports the result (`load::token_proven` and `load::token_refused`, called from the
  session extractor, the tenant call's result, and MCP authentication). A successful response alone
  proves nothing, because a public route succeeds without looking at the token. A refused token,
  such as a revoked key, is forgotten immediately. The SHA-256 is computed once and passed to the
  `Credential` extractor via request extensions.
- **Client IPs:** The socket IP or, when `TRUSTED_PROXY_HOPS > 0`, the Nth entry from the right in
  `X-Forwarded-For` (falling back to the socket IP if malformed or too short; default `0` ignores
  the header). IPv6 addresses are grouped by `/64`, because one client commonly controls a whole
  `/64`.
- **Callers identified by IP share half:** All callers identified by IP together use at most half
  of anything callers share on a replica (`strangers_share`): 5 of 10 slots, 1 of the 2 spend report
  slots, half of the outside calls, and half of the memory for request bodies. Such a call waits for
  its place in that half before it joins any line that authenticated callers wait in, so requests
  from any number of IPs delay only each other. A token's first call to a replica after a deploy,
  or after an hour without one, is counted by IP too.
- **Queueing and early rejection:** Calls finding no free slot wait FIFO (fair tokio semaphore) up
  to `LOAD_BUDGET_MS` (5 seconds total for wait + execution). Each queue tracks an EWMA of slot hold
  time (weight 1/5); if queued work ahead plus estimated execution already exceeds the remaining
  budget, the gate rejects immediately instead of making the client wait 5 seconds. Accepted HTTP
  sockets enable `TCP_NODELAY`, path/query extractors borrow strings directly without intermediate
  JSON maps, JSON payloads fast-path `serde_json::from_slice` before invoking `serde_path_to_error`
  on failure, and stdout request logs format and flush in batches on a dedicated background writer
  thread.
- **Request bodies (`load/bodies.rs`):** The gate reads each body before the call waits for a slot,
  so a slow upload never ties up concurrency. Every limit is a constant in
  `crates/domain/src/load.rs`:
  - Each route's limit fits the largest body that is valid there: 2 MiB for spend queries, over the
    API or MCP (a filter with 16 labels of 100 values each is 1.7 MB), 25 MiB for
    `/github/webhook` (the most GitHub sends, and it never resends a delivery), and 128 KiB for the
    rest. `domain_load` builds the largest valid bodies and checks them against the limits. A
    deployment sets its own with `RouteLane::body_limit`. A longer body returns `413` as soon as its
    declared or received length passes the limit.
  - A body has 10 seconds to arrive in full, or the request returns `408`. AWS ALB buffers a
    request's headers but forwards its body as it arrives, so the server sets this deadline itself.
  - A replica holds at most 64 MiB of bodies at once: 32 MiB from authenticated callers and 32 MiB
    from callers identified by IP. Neither half can use the other's. Bytes count from when they
    arrive, not when they are declared, until the response is ready.
  - When a half is full, a new body makes room by cutting off the oldest request in that half that
    isn't being served yet, whether its body is still arriving or it is waiting for a slot. That
    request returns `503`. Most requests are served within milliseconds, so one that is still
    waiting after many others has a slow or stalled client, or a caller with many calls queued. A
    request that has its slot keeps its body. If those alone leave no room, the new body gets the
    `503`.
  - A body of up to 8 KiB, which includes any reservation or settlement with ASCII labels, doesn't
    count toward the memory. It is read however full the memory is, and takes no lock.

  Each of these refusals closes the connection rather than read the rest of the body.

  No caller has a limit on its own share, and the cut doesn't look for the caller that holds the
  most. An IP doesn't identify one client reliably, so neither would share the memory any more
  fairly, and a 25 MiB webhook would usually be the largest body waiting and so the first cut off.

- **Memory for large bodies:** Three things keep what a replica uses close to the bodies it counts
  when many large ones arrive at once. With all three, 1,000 deliveries of 25 MiB at once peak at
  140–180 MiB. The rest of the recommended limit
  ([docs/deploy.md](docs/deploy.md#resources)) is mostly for the kernel's socket buffers, which
  grow with the number of connections.
  - The server reads at most 8 KiB from a connection at a time (`connection.rs`). hyper otherwise
    grows a connection's read buffer to about 400 KiB when its client sends quickly, and the gate
    can't count those bytes, which would come to several times the ones it does.
  - A body's buffer grows as its bytes arrive instead of being allocated at its declared length.
  - The image sets `MALLOC_MMAP_THRESHOLD_`, so glibc returns large buffers to the system as they
    are freed instead of keeping some for each thread.

- **Outside calls:** Requests to other services (Google, GitHub, and Slack) go through `Outside`
  (`crates/server/src/outside.rs`), which owns the HTTP client and doesn't expose it. While a gated
  request waits for the other service, `Outside` returns its replica slots so another call can use
  the connection. The request keeps its caller's own slot, so `LOAD_PER_CALLER` still limits how
  many each caller has in progress. The time away doesn't count toward the hold-time EWMA. When the
  answer arrives, the request waits its turn for a slot again. That wait is never cut short, even
  past `LOAD_BUDGET_MS`, because the outside call may have already used a one-time code. A replica
  has at most 64 of these requests out or waiting to return (32 from callers identified by IP).
  Past that, the call fails as an unreachable service does. A handler must not hold a connection or
  transaction across an outside call. Background workers use `Outside` too, without slots or the
  cap.
- **Refusals:** Per-caller saturation returns `429 TooManyRequests`; replica saturation returns
  `503 Unavailable` (`code: "busy"`). Both include an integer `Retry-After` header (at least `1`
  second) based on estimated drain time (always `1` for body memory), and execute no database work.
- **Spend report lane:** Because spend reports can run for seconds, they use a separate nested lane
  (1 per caller, 2 per replica, plus a shared replica slot) with 3× timeouts (15 s DB statement
  timeout, 15 s load budget). Reports cannot starve reservations, and reservations cannot block
  reports. MCP spend reports enter the same lane via the `Mcp-Name` header (validated against the
  JSON-RPC body).
- **Unread responses (`load/answers.rs`, `connection.rs`):** A call returns its slots as soon as its
  response is made, so a client that reads slowly delays no one. The response then waits in memory
  the replica sets aside for unread ones:
  - The memory is 96 MiB (`ANSWERS_PER_REPLICA`), three of the largest spend report. A response
    counts whole until its connection is given its last part.
  - When it is full, a new response makes room by cutting off others. The first to go are those
    whose client has taken nothing for 250 ms (`ANSWER_PAUSE`) and has never come back for more,
    the longest wait first. Then the rest go, starting with the one whose client began to take its
    current 64 KiB longest ago. Over HTTP/2, a response of up to 64 KiB doesn't count as waiting
    while its client is reading others on the same connection.
  - A client that never reads still seems to take the start of its response, because its system
    buffers that much. So a client has come back only once it takes a part that had waited for
    250 ms, or has taken 1 MiB (`ANSWER_BUFFERED`), which is more than systems usually buffer.
  - A client that reads can therefore lose its response if it pauses, or reads more slowly than the
    others, while the memory is needed, most easily the first time it pauses. Any client loses it by
    taking longer than 60 seconds to make room for the next 8 KiB (`ANSWER_DEADLINE`,
    `ANSWER_PART`).
  - Each of these responses declares its length, and one that is cut off ends before reaching it, so
    a client can't mistake part of a response for all of it.
  - Over HTTP/1.1, a response of up to 64 KiB (`SMALL_ANSWER`) is given to its connection at once
    and doesn't count. All callers share the memory, because only a call that has authenticated gets
    a larger one.
  - An HTTP/2 connection carries many responses at once, and its client decides how much of each it
    has room for. So over HTTP/2, a gated response of any size counts, as long as its length is
    known. hyper takes a response's next part before the client has room for it, and holds that part
    until the connection closes, so 8 KiB of a response that was cut off can stay in memory. The
    rest is freed at once. The response ends with a reset if its client makes room for it later.
  - A connection is given 8 KiB of a response at a time. Linux also buffers what it is given, in
    memory that counts toward the container's limit. It takes no more once 16 KiB has yet to be sent
    (`TCP_NOTSENT_LOWAT`). That doesn't slow a client that reads, because data already on its way to
    the client isn't counted.
  - Linux keeps what it has buffered even after the server closes the connection, for as long as the
    client stays connected. So an HTTP/1.1 connection whose response is cut off is reset, which
    frees it at once. An HTTP/2 connection stays open, because it carries other responses.
  - Linux drops any connection whose client takes nothing for 60 seconds while Linux has something
    to send it (`TCP_USER_TIMEOUT`), including one the server has closed. This applies to responses
    of every size and on every route. It doesn't see a response that an HTTP/2 client has no room
    for, because that one waits in the server, where the limits above apply.
  - What this bounds is the memory for the responses that count, how much Linux buffers for each
    connection, and how long it keeps that for a client that takes nothing. Each connection also
    takes some memory for itself: its buffers, and a response of up to 64 KiB, or up to 8 KiB of
    each open response over HTTP/2. The total for those grows with the number of connections, which
    Tidegate doesn't limit itself. The process's open-file limit does, and past it new connections
    wait.
- **Ungated routes:** `/health`, `/ready` (must answer even under saturation so load balancers keep
  the replica in rotation), `/openapi.json`, static web assets, legacy guide redirects, OAuth
  metadata/preflights, and sign-in initiation. `server_load` checks the server's route table, so a
  new route fails the tests until it gets a lane or joins that list. A deployment's added routes
  pass ungated unless they register a lane (`Routes::lane`), which shares the replica's slots. An
  ungated route's body is limited to 128 KiB, but has no deadline and doesn't count toward the
  replica's body memory. Its response doesn't count toward the memory for unread ones either. The
  server's own ungated routes return either a few hundred bytes or static content that every response
  shares, such as `/openapi.json`, so a large one that isn't read takes no more memory than its
  connection's buffers do.

Load queues live solely in each replica's memory, and idle callers are evicted automatically. The
admission policy runs after acquiring a slot, keeping hosted plan limits separate from per-replica
overload protection.

The Postgres pool disables `test_before_acquire`, saving one round trip (roughly 20% of a
reservation's latency) since it still can't guarantee mid-query survival. If a pooled connection dies
(DB restart, failover, idle close) or pool acquisition times out, Tidegate maps it to
`503 Unavailable` (`code: "database_unavailable"`, `Retry-After: 1`) via `lost_connection` in
`crates/store/src/pool.rs` rather than `500`. Tidegate never retries failed DB calls internally
because an interrupted commit may have succeeded; callers decide whether retrying is safe
(reservations and settlements are idempotent by ID).

## API

HTTP handlers live in `crates/server/src/api/` over types in `crates/domain/src/model/`.
`/openapi.json` serves the OpenAPI 3.1 spec generated from those types (committed at
`crates/server/assets/openapi.json` and enforced by a test). `TidegateApi` in `src/api.ts` defines
the matching Effect `HttpApi` contract used by the web app client and verified by the contract
suite (see [Two descriptions of one API](#two-descriptions-of-one-api)).

Endpoints under `/tenants/{organization id}`:

- **Reservations & settlements:** `POST /reservations` (`ReserveRequest`) and `POST /settlements`
  (`SettleRequest`). A budget denial returns `429` with the budget ID, `budgetName`, window, limit,
  spend, unit, and `frozen` flag. A dollar budget encountering an unpriced meter returns `422`
  naming both.
- **Apps & environments:** `GET /apps`, `POST /apps`, `DELETE /apps/{id}` (`409` if referenced by
  any key or reservation). `GET /environments` returns environment names in use.
- **Meters, prices & budgets:** `GET/POST /meters`, `DELETE /meters/{id}` (`409` if any reservation
  has charged it; otherwise cascades to its budgets and prices); `GET/POST /prices`,
  `DELETE /prices/{meter}/{starts at}` (`409` on a meter's earliest price while tracked by a dollar
  budget); `GET /budgets`, `GET /budgets/{id}`, `POST /budgets`, `PUT /budgets/{id}/limit`,
  `PUT /budgets/{id}/name`, `PUT /budgets/{id}/status`.

  Create endpoints are idempotent: repeating an identical definition returns the existing resource,
  while a different definition for the same ID (or `(meter, startsAt)` for prices) returns `409`.
  `NewBudget` accepts `name`, `id`, or both: omitting `id` generates one (and retries with an
  identical definition match the active budget with that name, while differing definitions return
  `409 BudgetNameTaken`); omitting `name` defaults it to `id`. Renaming logs `BudgetRenamed` only
  when the name actually changes; active case-insensitive name collisions (on rename or unarchive)
  return `409 BudgetNameTaken`. Budget responses include the spend of the highest-spending splits
  in the budget's unit, with its priced dollar cost and unpriced unit count; how many splits have
  spend (`splits`) and the same three amounts for all of them together (`total`);
  `limit_microdollars`; and the effective window anchor. `spend` holds up to 1,000 splits in one
  answer (see [Concurrency](#concurrency)). Dollar budgets require current prices on all meters
  (`422` otherwise). Budget `app` (default null, `422` for unknown apps) and `environment` (default
  null, any valid name accepted) narrow scope.

- **Alerts & Slack:** `PUT /budgets/{id}/alerts` updates a budget's alert list (logged only on
  change; returns `422 AlertsNeedDailyWindows` for windows under 1 day). `GET/PUT /alert-preference`
  manages the caller's personal email alert preference (`true | false | null`, requires `leave`
  capability, not logged in history). `GET/PUT/DELETE /alert-address` manages the organization alert
  address (`audit` to read, `members` to modify; `409 MailOff` when email is disabled,
  `429 TooManyConfirmations` past daily caps). `GET /slack-channels`,
  `PUT/DELETE /slack-channels/{workspace}/{channel}` (body `{"alerts": …, "accessChanges": bool}`,
  where `alerts` is `{"_tag": "All"}`, `{"_tag": "Chosen", "budgets": [...], "apps": [...]}`, or
  `{"_tag": "None"}`, with `None` and `false` together refused as `400`; `audit` read / `members`
  write, never exposes webhooks), and `POST /slack-installs` (same body; returns Slack OAuth URL
  and sets state cookie; `409 SlackOff`, `422` for unknown budget/app, `404 SlackChannelNotFound`).
- **Keys & history:** `GET /keys`, `POST /keys` (returns secret once; environment defaults to
  `production`), `DELETE /keys/{id}`. `GET /history` paginates newest-first via `?before=<next>`.
- **Members & access:** `GET /members`, `POST /members` (accepts either `email` or `github` plus
  role and optional `"mail": false`; returns `{member, mailed}`; GitHub lookup may return
  `422 GitHubAccountNotFound`, `502 GitHubUnavailable`, or `404 ProviderOff`; same person with same
  role is idempotent and unmailed, different role returns `409`; `Joining::WhenAccepted` returns
  `409 MembershipNeedsAcceptance`), `PUT /members/{person}/role`, `DELETE /members/{person}` (`409`
  if removing or demoting the last admin; self-removal requires `leave` and logs as leaving).
  `GET /access` returns the caller's capability list (e.g., `["read", "audit", "leave"]`).
- **Spend reports:** `POST /spend` (`SpendQuery`, POST for structured body). Callers pass 2 to 401
  strictly increasing period boundary timestamps, keeping calendar/timezone logic client-side.
  Filters intersect non-empty lists per facet (apps including null, environments, vendors, meters,
  label values). Groupings support any unique combination of facets (up to 16 label keys); only
  combinations with actual spend produce rows, avoiding Cartesian explosions. A report of more than
  32 MiB returns `422 SpendReportTooLarge` with the limit as `maxBytes` (see
  [Concurrency](#concurrency)), and the message tells the caller how to narrow it. The Spend page
  keeps its range, grouping, and filter controls when that happens, and reads the labels it offers
  to group by from the same spend without a grouping. Each row reports
  period, group values, meter, units, priced micro-dollars, and unpriced units, alongside all label
  keys seen across matched reservations.

Unauthenticated top-level endpoints:

- `GET /features`: reports deployment capabilities (`mail`, `slack`, `githubApp`) so the web app
  adapts its UI.
- `POST /alert-address-confirmations`: confirms an alert address from its verification token
  (returns org name and address, or `404 ConfirmationNotFound` for invalid/used/replaced/expired
  tokens; no session required because possessing the token proves inbox access).

User account endpoints under `/account` (session required; API keys receive `403`):

- `GET /account`: returns the signed-in user and their memberships.
- `POST /account/sign-out`: invalidates the current session.
- `GET /account/agents` and `DELETE /account/agents/{id}` (`404 AgentNotFound` for missing or other
  users' grants; see [Agents](#agents)).
- `POST /account/authorizations/check` and `POST /account/authorizations`: validate and submit
  OAuth consent decisions for agents.

### Errors

All non-2xx responses use a single JSON envelope: `{"_tag": "...", "message": "...", ...}` with a
machine-readable tag, a plain-English message, and structured error fields. Every operation has its
own typed error enum (`crates/domain/src/errors.rs`), so endpoints cannot emit unexpected tags and
the OpenAPI spec stays exact. Denial messages are formatted for service logs with readable amounts,
quoted split values when needed, and window reset timestamps (omitted when an unanchored budget
denies its first reservation, since no window exists yet).

Cross-cutting HTTP error envelopes:

- `401 Unauthorized` (with `WWW-Authenticate: Bearer`) for missing/invalid credentials;
  `403 Forbidden` when credentials lack permission in the tenant.
- `403 NotAdmitted` and `503 Unavailable` (with `Retry-After` / `retryAfter` and optional `code`)
  from the deployment's admission policy.
- `429 TooManyRequests` (per-caller load gate), `503 Unavailable`
  (`code: "busy"` for replica load gate and its body memory, `code: "database_unavailable"` with
  `Retry-After: 1` for lost/timed-out DB connections).
  Budget denials also use `429` with `_tag: "Denied"`.
- `400 BadRequest` with field-level path and reason for malformed JSON, missing/mistyped fields,
  unknown fields (`deny_unknown_fields`), out-of-range values, invalid label keys (rejected, never
  silently dropped), non-integer numbers where integers are required, or bad path/query params.
- `415 UnsupportedMediaType` for non-`application/json` bodies; `413 PayloadTooLarge` over 128 KiB
  (2 MiB for spend queries and MCP, 25 MiB for GitHub webhooks); `408 RequestTimeout` for a body
  that takes more than 10 seconds to arrive. See [Load](#load).
- `404 NotFound` (case-sensitive routing, no trailing or doubled slashes) and
  `405 MethodNotAllowed` (with `Allow`).
- `500 Internal` with an opaque message (details logged server-side).

Authentication runs before body decoding (missing auth always returns `401`), while API key lookup
happens inside the tenant call after decoding (an invalid key paired with an invalid body returns
`400`). String lengths count Unicode scalar values, and all integers are bounded at `2^53 - 1` for
JavaScript interoperability.

### Two descriptions of one API

Tidegate was originally written in TypeScript using Effect before being ported to Rust. The Rust
server preserved the exact API semantics (routes, methods, JSON shapes, success statuses, domain
error tags/fields, validation rules, and ledger arithmetic) while standardizing accidental
Effect/JavaScript quirks (missing error messages, silently dropped invalid label keys, `1.0`
accepted as integer, UTF-16 string lengths, UTF-16 sorting, tolerant trailing slashes, and
library-specific MCP transport). Because only one small internal service used Tidegate at the time,
the port was the cheapest point to standardize.

`src/api.ts` and `src/model.ts` remain the TypeScript contract for the web app's typed client and
form validation. The Rust server does not read them; instead, the contract test suite
(`src/contract.test.ts`) drives the compiled Rust binary using the web app's client on every
`pnpm check`, ensuring any API change updates both sides in the same commit.

On the Rust side, both OpenAPI 3.1 (`openapi.json`) and MCP tool input schemas (JSON Schema
2020-12, with referenced schemas hoisted into `$defs` by `crates/server/src/mcp/schema.rs`) derive
from a single `utoipa::ToSchema` annotation on each domain model type, avoiding dual derives like
`schemars` that could drift apart.

## MCP

`crates/server/src/mcp/` serves a stateless MCP server at `POST /mcp` supporting MCP `2026-07-28`
only over JSON-RPC 2.0. Because that revision has no handshake or session state (every POST carries
the protocol version and client capabilities), each request runs completely independently. Older
clients sending `initialize` are rejected, and `GET`/`DELETE` return `405`.

MCP exposes tools mirroring the organization management API: listing, creating, and removing apps,
meters, prices, and budgets; renaming budgets and updating limits/status/alerts; listing, creating
(returning the secret once), and revoking API keys; listing members; reading change history; and
running spend reports. Sensitive identity and notification routing operations (managing people,
alert email addresses, personal alert preferences, Slack channels, and GitHub App installations) are
intentionally omitted so agents cannot alter who can sign in or where alerts go. Reserving and
settling are also omitted because people don't reserve spend. `spend_report` simplifies the HTTP
endpoint for LLMs by taking a time range and UTC granularity (`whole`, `days`, `weeks` starting
Monday, or `months`) instead of raw boundary arrays, capping periods cleanly before allocating.
`list_budgets` and `get_budget` return budgets as the API does, and their descriptions say when a
budget has more splits than the answer shows and how to read one that is left out. All roles see all
tools with MCP read/destructive/idempotent hints; unauthorized calls return a tool error.

Transport validation (`crates/server/src/mcp/transport.rs`) runs in strict order: reject any request
carrying an `Origin` header (browser protection), require JSON content-type and a single JSON-RPC
object (no batches), verify `MCP-Protocol-Version` and `Mcp-Method` headers match the body, and
validate the method. Notifications return `202` as a no-op. Recoverable failures (invalid arguments,
permission denials, domain errors) return MCP tool errors wrapping the API error envelope; server
bugs return an opaque JSON-RPC internal error.

The server's instructions direct agents to read the [user guide](#guide) before making changes and
provide [support links](#getting-help). `get_api_endpoint` supplies the organization's ID and API
base URL to fill in guide placeholders. The server exposes tools only (no MCP resources).

## Web app

The web app is a React SPA in `web/`, served directly by the Rust server for all non-API paths
(see [Server](#server)). `/` redirects to **Spend** unless a custom deployment overrides it. Every
route requires a signed-in session except `/sign-in`, `/confirm-alert-address`, and any public
routes added by a deployment.

The authenticated shell displays a sidebar with the Attune mark, **Spend**, and **Budgets** at the
top, and **Support** (Docs, community, support email), **Settings** (sub-nav at `/settings` for
Meters, Apps, Keys, People, Alerts, History, GitHub, and Your account), and the user menu at the
bottom. Legacy pre-Settings URLs redirect to their current paths. Signed-in users who don't belong
to an organization see a dedicated landing screen explaining how to get added and where to get help.
Organization views are designed for desktop viewports: below 768 px, tables and charts are replaced
by a prompt to use a wider screen, while sign-in, OAuth consent, and the no-organization screen
remain mobile-friendly. `index.html` includes Open Graph metadata (referencing the preview image on
`attune.inc` with no hardcoded `og:url`) and serves real root icon files (`/favicon.ico`,
`/favicon.svg`, `/apple-touch-icon.png`, plus `/icon.png` for MCP clients) instead of inlined data
URIs so external fetchers resolve them reliably.

### Pages

- **Budgets:** Grouped by vendor (with multi-vendor budgets first under **Across vendors**),
  rendered as collapsible sections in a single aligned table card. Each vendor header shows budget
  count, attention badges, and this month's total vendor spend (computed from an ungrouped spend
  report in `sectionSpend` in `web/lib/budget-tree.ts` rather than summing nested budgets, avoiding
  double-counting across overlapping scopes/windows). Sections start collapsed unless there is only
  one, and auto-expand for deep links, open detail panels, or newly created budgets. Within each
  vendor, multi-meter budgets precede single-meter budgets, unit budgets precede dollar budgets, and
  narrower budgets nest beneath broader ones sharing the same unit and window length.

  Designed for quick triage across dozens of budgets (decided 2026-12-05), the page defines two UI
  attention levels (`concern` in `web/lib/spend.ts`): **yellow** at >=80% of limit and **amber**
  for at/over limit, on pace to exceed limit before reset, or frozen. When any budget needs
  attention, a **Needs attention** section appears above the list sorted by urgency (over limit ->
  on pace -> frozen -> >=80%, top 6 shown before folding; hidden when everything is healthy). Active
  budgets past 10% of their window (`windowElapsed` in `src/alerts.ts`, matching server pace logic)
  overlay slanted pace stripes on their gauge and show rounded pace estimates (nearest 15 minutes
  and 5%). Clicking any budget opens a slide-over detail panel persisted in `?budget=` (using
  browser history so Back closes the panel cleanly), displaying window dates, meters and current
  prices, scope, parent/sub-budgets, competing sub-budget warnings, alerts, notes, and actions.
  A split budget's row shows how many values it has, and opens to the eight that spent the most.
  Showing the rest reads that budget alone if the list held fewer of its splits than one answer
  can, then states how many are still left out. That read is kept by window, and used only while the
  list still leaves some of its splits out, so a new window never shows the last one's values. The
  values left out never spent more than the ones shown, so a count of values that need attention can
  fall short only when it includes every value shown, and then has a plus sign (`mayBeMore` in
  `web/lib/spend.ts`). Alert deep links (`/budgets?organization={tenant}#budget-{id}`) switch to the
  target organization, scroll to and highlight the budget, and clean up the query parameter.

  Admins can create, rename, edit limits, freeze/unfreeze, archive/restore, configure alerts (up to
  10 for daily-or-longer windows), and duplicate budgets. **Create budget** offers agent setup
  (generating an MCP prompt) or a manual dollar-budget form (unit budgets remain available via API
  and MCP) with preset windows (Monthly, Weekly, Daily, anchored to UTC boundaries so current spend
  counts immediately) or custom durations/anchors (UTC or local preview), fuzzy meter search,
  per-split budget sharing, and a live already-spent preview (`web/lib/already-spent.ts`).

- **Spend:** Cost-explorer view with date range presets or custom day ranges, period granularity
  (days up to 400, weeks, or months in local time), up to two grouping facets, and facet filters,
  all serialized in the URL. Renders a stacked bar chart (top 5 groups colored in stable alphabetical
  order using a colorblind-safe palette, remainder in **Other**) and a sortable breakdown table with
  one-click drill-down (filter + re-group, using browser Back to step out). Unpriced units appear
  next to dollar totals; when no priced spend exists, the view falls back to units for a single
  meter or lists unpriced totals without a chart for multiple meters. Displays a period-over-period
  comparison computed with matching period/group boundaries (truncating percentages so increases are
  never overstated, and noting when the prior period falls before `keptSince`). Keeps the previous
  report dimmed during refetches.
- **Meters:** Grouped by vendor, showing meter ID, vendor meter name, current price (with a
  **list price** label when deployment-managed), next scheduled price, tier summary lines,
  expandable price history, and linked budget counts. An attention banner at the top highlights
  unbudgeted and unpriced meters (hidden when empty). **Create meter** offers agent setup or a form
  combining meter creation with an optional initial price, then offers to create a budget right
  away. **Set price** pre-fills the meter's latest price tiers under **Higher rates for large
  requests** (offering vendor peer meters plus any already-counted meters) so updating rates doesn't
  accidentally drop tiers. Deleting a meter or price requires confirmation listing affected budgets
  and prices.
- **Apps:** Lists apps with key and budget counts, linking directly to filtered Spend views. Admins
  create and remove apps with confirmation showing cascading budget removals.
- **Keys:** Shows the organization's API base URL and all keys (name, app, environment, role,
  created, last used). Creating a key displays the secret once in a modal that only closes via its
  **Done** button (ignoring Escape and backdrop clicks) alongside a ready-to-run verification
  command.
- **People:** Lists members with display name, email (or `@login on GitHub` via `web/lib/people.ts`),
  and role. Admins add people by email or GitHub username (auto-detected via `@`), change roles, and
  remove members (protecting the last admin); any non-last-admin can leave. When email is enabled,
  adding by email sends an invitation unless unchecked, or notifies the admin if the daily email cap
  was reached.
- **Alerts:** Manages the organization's shared alert email address (unconfigured, pending
  confirmation with resend, or confirmed) and Slack channels (workspace, budget alerts, access
  changes, broken webhook warnings, add/edit/remove). Shows clear status messages when email or Slack is disabled on
  the deployment.
- **History:** Reverse-chronological audit log grouped by day, resolving actor names, agent client
  names, deployment labels, key names, budget display names (falling back to historical names if
  deleted), and formatted price tiers and alert diffs.
- **Your account:** Displays name, email, linked Google/GitHub providers (with linking/replacement
  and 10-minute recent-sign-in enforcement), personal email alert toggle (hidden when email is off),
  and connected MCP agents across all organizations with one-click disconnect.
- **Confirm alert address (`/confirm-alert-address?token=...`):** Unauthenticated page requiring an
  explicit **Confirm** click (preventing email link scanners from auto-confirming).
- **OAuth consent (`/oauth/authorize`):** Standalone approval screen for connecting MCP agents.

All UI controls gate on `GET .../access` (`web/lib/access.ts`), never on role names, and stay
hidden until capabilities load. Row actions open confirmation or form dialogs that remain open on
error to show server feedback.

### Extension points and design system

Custom deployments extend the web app without forking via `#extensions` (`web/lib/extensions.ts`,
defaulting to `web/extensions.tsx` via `package.json` `imports` and overridable via Vite/tsconfig
aliases). Extensions can register lazy-loaded routes under four parents (`public`, `root`, `shell`,
`settings`), add dynamic Settings navigation items and sidebar links, override the no-organization
screen, render top-of-page notices, customize sign-in copy and cross-links using the shared
`FrontDoor` component (`web/components/front-door.tsx`), and supply multi-organization selection,
menu items, and agent consent pickers (restricting agent consent to actual memberships). A build
may show an organization read-only (`Tenant.readOnly`), as for someone it lets look in without
changing anything; `useCan` then answers only the capabilities that read, so no control offers a
change the server would refuse. Route types remain fully type-checked with the core router.

The UI follows Attune's visual system (`web/globals.css`, Geist and Space Grotesk, teal accent,
Base UI + Tailwind in `web/components/ui/`). Semantic colors have strict meanings: magenta for
irreversible/destructive actions, yellow for attention, amber for urgent issues, and quiet gray for
healthy spend. Contextual explanations live behind `?` help popovers (`web/components/ui/help.tsx`)
to keep pages uncluttered. Large counts above 1M abbreviate to three digits with exact values in
tooltips; definitions and audit history are always exact. All forms validate against `src/model.ts`
schemas before submitting through the typed API client.

## Guide

The user guide (`docs/user-guide/`) consists of short Markdown pages for people and agents using
Tidegate. Keeping the guide in this repository ensures behavior changes and doc updates land in the
same PR. Attune's marketing site fetches `docs/user-guide/` from `main` at build time and renders it
at `https://attune.inc/tidegate/docs`, also serving raw Markdown at `<page>.md` for agents. When
`docs/user-guide/` changes on `main`, the `Publish guide` workflow triggers a site rebuild.

The contract between this repository and the site is enforced by `src/guide.test.ts`: strict YAML
frontmatter (`title`, `summary`, unique `order`), plain relative links (`budgets.md`,
`budgets.md#heading`) that the site rewrites to URLs, and permanent published filenames (tracked in
`PUBLISHED` so external links, MCP instructions, and `llms.txt` never break). Examples use
production-shaped placeholders filled in by the Keys page and MCP's `get_api_endpoint`.

The web app's Support menu, OpenAPI `externalDocs`, and agent setup panels link to the hosted guide.
Legacy in-app paths (`/guide`, `/guide/{page}`, `/guide/{page}.md`) return `301` redirects from the
Rust server (`moved_guide_page` in `crates/domain/src/paths.rs`, mapping `introduction` to the guide
index / `_index.md`) so agents and bookmarks land without loading the SPA; the client router also
redirects in-app navigations (`guidePage` in `src/guide.ts`).

### Getting help

Community support lives on GitHub Discussions (for questions) and GitHub Issues (for bugs), reached
via `https://tidegate.attune.inc/community` (`SUPPORT_URL` in `src/guide.ts`, decided 2026-12-03).
The server answers `/community` with a `302` redirect to `COMMUNITY` (`crates/domain/src/paths.rs`)
so the destination can change in one place without caching stale redirects. `SUPPORT.md`,
`CODE_OF_CONDUCT.md`, and `.github/` templates configure the GitHub experience. Paid plans add
`support@tidegate.attune.inc` (`SUPPORT_EMAIL`) and a dedicated Slack channel (configured manually).
The Support menu, no-organization screen, and MCP instructions surface these channels (with
contract tests keeping URLs in sync). No response-time SLA is promised in-app.

## Reconciliation

Future vendor usage reconciliation will compare Tidegate's recorded spend against vendor billing
reports to detect calls that bypassed Tidegate or settled inaccurately. The data model already
supports it:

- Every meter records its `vendor` and `vendorMeter` identifier for mapping to vendor usage exports.
- Spend is stored as individual timestamped reservations with both estimated and settled quantities
  rather than only aggregate counters, allowing exact recomputation over any retained vendor billing
  period.

## Alerts

Budget alerts notify teams when spend approaches a limit before reservations are denied, delivering
to email (see [Model](#model)) and connected Slack channels (see [Slack](#slack)).

- **Evaluation job:** Every replica checks budget alerts once a minute (`alerts_task` in
  `crates/server/src/mail.rs`, `check_alerts` in `crates/store/src/ledger/alerts.rs`). One query
  loads all active budgets with alerts (excluding purged orgs, frozen/archived budgets, and windows
  under 1 day). `firing_range` (`crates/domain/src/rules/alerts.rs`) works out, using exact `u128`
  arithmetic, the range of spend each alert fires for, and one read per budget asks Postgres whether
  any split is in it that hasn't already fired. A budget's splits are never loaded into the server.
  Pace alerts wait until 10% of the window has elapsed (preventing noisy early-window projections)
  and suppress themselves once actual spend reaches the same percentage (covered by the `spent`
  alert). For each budget with firing alerts, a short transaction prunes firings older than the
  previous window (retaining the prior window for replica clock skew), inserts new `alert_firings`
  rows (re-verifying the budget is still active at the same limit with the alert still configured),
  resolves recipients, and queues one email per recipient listing newly fired alerts (most urgent in
  the subject: `spent` before `pace`, highest percentage first, listing up to 20 splits plus a count
  of remaining splits). Each record inserts up to 1,000 of an alert's splits, highest spend first,
  and an alert that has fired for that many (`FIRED_SPLITS`) fires for no more in that window at
  that limit, so a label with a value for every reservation doesn't add a firing for each. Including
  `limit` in the firing primary key automatically re-arms alerts when an admin raises a budget
  limit. Replicas run without leader election: the unique key ensures only one replica wins each
  firing and queues notifications.
- **Email recipients:** The confirmed organization alert address plus every opted-in member who has
  signed in (deduplicated). Admins default to opted in when no confirmed organization alert address
  is set; non-admin members default to opted out. Users who have never signed in never receive alert
  emails, preventing spam abuse via member additions (only rate-limited invitation emails go to
  unverified addresses).
- **Email outbox (`crates/store/src/outbox.rs`):** Emails are queued atomically inside the deciding
  transaction and sent every 5 seconds by each replica when email is enabled. Senders claim one due
  row at a time using `FOR UPDATE SKIP LOCKED` with a 5-minute lease and a 2-minute SMTP send
  timeout (guaranteeing leases never expire mid-send). Failures back off exponentially from 1 minute
  to 1 hour and mark the email failed after 8 attempts (~2 hours); permanent recipient rejections
  (`550`, `551`, `553`) and invalid addresses fail immediately, while credential/server errors retry
  so operators can fix configuration without losing mail. Sent and failed rows are retained for 7
  days and purged hourly. Delivery is at-least-once (duplicates occur only if a sender crashes
  between SMTP handoff and marking sent). Logs record only email ID, kind, and organization, never
  recipient, subject, or body.
- **Mailer & `MAIL=off`:** `AppState` holds `Option<Mailer>`, constructed from `SMTP_HOST` (STARTTLS
  by default, plus TLS or plain for local Mailpit) unless `MAIL=off`. All emails are plain text with
  `Auto-Submitted: auto-generated`. If neither email nor Slack is enabled, the alert job does not
  run so replicas without notification config don't swallow firings during a rollout. Setting
  `MAIL=off` disables email while keeping and validating all SMTP environment variables (preventing
  broken configs from hiding until re-enabled); the web app hides mail-only settings and guides
  reflect Attune's hosted state (Slack-only while email is off).
- **Organization alert address:** Managed by admins (`members` capability, logged in history).
  Setting an address queues a verification email containing a 32-byte `tgv_` token (stored as
  SHA-256, valid for 7 days) pointing to `{PUBLIC_ORIGIN}/confirm-alert-address?token=...`.
  Confirming via `POST /alert-address-confirmations` requires no session and isn't logged in
  history. Resending to the same pending address is rate-limited to once per minute; global daily
  caps (5 per mailbox across all orgs, 10 per org) reject excess changes with
  `429 TooManyConfirmations` without mutating state. Returns `409 MailOff` when email is disabled.
  An address on file from before the email rule that breaks it counts as no address: the alert job
  emails the admins instead and logs a warning, and the Alerts page shows none.
- **Personal preference:** Controlled via the `leave` capability (excluding keys and stand-ins) in a
  single statement and excluded from organization history.
- **Invitation emails (`crates/domain/src/rules/invitations.rs`,
  `crates/store/src/ledger/invitations.rs`):** When email is enabled, adding a member by email
  queues an invitation email (unless `"mail": false` is passed; custom deployments with acceptance
  flows use `Extension::mail_invitation` and optional `SignInPolicy::invitation_note`). Invitations
  carry no auth token, just `{PUBLIC_ORIGIN}/`, since joining requires signing in with an
  authoritative account for that address. Someone added at a non-Gmail address is told it must
  belong to a Google Workspace account. Daily caps (3 per mailbox globally, 50 per inviter
  across all orgs, tracked via `outbox.requested_by`) prevent spam without blocking team onboarding:
  past either cap, the member is still added with `mailed: false` so the UI prompts the admin to
  notify them directly. Erasing an inviter deletes their queued/sent invitations.
- **Addresses and mailboxes:** An `Email` (`crates/domain/src/ids.rs`) is a plain lowercase ASCII
  address: a dot-atom of at most 64 characters, `@`, and a dotted domain, with no display name,
  brackets, quotes, or comments. The SMTP mailer parses the stored recipient as a bare address,
  never as a mailbox with a name, so an email goes to exactly the address on file. One mailbox can
  have many addresses, so the daily caps count by `Email::mailbox`, which drops a `+tag` everywhere
  and, at Gmail, dots and the `googlemail.com` domain. `enqueue` stores it in `outbox.mailbox`, so
  the rule exists only in Rust. The email itself still goes to the address as given. The published
  schema's pattern leaves out the 64-character limit, which its description gives instead, because
  many regular expression engines can't express it.
- **Emails on file:** `Email` is the rule for an address someone gives now, including the 64
  characters SMTP allows before the `@`. An email already on file may be older than the rule, so
  people, sessions, and history are read with their emails as plain strings, and one old row can't
  fail a list for everyone. Code that emails someone on file parses the address first and skips one
  that isn't an `Email`.

## Slack

Budget alerts can also post to Slack channels, using the same evaluation job and transaction as
email alerts (see [Alerts](#alerts)). A channel can also get access changes: a post as each change
to who can use the organization commits.

- **Slack App & webhooks:** A deployment configures one Slack App (`SLACK_CLIENT_ID` and
  `SLACK_CLIENT_SECRET`; see [docs/deploy.md](docs/deploy.md)) requesting only the
  `incoming-webhook` scope (`crates/domain/src/slack.rs`). Slack's OAuth picker lets the admin pick
  a channel and returns workspace/channel IDs, names, and a single-channel webhook URL. Tidegate
  discards the OAuth access token and stores only the webhook. This follows least privilege and avoids `chat:write`
  and channel-listing logic (trading off threads, edits, and automatic rename syncing). Webhooks are
  treated as secrets: stored in `slack_channels.webhook`, never returned by APIs or logged, and
  posted only to URLs under `https://hooks.slack.com/` with HTTP redirects disabled.
- **Channel routing:** Channels are keyed by `(workspace_id, channel_id)` (allowing multiple
  workspaces per org); re-adding a channel replaces its webhook, names, and filter, and clears any
  error state. What a channel gets is a `ChannelPosts` (`crates/domain/src/model/slack.rs`, the body
  of both the install and update endpoints): its budget alerts (`ChannelAlerts`) and whether it
  gets access changes. Budget alerts are `All` budgets (including future ones), `Chosen` budgets
  and apps (up to 100 each, deduplicated per post), or `None`. `ChannelPosts::new` refuses `None`
  without access changes, so a channel always gets something; an empty `Chosen` keeps its own
  meaning. Foreign keys in `slack_channel_budgets` and `slack_channel_apps` automatically remove
  deleted targets; if all chosen targets are deleted, the channel stops posting alerts (highlighted
  in the UI) rather than silently widening to `All`. That is why `None` is stored as its own
  column (`slack_channels.no_budgets`) instead of as an empty choice: an admin's "no budget alerts"
  and a selection emptied by deletions read differently. Choice rows outrank `no_budgets` when
  reading, so a pre-23 replica that writes choices without clearing the flag still reads back as
  `Chosen`. `slack_channels.access_changes` holds the access-changes choice, and
  `slack_installs.access_changes` carries it through Slack's callback.
- **Access changes:** `Change::changes_access` (`crates/domain/src/model/history.rs`) names the
  built-in changes that post: `MemberAdded`, `MemberRoleChanged`, `MemberRemoved`, `KeyCreated`,
  and `KeyRevoked`. A deployment's own `DeploymentEntry` posts only when it is marked with
  `DeploymentEntry::access_change` (see
  [Access control and deployment extensions](#access-control-and-deployment-extensions)).
  `Ledger::write_history`, the one funnel every recorded change passes through just before commit,
  queues one `access_change` post per change per channel with `access_changes` set and no
  `problem`, in the same transaction, so a post is queued exactly when its change commits and a
  refused change posts nothing. It queues only when the deployment posts to Slack
  (`Tenants::posting_to_slack`, set by `AppState::with_slack`), mirroring how the alert job queues
  nothing while Slack is off, so no backlog builds up to flood a channel later. The read takes
  `FOR KEY SHARE` on the channel rows, so a concurrent channel removal waits rather than failing
  the post's foreign key. Lock order is organization, then channel: a change of an admin's
  membership has already locked the `tenants` row (it keeps `tenants.admins`) when it posts, so
  posting and every channel change (add, update, remove) take the `tenants` row
  (`Ledger::lock_tenant_for_slack`, `FOR NO KEY UPDATE`, which reservations' `KEY SHARE` doesn't
  wait for) before any channel row. A channel change that locked the channel first could
  deadlock with a promotion. `access_post` (`crates/domain/src/rules/slack.rs`) words a post
  as who did what to whom ("Ada Admin (ada@example.com) made alex@example.com an admin of Acme."),
  with names and emails, since posts go to the organization's own Slack; a key's post names its
  name, role, app, and environment, never its id or secret. A deployment entry posts its summary
  with the escaped subject in place. Every post ends with why the channel got it and a link to
  change it.
- **Installation flow:** `POST /tenants/{tenant}/slack-installs` (requires `members` capability)
  records a 10-minute `slack_installs` row keyed by the SHA-256 of a random `tgi_` state, sets a
  matching cookie (`__Host-tidegate-slack` over HTTPS), and returns Slack's authorize URL.
  `/auth/slack/callback` (`crates/server/src/slack.rs`) verifies the cookie matches the state
  (preventing cross-org CSRF), atomically consumes the row (`DELETE ... RETURNING`), re-checks that
  the session is active and the user is still an admin, exchanges the code, saves the channel with
  history and a welcome post (proving the webhook works immediately), clears the cookie, and
  redirects to `/settings/alerts?organization=...&slack=...` (or renders a `502` error page on
  exchange failure). Signing out deletes pending installs; the hourly cleaner prunes expired ones.
- **Posting & outbox (`crates/store/src/slack.rs`, `crates/domain/src/rules/slack.rs`):** When
  alerts fire (`Deliveries` in `crates/store/src/ledger/alerts.rs`), Tidegate queues escaped
  `mrkdwn` posts (most pressing alert first, up to 10 splits, truncated past 3,900 chars inside
  Slack's 4,000-char limit) to every healthy matching channel. `slack_outbox` follows the same
  5-second poll, `FOR UPDATE SKIP LOCKED`, 5-minute lease, 2-minute timeout, 8-attempt backoff, and
  7-day retention rules as the email outbox. `read_post_response` inspects Slack responses: `2xx`
  succeeds; permanent channel/app errors (archived, deleted, revoked) mark `slack_channels.problem`
  (guarded by webhook match so a concurrent re-install isn't clobbered) and drop queued posts for
  that channel; malformed payloads drop only that post; transient errors retry. Logs record only
  post ID, kind, and organization.
- **Access & disabled mode:** `audit` reads channels; `members` modifies them; MCP does not expose
  Slack management. When unconfigured, `GET /features` reports `"slack": false`, install attempts
  return `409 SlackOff`, no sender runs, and existing channels pause cleanly. `tools/dev-identity.ts`
  stubs Slack OAuth and webhooks under `/slack/` for local dev and E2E tests.

## GitHub Actions

Tidegate meters GitHub Actions runner minutes and cancels workflow runs that exceed a budget using
a GitHub App. Unlike the workflow step `attunehq/tidegate-action`, which is advisory and can be
deleted in a pull request's workflow file, the GitHub App runs outside every repository, requires no
workflow edits, and measures billable minutes by GitHub's clock. Nothing a workflow or another
spender key does is trusted to say how long a job ran or whether it stopped.

- **App configuration & auth:** Configured via `GITHUB_APP_ID`, `GITHUB_APP_SLUG`,
  `GITHUB_APP_PRIVATE_KEY`, and `GITHUB_APP_WEBHOOK_SECRET` (all or none; see
  [docs/deploy.md](docs/deploy.md)). Requests Actions read/write (to read and cancel runs),
  organization Members read (to verify org ownership), and Metadata read, subscribing to
  `workflow_job` and `workflow_run` without ever reading repository code or workflow files. Calls to
  GitHub sign ephemeral 9-minute RS256 JWTs traded for 1-hour installation tokens on demand (no
  GitHub token state stored on replicas).
- **Shared reservation format:** Both the App and `tidegate-action` reserve jobs using ID
  `github-actions:{job_id}`, meter `github.{sku-with-hyphens}.minutes` (e.g.
  `github.actions-linux.minutes`), and labels `github.repository`, `github.workflow`, `github.job`,
  `github.actor`, `github.event`, and optional `github.branch` (each capped at 256 chars). Billable
  minutes are `max(1, ceil((completed - started) / 60s))`, or `0` if a job never started on a
  runner.
- **Jobs reserved by someone else:** Any spender key can reserve a job's ID first or settle it at
  any quantity, so the App reads what the ledger holds instead of assuming the job is covered. A
  reservation counts toward the job (`counted_minutes`) only if it is in the connection's app and
  environment, holds only the job's meter, and has the job's repository, workflow, job, actor,
  event, and branch labels. Otherwise other budgets count it. Minutes a counting reservation leaves
  out go under the App's own ID, `github-actions:{job_id}:{hash}`, where the hash covers the job ID
  and the connection key's stored hash. No other key can predict that ID, so none can take it
  first, and it stays the same across retries.
- **Branches the action sees differently (`same_branch`):** The action labels a job with
  `GITHUB_HEAD_REF` or else `GITHUB_REF_NAME`, and the App with the webhook's `head_branch`. They
  differ for two kinds of event, so only for those does a reservation with another branch label
  still count toward the job:
  - `pull_request_review` and `pull_request_review_comment` jobs run on the pull request's merge
    ref (`12/merge`), or on its base branch once it is merged. The webhook doesn't carry the base
    branch, so the App accepts the repository's default branch, which it does carry. A review of a
    pull request already merged into any other branch is counted by both, because telling its base
    branch would take permission to read pull requests.
  - `deployment` and `deployment_status` jobs have no ref when the deployment was created from a
    commit SHA, so the action sends no branch.
- **Connecting an installation (`crates/server/src/github_app.rs`):** Requires both `keys`
  capability in Tidegate and a linked GitHub account verified live via GitHub's API to be an active
  `admin` owner of the target GitHub org (or the user account itself). This prevents someone with
  read-only repo access from hijacking a GitHub org's CI cancellation. An active member who isn't an
  owner gets `NotGitHubOwner` with the account's name. Anyone else gets the same
  `InstallationNotFound` that a nonexistent installation returns, so the answer doesn't tell them
  that the installation exists. Everyone gets it, owners included, while the installation is
  suspended: GitHub issues no token for it, so the App can't check who owns an organization, and a
  suspended installation on a person's own account would deliver nothing anyway. So does everyone
  for an installation on a GitHub enterprise, which has no jobs of its own. Each installation
  connects to at most one Tidegate organization; an organization can connect multiple installations.
- **Dedicated API key & settings:** Connecting creates a dedicated `spender` API key (storing only
  the hash of discarded random bytes) bound to the chosen app and environment in the same
  transaction as `github_installations` (with history). The worker reserves and settles as that key
  (`Caller::Key`), keeping the ledger unaware of GitHub. A cascading foreign key links the
  installation to the key: revoking the key disconnects the installation, and disconnecting revokes
  the key. Admins (`define` capability) configure per-connection settings: default duration estimate
  (10 minutes by default), whether to meter standard runners in public repositories (off by
  default), and custom runner-label-to-meter mappings.
- **Meter selection (`runner_meter` in `crates/domain/src/github_app.rs`):** Evaluated in order:
  1. First runner label matching an admin-configured custom mapping.
  2. `self-hosted` runners are skipped unless explicitly mapped above.
  3. Exact standard GitHub runner labels (`ubuntu-latest`, `ubuntu-24.04-arm`, `windows-2025`,
     `macos-15-xlarge`, etc.) map to their SKU meter (skipped in public repos unless enabled).
     Labels compare without regard to case here and above, as GitHub compares them.
  4. All other labels (such as custom-named larger runners, whose sizes aren't in webhooks) are
     skipped as unpriced and surfaced on **Settings > GitHub** with 7-day job counts for mapping.
     Larger runners are billed in public repos and always counted once mapped. A job that targets a
     runner group without a label is skipped the same way but has no label to list or map.
- **Duration estimates (`estimate` in `crates/domain/src/github_app.rs`):** Each job (identified by
  repo, workflow, and job name including matrix values) reserves the 90th percentile (nearest rank,
  second longest) of its last 10 finished runs stored in `github_durations` (updated on every
  completion regardless of whether the App or Action reserved it; rows idle for 90 days are purged).
  Unseen jobs use the connection's default estimate. This avoids reading workflow files or using
  GitHub's 360-minute default `timeout-minutes`. Settlements reconcile exact minutes afterward.
- **Webhook ingestion (`POST /github/webhook`):** Verifies `X-Hub-Signature-256` in constant time
  (`401` on mismatch), merges facts idempotently into `github_jobs` and `github_runs` in one short
  transaction (incrementing row version on change), and returns `202` immediately without calling
  GitHub (staying well inside GitHub's 10-second webhook timeout). Unknown installations and other
  events are ignored; `installation` `deleted` marks the connection uninstalled. A job's name is
  whatever its workflow says, so text that Postgres or Rust can't hold (null characters, unpaired
  surrogates) is replaced with U+FFFD and names are cut to 256 characters rather than refusing the
  delivery.
- **Background worker (`crates/server/src/github_app.rs`, `next_step` in
  `crates/domain/src/github_app.rs`):** Runs every 2 seconds on every replica (plus immediate wake
  on local webhook receipt), claiming one due job via `FOR UPDATE SKIP LOCKED` (1-minute lease,
  version-guarded writes) and advancing one state step. A step can also be due at a later time:
  - **Plan:** Resolves meter, estimate (or actual minutes if already completed), and labels
    (fetching missing run metadata from GitHub if `workflow_run` hasn't arrived yet), persisting the
    planned request before reserving so retries are idempotent. Skips unbillable/unmapped jobs. If
    GitHub no longer has a completed job's run, plans it without the run's labels.
  - **Reserve:** Reserves using the connection's key. On a conflict, marks the job covered if the
    existing reservation counts at least the planned minutes; otherwise reserves the difference
    under the App's own ID, so budgets decide on the job's whole estimate. Denials schedule
    cancellation; missing/unpriced meters skip with reason. A job that completed before this step
    goes straight to Count, since no budget can stop it.
  - **Cancel:** Cancels the workflow run via `POST .../actions/runs/{run}/cancel` (plain cancel so
    `if: always()` cleanup steps still run). GitHub returns `409` for a run it can't cancel as it
    stands, usually one that is already over, so a `409` ends this step and leaves a job that is
    still going to the forced cancellation. Because GitHub only cancels whole runs, a job that
    starts before cancellation lands may still incur its first minute.
  - **Force-cancel:** If the denied job hasn't completed 5 minutes after the Cancel step ended,
    cancels the run via `POST .../actions/runs/{run}/force-cancel`, until GitHub accepts it once. A
    `409` here is a failed attempt like any other, because the job hasn't completed as far as
    Tidegate knows and no later step would stop it. A plain cancel re-evaluates `if` for running
    jobs and leaves the ones that evaluate to true running; a forced one ignores `if`. Five minutes
    is what GitHub itself allows cancelled work to clean up.
  - **Count:** Counts every metered job's actual billable minutes once it completes, whether it was
    granted, denied, or covered. Settles the reservation that counts toward the job if it is
    unsettled, and puts any minutes it leaves out under the App's own ID, by settling that
    reservation or by `Tenant::record_spent`, which charges budgets past their limits.

  Failed steps retry with exponential backoff from 5 seconds to 5 minutes, giving up after 80
  attempts (about 6 hours, the longest a hosted job runs) with the error recorded on the row
  (`docs/operating.md`). A job's completion starts its attempts over. **Settings > GitHub** counts a
  job as failed from its 10th failed attempt.

- **Retention, access & disabled mode:** Completed job/run rows with no pending work are pruned
  after 7 days. Org purges delete all GitHub tables; person erasure touches none. `audit` reads
  connections, `keys` connects/disconnects, `define` updates settings; none are exposed on MCP
  (connecting requires a user's GitHub account). When disabled, `GET /features` reports
  `githubApp: null`, connecting returns `409 GitHubAppOff`, webhooks return `404`, and no worker
  runs. Missed webhook deliveries can be redelivered safely from GitHub App settings.

## Checks

Internal pull requests are verified locally before merge rather than in GitHub Actions CI. Running
`pnpm signoff` (`tools/signoff.sh`) executes every gate on the checked-out commit: formatting,
clippy, offline sqlx build, Rust tests (`cargo nextest`), `pnpm check` (TypeScript lint, typecheck,
unit tests, contract suite, web build), and the Docker image smoke test. If all pass, it posts the
required `signoff` commit status via [gh-signoff](https://github.com/basecamp/gh-signoff). The
script refuses dirty worktrees or unpushed commits so the status always corresponds to the exact
tested SHA, and marks the commit failed on any gate error.

Local sign-off exists for speed: 2-core private GitHub Actions runners took 6–8 minutes from cold
caches, whereas developer machines with warm caches, local Postgres (`eph`), and Docker run the full
suite in 2–3 minutes.

Trade-offs and mitigations:

- **Status is an attestation, not cryptographic proof:** Never run `gh signoff` directly; always use
  `pnpm signoff`, which sets the status only after the gates it vouches for have passed.
- **Post-merge `main` isn't re-checked here:** The downstream enterprise repository tracks `main`
  and runs this repository's full test suite and smoke test in CI before deploying.
- **Architecture difference (arm64 macOS vs. amd64 Linux):** The server's only OS-specific code is
  Unix signal handling; enterprise CI builds and tests the Linux amd64 container before deploy.
- **External fork PRs:** GitHub Actions CI (`.github/workflows/ci.yml`) runs all gates for fork
  pull requests so maintainers never execute untrusted code locally. After reading the change, a
  maintainer runs `pnpm signoff --pr <number>`, which signs off on the pull request's head only if
  CI's `check` and `image` jobs passed on that exact commit. It refuses a fork's pull request that
  changes `.github/`, because GitHub runs the workflow as the pull request wrote it, so CI's verdict
  can't vouch for a change to CI itself. A maintainer carries that change on a branch of their own.

Rust integration tests isolate each test in its own Postgres database cloned from a pre-migrated
template (`template` in `crates/tests/tests/it/support.rs`), avoiding repeated migration overhead.

## Releases

A release is an annotated `v<major>.<minor>.<patch>` tag on a commit on `main`. Pushing the tag
runs `.github/workflows/release.yml`, which publishes the container image at
`ghcr.io/attunehq/tidegate:<version>` and creates the GitHub release. Self-hosters deploy those
images; [README.md](README.md#release) covers how to cut one.

- **The tag is the only version:** The crate and `package.json` versions stay `0.0.0`. Nothing
  publishes them, and the enterprise edition's `Cargo.lock` records them, so bumping them on each
  release would break every automated follow of the community submodule (which moves the
  submodule without relocking) until someone relocked by hand. The image carries its version and
  commit in its OCI labels and its index's annotations instead. The binary doesn't report its
  version.
- **GitHub's registry (`ghcr.io`):** Public images are free to store and to pull anonymously, the
  package links to this repository, and the workflow publishes with its own `GITHUB_TOKEN`, so no
  cloud credentials or role trust go into a public repository's workflows. Amazon ECR Public would
  need an AWS role assumable from this repository; Google's Container Registry is retired, and
  Artifact Registry would need a Google Cloud project and charges for egress.
- **Gate:** The workflow refuses a tag that isn't a plain version or isn't on `main`. Every
  commit on `main` came through a pull request whose head was signed off ([Checks](#checks)).
  Because the `signoff` requirement isn't strict, a squash commit can combine changes that were
  never checked together, so each architecture's build also runs `tools/smoke-image.sh` against
  the image it pushed, pulled back from the registry, before `publish` tags it.
- **Immutability:** The registry's tags are mutable, so the GitHub release is the record that a
  version is published. `verify` refuses a version that already has a release. A run that failed
  before creating the release may be re-run and replace the tags, since nothing has announced them
  yet. `latest` moves only when the tag is the highest version, so a patch to an older line leaves
  it alone.
- **Native builds per architecture:** `linux/amd64` builds on `ubuntu-24.04` and `linux/arm64` on
  `ubuntu-24.04-arm`. Emulating arm64 under QEMU would multiply the Rust build's time, and
  cross-compiling would need a cross C toolchain for `aws-lc-rs`. Each build pushes by digest
  alone, then `publish` joins the digests into one multi-platform tag.
- **Provenance:** `actions/attest-build-provenance` signs a provenance attestation for the
  multi-platform image and pushes it to the registry, so anyone can check with
  `gh attestation verify` that an image came from this workflow and tag. buildx's own provenance is
  off, since it would list as an extra `unknown/unknown` platform.

## Codemap

The server is a Rust Cargo workspace in `crates/`; the web app is TypeScript and React in `web/`
built over the shared API contract in `src/`.

- **Workspace root:** `Cargo.toml` (workspace crates, dependencies, strict lints), `clippy.toml`
  (disallowed ambient-authority methods and `snafu::Whatever`), `rust-toolchain.toml` (pinned Rust
  version matching the Docker base image).
- **`crates/domain/` (`tidegate-domain`):** Pure domain logic with zero I/O.
  - `ids.rs`, `num.rs`, `maps.rs`, `value.rs`: validated boundary types (IDs, bounded integers,
    labels, quantities).
  - `model/`: API request and response types with `utoipa::ToSchema` derives.
  - `errors.rs`: per-operation typed error enums mapping to the JSON error envelope.
  - `rules/`: ledger and notification math (windows, prices/tiers/costs, splits, spend reports, UTC
    calendars, history pagination, `alerts.rs`, `invitations.rs`, `slack.rs`, `prose.rs`).
  - `access.rs`: caller identity, capability authorization, sealed `Grant<C>` proof, `CapabilitySet`,
    and `vouch`.
  - `credentials.rs`: token prefixes, SHA-256 hashing, PKCE.
  - `defaults.rs`: append-only default meter revisions and deployment list prices.
  - `oauth.rs`, `sign_in.rs`, `google.rs`, `github.rs`, `policy.rs`: auth flows and `SignInPolicy`.
  - `slack.rs`, `github_app.rs`: pure Slack OAuth/webhook and GitHub App rules.
  - `ending.rs`: tombstone and erasure placeholder rules.
  - `config.rs`, `load.rs`, `site.rs`, `paths.rs`: config parsing, load-gate math, origin handling,
    and reserved route/guide redirect rules.
- **`crates/store/` (`tidegate-store`):** Postgres persistence via sqlx (`.sqlx/` holds offline
  checked query metadata; refresh with `cargo sqlx prepare --workspace -- --all-targets`).
  - `clock.rs`, `pool.rs`: `Clock` capability, pool timeouts, `lost_connection` classifier.
  - `migrations.rs`, `defaults.rs`: custom `Migrations` runner and deploy-time default meter/list
    price sync.
  - `tenants.rs`, `cache.rs`, `admission.rs`, `extension.rs`: tenant call runner and connection reuse
    shelf, per-replica verified cache, `Admission` policy, deployment extension hooks.
  - `ledger/`: tenant ledger operations (`reserve.rs`, `budgets.rs`, `spend.rs`, `reconcile.rs`,
    `purge.rs`, `alerts.rs`, `invitations.rs`, `slack.rs`, `github.rs`, `rows.rs`).
  - `outbox.rs`, `slack.rs`, `retention.rs`, `clearing.rs`, `ending.rs`, `github_app.rs`: background
    outboxes, retention purge, deletion of expired sign-in and agent rows, org purge/person erasure,
    and GitHub webhook/worker persistence.
  - `accounts.rs`, `organizations.rs`: global users, identities, sessions, OAuth clients/grants,
    org creation, and cross-org queries.
- **`crates/server/` (`tidegate-server`):** Axum HTTP server and `tidegate` CLI binary.
  - `lib.rs`, `cli.rs`, `main.rs`, `deployment.rs`, `config.rs`, `shutdown.rs`: `AppState`, router,
    CLI subcommands, `Deployment` trait, config loading, graceful shutdown.
  - `http/`, `api/`, `mcp/`: auth/decoding extractors, error responses, REST handlers, MCP server.
  - `oauth.rs`, `sign_in.rs`, `google.rs`, `github.rs`: OAuth 2.1 authorization server and identity
    provider handlers.
  - `load.rs`, `load/`, `outside.rs`, `connection.rs`: load gate, the tokens it knows, the bodies
    it reads, the registrations it counts, and the answers it sends, calls to other services, and
    how much is read from or written to a connection at a time.
  - `mail.rs`, `slack.rs`, `github_app.rs`, `retention.rs`, `clearing.rs`: background
    workers/webhooks.
  - `web.rs`, `system.rs`, `log.rs`, `printable.rs`, `assets/`: SPA static serving,
    guide/community redirects, `/health`, `/ready`, `/openapi.json`, JSON logger, escaping for
    terminal output, committed OpenAPI spec.
- **`crates/tests/` (`tidegate-tests`):** Consolidated Rust test suite (`tests/it/` for `domain_*`,
  `store_*`, `server_*`; `tests/compile_fail/` for `Grant<C>` proof checks; `tests/data/` for test
  vectors and schema snapshots). Library crates set `test = false` so production and test builds
  compile identically.
- **`crates/bench/` (`tidegate-bench`):** Unshipped benchmarking and sample-data generator
  (`seed.rs`, `load.rs`, `measure.rs`, `sample.rs`), driven by `tools/bench.sh` and `tools/bench/`
  (results in [docs/benchmarks.md](docs/benchmarks.md)).
- **`src/`:** Shared TypeScript API contract and pure client rules: `model.ts`, `api.ts`,
  `windows.ts`, `prices.ts`, `calendar.ts`, `alerts.ts`, `guide.ts`, `guide.test.ts`, and
  `contract.test.ts`.
- **`index.html` and `web/`:** React SPA (`web/router.tsx`, lazy-loaded pages in `web/app/`,
  shared components in `web/components/` and `web/components/ui/`, extension points in
  `web/lib/extensions.ts` and `web/extensions.tsx`, API client and error mapping in `web/lib/api.ts`
  and `web/lib/client.ts`, state/formatting/form modules in `web/lib/`, theme in `web/globals.css`,
  root favicon assets in `web/public/`).
- **Build, infra & tooling:** `vite.config.ts` (SPA build + pre-compression + dev proxy),
  `Dockerfile` (distroless Debian, unprivileged user, RDS CA bundle), `compose.yaml`,
  `tools/smoke-image.sh`, `.eph` (local Postgres, Mailpit, Rust server, `tools/seed-development.ts`,
  `tools/dev-identity.ts`, Vite), `docs/user-guide/` + `.github/workflows/publish-guide.yml`,
  `tools/signoff.sh` + `.github/workflows/ci.yml`, `.github/workflows/release.yml`
  ([Releases](#releases)), `tools/check-suppressions.ts`, and
  `e2e/app.test.ts` (Playwright browser E2E suite run via `pnpm e2e`).

## Invariants

- **Fine-grained lock discipline:** No request takes a tenant-wide lock, `LOCK TABLE`, advisory
  locks, or `SERIALIZABLE` transactions. Locks on non-updated rows are restricted to: user
  membership share locks during writes, dual-row locks in person ID order during membership updates,
  prior-value reads for budget limit/status updates, reconciliation claims, purge share locks on
  referenced budgets, and the `tenants` row (`FOR KEY SHARE` on reservation writes, `FOR UPDATE`
  last on budget creation). Multi-row locks always follow one global order: prices, then budget
  meters, then budgets (each by ID); reservations lock `tenants` first, and budget creation locks
  `tenants` last after acquiring no reservation-contended rows.
- **Atomic reservations:** Reservation writes commit all budget charges or none, enforced by
  `abort_unless` in auto-commit mode and explicit rollback in fallback transaction mode. No partial
  charge can commit.
- **Limits hold for every caller:** Reservations never take a budget past its limit. Spend passes a
  limit only through a settlement, a price change, a lowered limit, or `Ledger::record_spent`, which
  only the GitHub App's worker calls and which no request can reach.
- **Every completed GitHub job counted once:** A metered job whose completion Tidegate receives has
  its billable minutes counted once in the connection's app and environment, whatever its outcome
  and whoever reserved or settled it (more only if another key settled its reservation higher, which
  is final like any settlement). Reservations that don't count toward the job
  (`counted_minutes`) are separate spend. Every step is idempotent by reservation ID.
- **The GitHub App's own reservation IDs stay inside the server:** No API response, web page, MCP
  tool, history entry, or alert shows an ID from `own_reservation_id` to another caller's key or to
  a member. Only an operator reading the database sees one. The worker takes a settled reservation
  under such an ID as its own earlier work, and any spender key can settle a reservation whose ID it
  knows, so a feature that lists reservations must leave these IDs out.
- **No missed reservations on new budgets:** Every reservation either commits before a new budget's
  `FOR UPDATE` fence (and is backfilled by the budget's creation pass) or observes the updated
  `last_change` after the fence and re-plans with the new budget. Reservations and settlements
  re-verify API keys with a share lock inside the write statement so revocation waits for in-flight
  writes. Call timestamps are sampled after acquiring a DB connection so pool wait time never skews
  window assignment.
- **Compile-time capability proofs:** Every ledger method requires a `Grant<C>` for its exact
  capability (`Read`, `Spend`, `Define`, `Audit`, `Keys`, `Members`, `Leave`), constructible only by
  `authorize` in `crates/domain/src/access.rs` with a sealed capability trait (verified by
  `crates/tests/tests/compile_fail`). Only deployment Rust code can call `Tenant::vouched`.
  `Delegable` excludes `Spend`, `Members`, and `Leave`, so stand-ins and vouched actors can never
  spend, manage members, or leave.
- **Budget lifecycle:** Budgets are never deleted standalone, only via `Ledger::remove_budgets`
  (cascaded from meter/app deletion) or `Ledger::purge_budgets_batch` (org purge). Standalone
  budgets are frozen or archived (`Ledger::set_budget_status`, no-op if unchanged). Archived budgets
  are skipped during reservation; frozen budgets deny after pricing so denials report accurate
  spend.
- **Safe spend deletion:** Spend is deleted only by retention purges, org purges, or cascading
  budget deletion. Purges advance `keptSince` monotonically before deleting, never delete rows in
  any budget's current window (archived included) or in the current/previous UTC month, update spend
  rows in lockstep with deleted charges, and delete spend rows only when empty in ended windows.
- **Protected historical references:** Meters with any reservation line cannot be deleted
  (`Ledger::remove_meter` + FK). Apps with any API key or reservation cannot be deleted
  (`Ledger::remove_app` + FKs). Reservation app and environment come solely from the API key's
  `Grant`.
- **Append-only, backward-decodable history:** Configuration changes append to `changes` in the same
  transaction using `tenants.last_change` for gapless commit order. Only person erasure (redacting
  PII) and org purge (deleting all rows while preserving `last_change`) modify existing history.
  Decoders remain backward-compatible with all historical row formats (`RecordedBudget`, missing
  app/environment/unit/actor fields, `Actor::Deployment`). All names/emails in history live in
  known structured fields (`DeploymentEntry::new` enforces exact `{subject}` placement and object
  details) so erasure reliably redacts them.
- **Exactly-once alert firings and safe delivery:** `alert_firings` primary key `(budget, window,
  split, limit)` guarantees at-most-once firing per limit per window across replicas without leader
  election, re-checking active status, limit, and alert config inside the insert. Alert emails go
  only to signed-in members or confirmed alert addresses; unconfirmed addresses receive only
  rate-limited confirmation/invitation emails from admins. Email and Slack outboxes guarantee
  at-least-once delivery without logging recipients, bodies, or webhooks; Slack posts target only
  `https://hooks.slack.com/` with redirects disabled and skip broken channels. An access change's
  Slack posts are queued in the transaction that records it, through `Ledger::write_history`, so
  every committed access change is posted once to each channel that gets them, and a refused one
  is never posted.
- **Secret and credential hygiene:** API key secrets are hashed before reaching the store
  (`KeyHash`); no token is ever stored in plaintext (only SHA-256), and distinct prefixes prevent
  cross-type confusion. No endpoint or log returns secrets or hashes.
- **Live membership and identity uniqueness:** Roles and stand-in permissions are evaluated live on
  every call (with share locks on writes). Sessions and agent tokens carry no cached roles. Each
  `(provider, subject)` maps to at most one person and each `(person, provider)` has at most one
  account (`person_identities`). Email matching is restricted to Google accounts that prove their
  email (`ProviderAccount::proves_email`) and to unlinked users; GitHub is never matched by arbitrary email. Agent codes are single-use (`DELETE`
  on redeem), cascade on membership removal, and user disconnect queries scope by person ID.
- **Organization and erasure integrity:** Organization creation and first-admin membership share one
  caller transaction. The community binary enforces single-org via `TenantId::default_organization`
  and `ON CONFLICT DO NOTHING` (`AccountsError::OrganizationExists`). Every live organization keeps
  at least one admin (`tenants.admins > 0`, decremented to zero only during org purge when
  `purged_at` is set). `tenants` and `people` rows are never deleted; tombstones preserve history
  references. Person erasure locks `people` first and rejects active members, while membership,
  session, and linking queries re-check non-erased status under row lock.
- **Exact spend arithmetic and rounding:** Every `spend` row equals the sum of its `charges.amount`
  rows. Charge amounts equal actual (if settled) or estimated quantities for unit budgets, or
  reservation-time price rounded up to micro-dollars (`charged` in
  `crates/domain/src/rules/prices.rs`) at the tier step reached. Tier step calculation stays
  identical across `Price::step_for`, settlement SQL, and `price_step` SQL (verified by
  `store_tiers` and `store_operating` against `docs/operating.md` queries). Spend reports and the
  operating guide's queries read steps through `price_step`, never a fourth implementation. Dollar budgets require
  current prices on all meters, skip pre-first-price lines, and protect earliest tenant prices via
  `budget_meters.price_from` FK (and `migrate` protects list prices). Postgres performs spend math
  in 64-bit integers (failing on `2^63` overflow); API responses cap totals at `2^53 - 1` for
  JavaScript safety. Unit budget dollar displays and spend reports round half-up per price interval
  (`periods`), whereas dollar budgets round each line up so running totals never undercount.
- **Boundary validation, strict errors & route separation:** Value rules live in domain types
  (`crates/domain/src/`) mirrored in `src/model.ts`. Every endpoint returns only its declared error
  tags via exhaustive matching on `ApiError<E>` (`crates/server/src/http/error.rs`), and
  `server_openapi` keeps `openapi.json` exact. `src/` contains zero server code. Every DB-backed
  route passes through the load gate (`server_load` checks the route table). Server routes and
  SPA pages never collide (`ServerPath::of_route`).
- **Load fairness:** Only a token that the database has accepted on this replica gets its own slots,
  and callers identified by IP together never take more than half of any shared limit. No handler
  holds a slot, connection, or transaction while it waits on another service; `Outside` is the only
  way to make such a call. Request bodies are bounded in size, time, and total memory before any
  work is done for them, and a full memory never refuses a small body such as a reservation's. A
  spend report is bounded in size as it is read from Postgres, and a budget's state holds a bounded
  number of splits however many it has. Responses over 64 KiB, and all of them over HTTP/2, share a
  fixed amount of memory while they wait to be read. When it is full, responses whose client has
  stopped taking them go first.
- **Bounded registration:** Anyone may register an agent, so registrations are bounded in size,
  rate, and number, and each member's grants and codes in number. The task that deletes
  registrations never deletes one that has a code or a grant, and deletes one that has had neither
  for a day once another agent registers, or sooner past 10,000 unused ones. No request deletes
  expired rows or waits for that task.
- **Linting gates:** Rust denies warnings, `unsafe`, `unwrap`, `expect`, panics, `todo!`, wildcard
  enum matches, ignored results, `#[allow]` (requiring `#[expect(..., reason = "...")]`),
  `snafu::Whatever`, and ambient clock/env/HTTP/SMTP calls (`clippy.toml`). TypeScript denies
  `any`, type assertions other than `as const`, non-null `!`, floating promises, and unexplained
  suppression comments (`tools/check-suppressions.ts`).

## Deliberate absences

- **No proxying:** Tidegate never holds vendor API keys or inspects vendor payloads.
- **Google and GitHub sign-in only (no passwords, magic links, or third-party auth vendors):**
  Built-in Google OIDC and GitHub OAuth take a few hundred lines and one table, avoiding external
  auth vendors (like Clerk), extra DNS setup, and per-environment vendor secrets. Additional
  providers can be added as `SignInProvider` variants when needed.
- **No magic links in invitation emails or one-click unsubscribes:** Invitation emails link only to
  the origin (preventing forwarded emails from granting org access) and enforce daily caps to
  prevent spam. Unsubscribing requires signing in so forwarded alert emails can't alter someone
  else's settings.
- **No HTML emails or vendor email APIs:** Plain-text emails over standard SMTP (including Amazon
  SES) render consistently everywhere without tracking pixels and require only four config
  variables.
- **No Tidegate JWTs:** Opaque hashed tokens avoid signing key management and allow instant
  revocation via row deletion on an indexed lookup that already touches Postgres. The only JWT
  Tidegate creates is the short-lived RS256 token required by GitHub's App API.
- **No automatic sweep for missed GitHub webhooks or workflow file reads:** Missed deliveries only
  occur during extended downtime and can be redelivered from GitHub App settings. Until a missed
  completion is redelivered, a granted job stays at its estimate and a denied job's minutes are
  uncounted (its run is still force-cancelled, which needs no delivery). Estimating job
  duration from recent runs avoids requiring repository `contents` permission or parsing workflow
  YAML expressions.
- **No OAuth scopes for MCP:** Agents inherit their user's exact role in one organization; narrower
  permissions use narrower user roles.
- **No cross-replica shared state or distributed rate limiting:** Replicas hold only their local DB
  pool and in-memory load gate, with no Redis, leader election, or sticky sessions. Concurrency
  limits track actual pool saturation without adding per-request coordination round trips. The one
  rate limit, on client registration, is also counted per replica, so a deployment accepts that rate
  times its number of replicas. The limit of 10,000 unused registrations applies to the whole
  database, so it doesn't depend on the number of replicas.
- **No internal server-side DB retries:** Lost connections return `503` so the caller decides
  whether retrying is safe (avoiding double execution on ambiguous commits).
- **No cross-tenant transactions or tenant-wide locks:** See [Concurrency](#concurrency).
- **No HTTP header-read timeout:** Front-end load balancers (such as AWS ALB) hold a request until
  its headers are complete, and hyper's header timeout also closes idle keep-alive connections,
  which races with ALB's idle timeout and causes `502`s. Load balancers forward a body as it
  arrives, so bodies do have a deadline, which the load gate enforces (see [Load](#load)).
- **No dependency-injection framework:** Four capabilities wired in `AppState` don't justify DI
  machinery like `aerosol`.
- **No sqlx migration runner:** Tidegate's custom runner preserves `schema_migrations` compatibility
  with the pre-Rust database and supports deployment extension migration sequences.
- **No legacy Effect/JS quirks:** Standardized during the Rust port (see
  [Two descriptions of one API](#two-descriptions-of-one-api)).
- **Minimal SQL triggers and CHECK constraints:** Domain types enforce value validation; tables
  enforce structural integrity. The only `CHECK` constraint is `budgets.status` (kept verbatim from
  migration 4), and the only trigger is `budgets_named_by_id` (for migration 19 rolling
  compatibility).
- **No HTTP/UI endpoints for org purge, person erasure, or retention settings:** Irreversible
  destructive operations stay CLI/deployment-policy only. Purged reservations leave no tombstones or
  archives (clients retry within minutes, not months, and keeping tombstones would defeat data
  retention).
- **No paging or partial results for large spend reports:** A report over the size limit is refused
  whole. Cutting it short would give totals that look complete and aren't, and a report that large
  is almost always grouped by something unique to each reservation. A shorter range or a filter
  gives a caller the same rows in parts.
- **No pre-aggregated spend rollups:** Indexed raw reservation scans with binary search over price
  intervals are fast at current scale; hourly rollups can be added transparently later if needed.
- **Max two grouping facets and no drill-down breadcrumbs on the Spend page:** More than two facets
  fragment the 5-color chart into noise (API/MCP allow arbitrary facets); URL filters and browser
  Back already encode drill-down state without duplicating it in a breadcrumb.
- **No request log sampling:** Excluding health probes, daily log volume is low and logs are the
  only record of pre-ledger refusals; sampling `200` reserve/settle logs can be added later if
  volume warrants it.
