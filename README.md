# tidegate

Tidegate tracks and caps what your services spend on usage-priced third-party APIs. Before calling
a paid API, a service reserves the estimated cost against its budgets. The service makes the
vendor call directly and can later settle the reservation with the actual cost. Tidegate enforces
budgets and reports spend, but it is not a proxy: it never sees your vendor requests and only
tracks calls that services report to it.

See [DESIGN.md](DESIGN.md) for the data model and architecture. The user guide lives in
[docs/user-guide](docs/user-guide/_index.md) and is published at
<https://attune.inc/tidegate/docs>. For self-hosting instructions see [Self-host](#self-host), for
troubleshooting see [docs/operating.md](docs/operating.md), and for performance and load limits
see [Performance](docs/user-guide/performance.md) (the full report is in
[docs/benchmarks.md](docs/benchmarks.md)). Ask questions in
[Discussions](https://tidegate.attune.inc/community) and file bugs in issues; see
[SUPPORT.md](SUPPORT.md) for more.

## Develop

Development requires Node 26, pnpm (version pinned by `packageManager` in `package.json`), Rust
(via `rustup`, which picks up `rust-toolchain.toml`), `cargo-nextest`, Docker, and
[eph](https://attunehq.github.io/doteph/). Signing off on a change also requires `gh` with the
[gh-signoff](https://github.com/basecamp/gh-signoff) extension
(`gh extension install basecamp/gh-signoff`). No secrets are needed for local development.

The server is Rust in `crates/`, and the web app is TypeScript and React in `web/`. Both build on
the shared API contract and schemas in `src/`, which the contract test suite verifies against the
compiled server binary.

```sh
pnpm install
pnpm dev          # start Postgres, the server, and the web app on worktree-specific ports (`eph status`)
pnpm signoff      # run all checks below and sign off on the current commit (required to merge to main)
pnpm signoff --pr <n>   # sign off on a fork's pull request once CI passed on its head (never run here)
pnpm check        # TypeScript gates: formatting, lint, typecheck, unit tests, contract suite, and web build
pnpm contract     # run the contract suite using the web app's client against the built Rust binary
pnpm e2e          # run browser E2E tests against the server binary using the local Google stub
pnpm fmt          # format code and docs
docker compose up --build   # build and run the production container image with Postgres

# Rust checks (also run by `pnpm signoff`). Rust tests need DATABASE_URL (`eval "$(eph env)"`).
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
SQLX_OFFLINE=true cargo build --workspace --all-targets   # compile against committed `.sqlx` metadata (matches signoff & Docker)
cargo sqlx prepare --workspace -- --all-targets           # refresh `.sqlx` after changing a SQL query
UPDATE_OPENAPI=1 cargo nextest run -E 'test(the_committed_document)'   # refresh the committed OpenAPI spec after API type changes
```

API changes require updating both the Rust types in `crates/domain/src/model/` and the TypeScript
contract in `src/api.ts` and `src/model.ts`; the contract suite fails if they drift. See
[DESIGN.md](DESIGN.md#two-descriptions-of-one-api) for why both exist.

`pnpm dev` uses eph (`.eph`) to launch five services with isolated ports and a dedicated database
per worktree, preventing collisions across worktrees or other projects:

- `postgres`: local Postgres database.
- `tidegate`: the Rust server (`cargo run`), which migrates the database and seeds a development
  organization (`tools/seed-development.ts`) with 30 days of sample apps, meters, keys, budgets,
  and spend (`crates/bench/src/sample.rs`). Subsequent restarts top up spend since the last run so
  the UI always has fresh data while preserving your local changes.
- `identity`: a local stub for Google and GitHub sign-in (`tools/dev-identity.ts`). Choose between
  the seeded admin (`admin@example.test`), member (`member@example.test`), or any other email
  (which Tidegate rejects unless added to an organization).
- `mailpit`: [Mailpit](https://mailpit.axllent.org), which captures all outbound email (budget
  alerts and alert address confirmations) at `MAILPIT_URL` (`eval "$(eph env)"`) so nothing goes
  to real inboxes.
- `web`: Vite dev server for the web app with hot reload, proxying backend routes (API, sign-in,
  OAuth, MCP) to `tidegate` (`vite.config.ts`).

Open the app at the `web` port shown by `eph status`. The server treats Vite's origin as its own
so cookies, sign-in redirects, and OAuth metadata work seamlessly. The Rust server does not
auto-reload: after editing Rust code, run `eph down tidegate && eph up tidegate` to rebuild and
restart it on the same port (Vite returns 502 briefly while it compiles). Use `eph logs <service>`
to inspect logs, `eph down` to stop everything, and `eph clean` to wipe the database too. Tests
use the same Postgres instance (creating a fresh database per run) or whatever `DATABASE_URL` points
to.

`docker compose up --build` builds the container image and runs the full stack from `compose.yaml`:
Postgres, `migrate`, the server on `http://localhost:8080`, and Mailpit on `http://localhost:8025`
(override with `MAILPIT_PORT`). Signing in under Docker Compose requires a real Google OAuth client
(`GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`); everything else works without one. GitHub sign-in
stays disabled unless `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` point to a GitHub OAuth App
with callback URL `http://localhost:8080/auth/github/callback`. (By contrast, `eph up` uses the
local identity stub with no OAuth credentials.) Stop the stack with `docker compose down`, adding
`--volumes` to remove the database. `tools/smoke-image.sh` runs and verifies this stack as part of
`pnpm signoff`.

Agents learn eph usage from the `using-eph` skill in `.agents/skills` (symlinked into
`.claude/skills`). After upgrading eph, run `eph skills install --dir .agents/skills` to refresh
it and `eph skills check` to verify it's up to date.

`pnpm e2e` requires Playwright's Chromium binary: `pnpm exec playwright-core install chromium`.

## Release

A release is a version tag on a commit on `main`. Versions follow semantic versioning: the tag is
`v<major>.<minor>.<patch>`, and the image tag is the same version without the `v`. To cut one, tag
the commit with an annotated tag and push the tag:

```sh
git fetch origin
git tag --annotate v0.2.0 origin/main --message v0.2.0
git push origin v0.2.0
```

The `Release` workflow (`.github/workflows/release.yml`) refuses a tag that isn't on `main` or a
version that is already released. It builds the image on each architecture, runs
`tools/smoke-image.sh` against the pushed image, tags it, attests its provenance, and creates the
GitHub release with generated notes. A version is published once its GitHub release exists. Never
move or re-push a released tag; release the next patch instead. See
[DESIGN.md](DESIGN.md#releases) for the rationale.

## Self-host

Tidegate runs as a single stateless container image (scaled to any number of replicas) backed by
Postgres (see [DESIGN.md](DESIGN.md#server)). Attune hosts it at `https://tidegate.attune.inc`.
To run your own deployment:

1. **Pick a release.** Each [release](https://github.com/attunehq/tidegate/releases) publishes a
   container image for `linux/amd64` and `linux/arm64` at `ghcr.io/attunehq/tidegate:<version>`
   (such as `ghcr.io/attunehq/tidegate:0.1.0`); deploy it by that tag or by the digest its release
   notes list. To run an unreleased commit, build it with `docker build .` and push it to your own
   registry. See [docs/deploy.md](docs/deploy.md#image).
2. **Provision Postgres 15+**: one database owned by one role, connected over TLS. Postgres holds
   all of Tidegate's state, so enable point-in-time recovery backups.
3. **Configure the environment**: set `DATABASE_URL`, `PUBLIC_ORIGIN`, and Google OAuth
   credentials, plus optional GitHub OAuth, Slack, GitHub App, and SMTP settings for budget alerts.
   See [docs/deploy.md](docs/deploy.md) for every environment variable, health check, shutdown
   behavior, and database requirement.
4. **Run `migrate`** as a job or pre-deploy step before starting new replicas. `serve` (the default
   entrypoint command) refuses to start if the schema is older than expected.
5. **Create the organization** with `create-organization "<name>" <admin email>`, which prints its
   ID (`org_default`). A self-hosted Tidegate holds one organization (your company, using apps to
   separate individual services). That admin signs in with Google using that email, which must be a
   Gmail address or a Google Workspace account, and invites everyone else from **Settings >
   People**.

To try the container stack locally with Postgres and migrations, run `docker compose up --build`
(see [Develop](#develop)).

Users sign in with Google via Tidegate's OpenID Connect client (`crates/server/src/google.rs`),
using your deployment's Google OAuth client with redirect URI `<PUBLIC_ORIGIN>/auth/callback`. The
OAuth consent screen controls which Google accounts can attempt sign-in; Tidegate itself only
admits people added to an organization by email, using a Gmail or Google Workspace account for that
address. Once signed in, users can optionally link a GitHub
account under **Settings > Your account** to sign in with GitHub via your deployment's GitHub OAuth
App (callback URL `<PUBLIC_ORIGIN>/auth/github/callback`, no OAuth scopes required). Leaving
`GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` unset disables GitHub sign-in and hides the button.
GitHub never creates users or matches them by email: only previously linked (or username-invited)
accounts can sign in with it.

Services authenticate using API keys created by organization admins in Tidegate (see
[DESIGN.md](DESIGN.md#trust)).

Agents connect to Tidegate's MCP server at `/mcp`, authenticating via OAuth against Tidegate itself
and choosing an organization on the consent screen. To connect Claude Code to Attune's hosted
instance:

```sh
claude mcp add --transport http tidegate https://tidegate.attune.inc/mcp
```

Then run `/mcp` to sign in. The server speaks MCP `2026-07-28` only, so clients must support that
version. The web app's user menu links directly to the setup guide in
[Connecting an agent](https://attune.inc/tidegate/docs/agents); see
[DESIGN.md](DESIGN.md#agents) for the underlying auth flow.

If something goes wrong in production or callers are being refused, start with
[docs/operating.md](docs/operating.md) for symptom triage, diagnostic SQL queries, and recovery
procedures.
