# Tidegate

Attune's metering and budget service: services reserve the estimated cost of each paid API call
against budgets before making it. Attune hosts it at `https://tidegate.attune.inc`.

The server is written in Rust under `crates/` (a Cargo workspace). The web app is TypeScript and
React under `web/`. `src/` holds neither: it defines the API contract in TypeScript (`api.ts`,
`model.ts`) and shared client rules. The web app generates its typed client from `src/`, and the
contract test suite (`src/contract.test.ts`) verifies the compiled Rust server binary against it.
Any API change must update both sides. The original TypeScript server has been removed;
[DESIGN.md](DESIGN.md) documents what the Rust port preserved, what it standardized, and why.

- [README.md](README.md): local development, verification (`pnpm check` and Cargo gates), and
  self-hosting.
- [DESIGN.md](DESIGN.md): data model, architecture decisions, codemap, and invariants.
- [docs/user-guide](docs/user-guide/_index.md): user guide for people and agents using Tidegate,
  published at <https://attune.inc/tidegate/docs>. Update it in the same change as any behavior
  change; see [DESIGN.md's Guide section](DESIGN.md#guide) for how it publishes.
- [docs/copy.md](docs/copy.md): UI copy guidelines for the web app and server-rendered pages. Read
  it before adding or changing user-facing text.
- [docs/writing.md](docs/writing.md): voice, phrasing, structure, and test-enforced contracts for
  all repository documentation, including `DESIGN.md` and `AGENTS.md`. Read it before touching docs.
- `.agents/skills`: repository skills.

## Checking a change

CI does not run checks on internal pull requests; you run them locally. Commit and push your
changes, then run `pnpm signoff`. It runs every gate against that commit and, if all pass, sets the
`signoff` commit status required to merge into `main`. Re-run it after every push, rebase, or merge
from `main`, since the status applies to a single commit SHA. Never run `gh signoff` manually, as
that would vouch for checks that never ran. A pull request from a fork is checked by CI instead:
read the change, then run `pnpm signoff --pr <number>`, which signs off only once CI passed on its
head. See [DESIGN.md's Checks section](DESIGN.md#checks) for the rationale.

## Cutting a release

A release is an annotated `v<major>.<minor>.<patch>` tag pushed on a commit on `main`; the
`Release` workflow publishes its image to `ghcr.io/attunehq/tidegate` and creates the GitHub
release. Don't bump crate or `package.json` versions: the tag is the version. See
[README.md's Release section](README.md#release) for the steps and
[DESIGN.md's Releases section](DESIGN.md#releases) for the rationale.

## Operating a deployment

When troubleshooting a deployment or investigating refused service calls, start with
[docs/operating.md](docs/operating.md). It maps symptoms to root causes and fixes using `tidegate`
CLI commands, `psql`, and logs. Deployment requirements (container image, environment variables,
migrations, health checks, and Postgres setup) are documented in [docs/deploy.md](docs/deploy.md).
