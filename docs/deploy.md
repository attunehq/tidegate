# Deploying Tidegate

This document covers the operational contract for running Tidegate: the container image, CLI
commands, environment variables, health checks, shutdown behavior, database setup, and resource
sizing. See [DESIGN.md](../DESIGN.md#server) for the architecture behind it.

## Image

- Published for each [release](https://github.com/attunehq/tidegate/releases) at
  `ghcr.io/attunehq/tidegate`, for `linux/amd64` and `linux/arm64`, pulled without signing in:
  - `<version>` (such as `0.1.0`) is that release's image. It is never moved after its release is
    published; a fix ships as a new version.
  - `latest` is the highest released version. Deploy by version or digest instead, so a rollout
    and its `migrate` step run the same build.
  - Each image carries a provenance attestation that it was built by this repository's release
    workflow from the release's tag. Check it with
    `gh attestation verify oci://ghcr.io/attunehq/tidegate:<version> --repo attunehq/tidegate`.
- Every release image passed `tools/smoke-image.sh` on its own architecture before it was tagged,
  and every sign-off runs the same check on a fresh build.
- Built from the repository's `Dockerfile` (`docker build .`) to run a commit between releases.
  Push it to your own registry with immutable tags that sort chronologically by merge time, such
  as `main-<commit time>-<commit>` (using `git log -1 --format=%ct`), so deployment automation can
  reliably pick the latest build. A local build is for the machine's own architecture unless you
  pass `--platform`.
- Based on distroless Debian 13 (~16 MB, no shell or `curl`), containing the server binary
  (`/app/tidegate`), the built web app (`/app/client`, set via `CLIENT_DIR`), and Amazon RDS's CA
  bundle (`/etc/ssl/certs/rds-global-bundle.pem`, set via `PGSSLROOTCERT`). Runs as UID `1000`
  and writes nothing to disk, so a read-only root filesystem is supported. Pre-compressed Brotli
  and gzip assets are bundled and loaded into memory at startup.
- The entrypoint is `/app/tidegate`, defaulting to `serve`. Run `help` to list all commands, or
  invoke another command inside a running container via `/app/tidegate <command>`.

## Processes

| Command                                    | Runs as                                | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ------------------------------------------ | -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `serve`                                    | Deployment (2+ replicas)               | Serves HTTP on `PORT` across all interfaces, and runs the reconciliation job, budget alerts job, email/Slack senders, deletion of expired sign-ins and unused agents, and hourly retention purge. Stateless; scales to any number of replicas.                                                                                                                                                                                                          |
| `migrate`                                  | Job or pre-deploy step on each release | Migrates the Postgres schema to this build's version, syncs default meters and list prices (failing without modifying the database if a build drops a previously written entry), applies any missing default meter revisions to every organization, and exits `0`. Safe to re-run and safe to run concurrently.                                                                                                                                         |
| `create-organization <name> <admin email>` | Manual, once                           | Creates the single organization (`org_default`) with the default meters and its first admin (who signs in via Google with that email), printing its ID to stdout. Refuses and changes nothing if the organization already exists. Needs only `DATABASE_URL`. Pass `@<github-username>` instead of an email to create an admin who signs in via GitHub (queries GitHub's API and requires the full server environment including GitHub OAuth variables). |
| `show-organization`                        | Manual                                 | Prints the organization as tab-separated field/value lines: ID, name, admin emails, member count, and requests this UTC calendar month (granted and denied reservations). Needs only `DATABASE_URL`.                                                                                                                                                                                                                                                    |
| `check-ready`                              | Health check or manual                 | Calls `/ready` on `PORT` (default `8080`). Exits `0` silently on `200`; otherwise prints the status and response body and exits `1`. Needs no other configuration.                                                                                                                                                                                                                                                                                      |
| `set-retention <days\|forever>`            | Manual                                 | Sets how many days of spend (`1` to `36,525`) the organization retains, or `forever` (the default). Shortening retention permanently deletes older spend on the next hourly purge. Needs only `DATABASE_URL`.                                                                                                                                                                                                                                           |
| `purge-spend [--dry-run]`                  | Manual                                 | Runs the retention purge immediately and prints a tab-separated summary: org ID, cutoff, `keptSince`, and deleted counts for reservations, lines, charges, spend rows, and denials. `--dry-run` counts without modifying data. Needs only `DATABASE_URL`.                                                                                                                                                                                               |
| `erase-person [--yes] <email>`             | Manual, for user erasure requests      | Scrubs a user who is not in the organization: replaces their name, email, and Google account with placeholders, ends sessions, unlinks sign-in providers, and redacts their name/email from the organization's history. Rejects active members (naming the organization). Irreversible; dry-runs unless `--yes` is passed. Needs only `DATABASE_URL`.                                                                                                   |

`serve` refuses to start (exiting non-zero) if the database schema is older than required (this
build requires schema version 26). Always run `migrate` before rolling the Deployment. Every
migration keeps the schema backward-compatible with the immediately preceding release so old
replicas can keep serving during a rolling update, with two historical exceptions (migrations 5
and 6); see [Migration notes](#migration-notes) for upgrade details across schema versions.

### Background jobs inside `serve`

- **Reconciliation:** runs every 2 seconds on each replica, claiming one budget that needs a pass
  (either marked due at least 10 seconds ago by a change, or not audited in the last 24 hours) and
  reconciling its charges against reservations and prices (DESIGN.md, "Concurrency"). Multiple
  replicas working on the same budget are idempotent. Idle ticks only scan one index; active ticks
  use one pool connection and exit cleanly when the replica begins draining.
- **Budget alerts & email delivery:** runs on every replica with email enabled. Once per minute,
  replicas check active budgets against current-window spend, deduplicating firings per alert,
  window, split, and limit so concurrent replicas only queue emails once. Every 5 seconds, each
  replica claims and sends due emails from the outbox, retrying failures with exponential backoff
  starting at 1 minute (up to 8 tries over ~2 hours, or failing immediately on permanent recipient
  rejections). An hourly cleanup removes sent or failed emails older than 7 days. When email is
  disabled (no `SMTP_HOST` or `MAIL=off`), nothing is queued or sent and alerts are only evaluated
  if Slack is enabled. When email is turned on, the first evaluation emails any alerts already
  crossed in the current window. If you disable email during a rollout, clear any stale queued
  emails before re-enabling (`DELETE FROM outbox WHERE sent_at IS NULL AND failed_at IS NULL`) so
  they aren't sent late.
- **Slack delivery:** runs on every replica with `SLACK_CLIENT_ID` configured. The alert job
  queues Slack posts in the same transaction as email, and a sender polls every 5 seconds with the
  same retry and 7-day cleanup policy. If Slack permanently rejects a post due to a channel error
  (archived, deleted, or app removed), Tidegate marks the channel broken, drops its queued posts,
  and stops posting there until an admin reconnects it. If both email and Slack are disabled, the
  alert job does not run.
- **Expired sign-ins and unused agents:** runs every minute on every replica. It deletes expired
  sessions, account links in progress, and agents' codes and grants. It also deletes the
  registration of an agent that no one approved, or that has since been disconnected or expired,
  once it has been that way for a day and another agent has registered. Only the 10,000 most
  recently unused registrations are kept, even within that day. Batches are 1,000 rows, and replicas
  skip rows another replica is deleting. A pass that deletes anything logs
  `Cleared expired sign-ins and unused agents` with the count of each kind.

## Environment

| Variable                    | Required         | Default           | Description                                                                                                                                                                                                                                                                                              |
| --------------------------- | ---------------- | ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `DATABASE_URL`              | yes              |                   | Postgres connection string, e.g. `postgres://user:password@host:5432/database?sslmode=verify-full`. **Secret.** Only variable required by `migrate`.                                                                                                                                                     |
| `GOOGLE_CLIENT_ID`          | yes              |                   | Google OAuth Web client ID (`...apps.googleusercontent.com`). Public.                                                                                                                                                                                                                                    |
| `GOOGLE_CLIENT_SECRET`      | yes              |                   | Google OAuth client secret. **Secret.**                                                                                                                                                                                                                                                                  |
| `GITHUB_CLIENT_ID`          | no               |                   | GitHub OAuth App client ID for GitHub sign-in and looking up users by GitHub username via `https://api.github.com/users/<login>`. Public. Must be set together with `GITHUB_CLIENT_SECRET` (setting only one fails startup; leaving both unset disables GitHub sign-in and returns `404` on its routes). |
| `GITHUB_CLIENT_SECRET`      | no               |                   | GitHub OAuth App client secret. **Secret.**                                                                                                                                                                                                                                                              |
| `GITHUB_APP_ID`             | no               |                   | Numeric App ID for the [GitHub App](#the-github-app) that meters GitHub Actions. Set all four `GITHUB_APP_` variables or none (partial config fails startup; leaving them unset disables the App and returns `404` on its webhook).                                                                      |
| `GITHUB_APP_SLUG`           | no               |                   | Public slug in `github.com/apps/{slug}`, used to link admins to the installation page. Public.                                                                                                                                                                                                           |
| `GITHUB_APP_PRIVATE_KEY`    | no               |                   | Full PEM private key generated for the GitHub App, including line breaks. **Secret.**                                                                                                                                                                                                                    |
| `GITHUB_APP_WEBHOOK_SECRET` | no               |                   | Webhook signing secret configured on the GitHub App. **Secret.**                                                                                                                                                                                                                                         |
| `PUBLIC_ORIGIN`             | yes              |                   | Exact public origin for the web app and OAuth redirects, e.g. `https://tidegate.example.com` (no path or trailing slash).                                                                                                                                                                                |
| `SMTP_HOST`                 | no               |                   | SMTP relay hostname (such as `email-smtp.us-east-1.amazonaws.com`). If unset (or if `MAIL=off`), email delivery is disabled and organizations cannot configure an alert address. Other `SMTP_` variables and `MAIL_FROM` require `SMTP_HOST` and fail startup without it.                                |
| `SMTP_PORT`                 | no               | by `SMTP_TLS`     | SMTP port (`1`–`65535`). Defaults to `587` (`starttls`), `465` (`tls`), or `25` (`none`).                                                                                                                                                                                                                |
| `SMTP_TLS`                  | no               | `starttls`        | SMTP transport security: `starttls`, `tls`, or `none` (use `none` only for local/private relays like Mailpit).                                                                                                                                                                                           |
| `SMTP_USERNAME`             | no               |                   | SMTP username. Must be paired with `SMTP_PASSWORD`, and disallowed when `SMTP_TLS=none` to prevent sending credentials in plaintext.                                                                                                                                                                     |
| `SMTP_PASSWORD`             | no               |                   | SMTP password. **Secret.**                                                                                                                                                                                                                                                                               |
| `MAIL_FROM`                 | with `SMTP_HOST` |                   | Sender address authorized by your SMTP server, with or without display name (e.g. `Tidegate <alerts@tidegate.example.com>`).                                                                                                                                                                             |
| `MAIL`                      | no               | `on`              | Master toggle for outbound email. `off` disables sending (behaving as if `SMTP_HOST` were unset) while still validating `SMTP_*` and `MAIL_FROM` at startup (handy while waiting on provider approval like Amazon SES sandbox exit). `on` requires `SMTP_HOST`.                                          |
| `SLACK_CLIENT_ID`           | no               |                   | Slack app client ID for posting budget alerts and access changes (see below). Public. Must be paired with `SLACK_CLIENT_SECRET`; leaving both unset disables Slack integration.                                                                                                                          |
| `SLACK_CLIENT_SECRET`       | no               |                   | Slack app client secret. **Secret.**                                                                                                                                                                                                                                                                     |
| `PORT`                      | no               | `8080`            | HTTP listen port.                                                                                                                                                                                                                                                                                        |
| `DATABASE_POOL_SIZE`        | no               | `10`              | Maximum Postgres connections per replica.                                                                                                                                                                                                                                                                |
| `DATABASE_TIMEOUT_MS`       | no               | `5000`            | Statement and lock-wait timeout in milliseconds before failing a query.                                                                                                                                                                                                                                  |
| `LOAD_PER_CALLER`           | no               | 1/3 of pool (`4`) | Max concurrent DB-backed requests per caller (API key, user session, agent, or client IP) per replica (`1`–`1,000`). Defaults to `ceil(DATABASE_POOL_SIZE / 3)`. Excess requests queue; see [Load](#load).                                                                                               |
| `LOAD_BUDGET_MS`            | no               | `5000`            | Maximum total latency budget (queue wait + execution) in milliseconds before shedding load (`100`–`600,000`; 3× for spend reports).                                                                                                                                                                      |
| `TRUSTED_PROXY_HOPS`        | no               | `0`               | Number of trusted reverse proxies appending to `X-Forwarded-For` (`0`–`10`), used to identify unauthenticated callers by IP (`1` behind a single ALB; `0` uses the direct peer address).                                                                                                                 |
| `SHUTDOWN_DRAIN_MS`         | no               | `5000`            | Duration in milliseconds a shutting-down replica reports `/ready` as `503` while still accepting traffic.                                                                                                                                                                                                |
| `SHUTDOWN_TIMEOUT_MS`       | no               | `20000`           | Grace period in milliseconds to wait for in-flight requests after stopping new accepts.                                                                                                                                                                                                                  |
| `CLIENT_DIR`                | no               |                   | Path to the built web app directory. The Docker image sets `/app/client`; if unset, only backend routes are served.                                                                                                                                                                                      |
| `IDENTITY_PROVIDER_ORIGIN`  | no               |                   | Development/testing only: loopback origin of a local Google/GitHub stub. Rejected unless `PUBLIC_ORIGIN` is also loopback.                                                                                                                                                                               |
| `PGSSLROOTCERT`             | no               |                   | CA certificate bundle used to verify Postgres TLS certificates. The image defaults to the Amazon RDS global bundle; an `sslrootcert` parameter in `DATABASE_URL` takes precedence.                                                                                                                       |

Missing or invalid environment variables fail startup immediately and list every problem.
`migrate` overrides `DATABASE_TIMEOUT_MS` with a 30-minute transaction timeout per migration (and
lock wait) to accommodate large table rewrites.

### OAuth & Slack setup

- **Google sign-in:** Create a Web application OAuth client in Google Cloud with authorized
  redirect URI `<PUBLIC_ORIGIN>/auth/callback`, and set `GOOGLE_CLIENT_ID` and
  `GOOGLE_CLIENT_SECRET`. The consent screen's audience controls who can attempt sign-in (Internal
  restricts to your Google Workspace; Tidegate still only admits emails added to an organization).
  A person added by email, including `create-organization`'s first admin, signs in with a Gmail
  account (`@gmail.com`) or a Google Workspace account for that address. A personal Google account
  registered with any other address is refused, because Google verified the address only once and
  can't confirm who holds it now. Add those people by GitHub username instead.
  To rotate the secret cleanly: add a new secret in Google Cloud, update `GOOGLE_CLIENT_SECRET`,
  restart replicas, then delete the old secret.
- **GitHub sign-in (optional):** Create a GitHub OAuth App with callback URL
  `<PUBLIC_ORIGIN>/auth/github/callback` (no scopes needed) and set `GITHUB_CLIENT_ID` and
  `GITHUB_CLIENT_SECRET`, then restart replicas. GitHub authenticates users invited by GitHub
  username or who linked GitHub after signing in with Google (unless your deployment policy allows
  standalone GitHub sign-ups).
- **Slack alerts (optional):** Create a Slack app at <https://api.slack.com/apps> (**From a
  manifest**), replacing the redirect URL with your `PUBLIC_ORIGIN`:

```yaml
display_information:
  name: Tidegate
  description: Budget alerts from Tidegate, as a budget's spend nears its limit.
features:
  bot_user:
    display_name: Tidegate
    always_online: false
oauth_config:
  redirect_urls:
    - https://tidegate.example.com/auth/slack/callback
  scopes:
    bot:
      - incoming-webhook
settings:
  org_deploy_enabled: false
  socket_mode_enabled: false
  token_rotation_enabled: false
```

The app requests only `incoming-webhook` (no events, commands, or read scopes). Slack requires a bot
user declaration for that scope, though the bot never reads or posts directly. Copy the client ID
and secret from **Basic Information** into `SLACK_CLIENT_ID` and `SLACK_CLIENT_SECRET` and restart
replicas. Until you enable public distribution under **Manage Distribution**, only the owning
Slack workspace can install it (workspaces with app approval policies require a Slack admin to
approve it once).

## The GitHub App

Metering GitHub Actions ([user guide](user-guide/github-actions.md); DESIGN.md, "GitHub Actions")
requires a dedicated GitHub App registered under your organization (**Settings > Developer
settings > GitHub Apps**), separate from the GitHub OAuth App used for sign-in. Configure it with:

- **Homepage URL:** `<PUBLIC_ORIGIN>`
- **Setup URL:** `<PUBLIC_ORIGIN>/settings/github` with **Redirect on update** enabled, so GitHub
  returns admins to Tidegate to connect installations.
- **Webhook:** active, pointing to `<PUBLIC_ORIGIN>/github/webhook`, with a random secret of at
  least 32 characters (`GITHUB_APP_WEBHOOK_SECRET`).
- **Repository permissions:** **Actions** (Read & write, to inspect and cancel runs) and
  **Metadata** (Read-only).
- **Organization permissions:** **Members** (Read-only, to verify that whoever connects an
  installation owns the GitHub org).
- **Events:** `Workflow job` and `Workflow run`.
- **Installation scope:** Any account, so external organizations can install it.

Set `GITHUB_APP_ID` (App ID), `GITHUB_APP_SLUG` (from the App's public URL), and
`GITHUB_APP_PRIVATE_KEY` (generated on the App's settings page), then restart replicas. To rotate
the private key, generate a new key, deploy it, and delete the old one. To rotate the webhook
secret, update GitHub and Tidegate together (mismatched signatures return `401`), then redeliver any
failed webhooks from the App's **Advanced** settings.

Every replica receives webhooks and processes queued GitHub jobs; no separate worker process is
required. When `IDENTITY_PROVIDER_ORIGIN` is set, GitHub App API calls route to `/github-app/` on
the stub origin (used by automated tests; the local dev identity stub does not implement it yet).

## Health

- **Liveness:** `GET /health` returns `204` whenever the HTTP server is running and does not query
  Postgres, so database outages never trigger crash loops.
- **Readiness:** `GET /ready` returns `200` when Postgres is reachable and on the expected schema
  version, and `503` otherwise (including as soon as graceful shutdown begins). Each replica checks
  Postgres at most once a second, however often it is probed, so a recovery can take an extra second
  to show.
- **Startup:** the server validates the schema before binding its listener, typically becoming
  ready within 1–2 seconds.

## Shutdown

On `SIGTERM` or `SIGINT`, a replica:

1. Immediately switches `/ready` to `503` while continuing to serve requests for
   `SHUTDOWN_DRAIN_MS` so load balancers can drain it cleanly.
2. Stops accepting new connections and waits up to `SHUTDOWN_TIMEOUT_MS` for in-flight requests to
   finish.
3. Closes its database pool and exits `0`. If any requests remain open at the timeout, it logs
   that they were aborted and exits `0` immediately (Postgres rolls back any open transactions).

Set `terminationGracePeriodSeconds` higher than `SHUTDOWN_DRAIN_MS + SHUTDOWN_TIMEOUT_MS` (at
least 30s for the 25s defaults). No `preStop` hook is needed.

## Database

- **Postgres 15+** (tested on Postgres 17): one database owned by one role (`migrate` manages
  DDL and `serve` handles reads/writes). Schema state is tracked in `schema_migrations`.
- **TLS:** use `sslmode=verify-full`. The image includes Amazon RDS's global CA bundle in
  `PGSSLROOTCERT`, so RDS and Aurora verify out of the box. For other Postgres hosts, mount your
  CA bundle and point `PGSSLROOTCERT` to it.
- **Connection sizing:** ensure `(replicas × DATABASE_POOL_SIZE)` plus headroom for `migrate` and
  operator sessions stays well below Postgres's `max_connections`. Idle connections stay open for
  10 minutes so bursty traffic reuses connections and prepared statements.
- **Backups:** Postgres holds 100% of Tidegate's state (budgets, reservations, keys, history).
  Enable continuous backups with point-in-time recovery.

## Load

Each replica gates database-backed requests through a per-replica FIFO queue bounded by
`DATABASE_POOL_SIZE` concurrent slots. A single caller can hold at most `LOAD_PER_CALLER` slots at
once. Heavy spend reports are further capped at 1 per caller and 2 per replica, with a 3× query
timeout (`15s` default) and 3× load budget. A report is limited to 32 MiB (2 MiB through the
`spend_report` MCP tool). A larger one returns `422 SpendReportTooLarge`.

A caller is identified by its bearer token once the replica has seen that token authenticate in the
last hour. Every other request is identified by client IP (or `/64` for IPv6): unauthenticated
endpoints like OAuth callbacks, tokens that don't work, and each token's first request to a replica.
All callers identified by IP together can hold at most half of a replica's slots, which leaves the
other half for authenticated callers.

If a queued request cannot finish within `LOAD_BUDGET_MS` based on recent latency estimates,
Tidegate sheds it immediately before executing anything:

- `429 TooManyRequests` (with `Retry-After`) when the caller's own concurrency saturated its
  per-caller cap.
- `503 Unavailable` (`code: "busy"`, with `Retry-After`) when the replica's overall pool is
  saturated, or the half of it available to callers identified by IP.

Each replica also limits the request bodies it reads. These limits are fixed:

| Limit                                         | Value                                                                 | Response past it                   |
| --------------------------------------------- | --------------------------------------------------------------------- | ---------------------------------- |
| Size of one body                              | 128 KiB (2 MiB for spend queries and MCP, 25 MiB for GitHub webhooks) | `413 PayloadTooLarge`              |
| Time for a whole body to arrive               | 10 seconds                                                            | `408 RequestTimeout`               |
| Bodies held at once, authenticated callers    | 32 MiB                                                                | `503 Unavailable` (`code: "busy"`) |
| Bodies held at once, callers identified by IP | 32 MiB                                                                | `503 Unavailable` (`code: "busy"`) |

When either 32 MiB is full, Tidegate makes room by cutting off the oldest request that isn't being
served yet, so the `503` usually goes to a client that stalled or one with many requests queued.
Bodies up to 8 KiB, which includes almost every reservation and settlement, don't count and are
always read.

A request gives its slot back as soon as its response is ready, and the response waits for its client
to read it. These limits are fixed too:

| Limit                                    | Value      | Past it                                             |
| ---------------------------------------- | ---------- | --------------------------------------------------- |
| Unread responses held at once            | 96 MiB     | Cuts off other responses to make room for a new one |
| Time for a client to take the next 8 KiB | 60 seconds | Cuts off that response                              |

To make room, Tidegate first cuts off responses whose client has taken nothing for 250 ms and never
came back for more once its system had buffered the start. Then it cuts off the others, starting
with the slowest to be read. A client that pauses while it reads, or reads more slowly than the
others, can therefore lose its response when the memory is full.

Over HTTP/1.1, responses up to 64 KiB don't count, and cutting off a response closes its connection.
Over HTTP/2, responses of every size count, and only the response that is cut off ends. It ends
before the length it declared, so clients see an error, not a complete response. On Linux, a
connection is also dropped, whatever the size of the response, if its client's system accepts
nothing for 60 seconds while there is something to send it.

Tidegate doesn't limit the number of connections itself, and each one takes some memory of its own.
The process's open-file limit caps them. Past it, new connections wait, including those to `/health`
and `/ready`.

Requests waiting on Google, GitHub, or Slack (sign-ins and connecting an integration) release their
slot while they wait. A replica allows 64 of these at once, 32 of them from callers identified by
IP. Past that, the sign-in or connection fails as if the other service were unreachable.

Queues and pools are local to each replica. Liveness, readiness, `/openapi.json`, and static web
assets bypass the load gate entirely.

Behind load balancers, set `TRUSTED_PROXY_HOPS` to the number of proxies appending to
`X-Forwarded-For` (`1` behind a single AWS ALB) so unauthenticated requests aren't all bucketed
under the load balancer's IP. Tidegate reads the Nth entry from the right (written by the
outermost trusted proxy) and ignores anything further left. Internal cluster requests without
those proxy headers fall back to the direct peer IP.

Registering an agent (`POST /oauth/register`) needs no credential, so it also has a rate limit. Each
replica accepts one registration a second from an IP address, with bursts of 30, and 20 a second in
total, with bursts of 100. Past either, it returns `429` with `Retry-After`. If
`TRUSTED_PROXY_HOPS` is `0` behind a load balancer, everyone's agents share the limit for one
address.

If a query fails due to a dropped connection (e.g., Postgres restart, failover, idle close, or
pool acquisition timeout), Tidegate returns `503 Unavailable` (`code: "database_unavailable"`,
`Retry-After: 1`) and replaces the broken connection rather than paying a ping round trip on every
request.

## Resources

Based on load-testing the container image pinned to 1 CPU against co-located Postgres:

- **Memory:** ~1.3 MiB working set (~8 MiB RSS) at idle, under 6 MiB (~12 MiB RSS) at 3,600 req/s,
  plus ~2 MiB for the preloaded web assets. Headroom accommodates up to 64 MiB of request bodies, two
  spend reports being made at once, and up to 96 MiB of unread responses ([Load](#load)).
  - One GitHub webhook of 25 MiB, the largest GitHub sends, takes a replica to ~31 MiB. With 1,000
    of them arriving at once it peaked at 140–180 MiB, and with 3,000 large requests at once at
    170–430 MiB, up to half of that in the kernel's socket buffers.
  - A spend report of 27 MB, close to the largest, takes a replica to ~41 MiB, and two at once to
    ~90 MiB. With reports being made continuously, by the API and MCP, while unread ones filled their
    96 MiB, it peaked at 155–190 MiB.

  Recommended: **64 MiB request, 512 MiB limit**. A 256 MiB limit is enough for everything except
  large bursts of large requests. If you run the binary outside the image on a glibc system, set
  `MALLOC_MMAP_THRESHOLD_=131072` as the image does. Without it, glibc keeps much of the memory that
  large webhooks and spend reports used, and the replica can outgrow the recommended limit.

- **CPU:** ~0.2 ms per reservation and 0.1–0.3 ms per read, so one core handles several thousand
  requests/sec across orgs. Recommended: **100m request, no limit (or ≥ 1 core)**. Avoid tight CPU
  throttling: a throttled replica holds Postgres row locks longer, stalling other reservations on
  the same budget.
- **Throughput:** Postgres CPU and network round trips, not the Tidegate server, determine
  throughput ([docs/benchmarks.md](benchmarks.md#results)). A warm reservation, settlement, or
  budget read takes one round trip, so co-locate replicas in the same availability zone as Postgres
  (a 2.5 ms cross-AZ round trip raises median reservation latency from ~4.7 ms to ~6.8 ms).
  Reservations only contend when charging the same budget's spend rows, capping a single
  organization's org-wide budgets at ~250 settled reservations/sec regardless of replica count.
  Across many organizations, two replicas sustained ~1,500 settled reservations/sec on a 2-core
  Postgres instance. Adding replicas increases read and multi-tenant capacity, not single-org write
  throughput or Postgres CPU. The user guide's
  [Performance](user-guide/performance.md#self-hosting) page summarizes this for self-hosters.

## Networking

- **Ingress:** Terminate HTTPS for `PUBLIC_ORIGIN` at your load balancer and forward HTTP to
  `PORT` with paths intact. The load balancer needs no auth layer; Tidegate authenticates every
  request itself.
- **In-cluster calls:** Expose replicas via an internal Service (e.g.
  `http://tidegate.tidegate.svc.cluster.local`) so cluster services can reserve spend without
  leaving the network. API keys work over any hostname because every request specifies the org in
  its path and carries its own bearer token. Browser users and MCP agents must use `PUBLIC_ORIGIN`
  so OAuth redirects and token audiences match.
- **Egress:** Allow outbound traffic to Postgres, `https://oauth2.googleapis.com` (Google token
  exchange), `SMTP_HOST:SMTP_PORT` (if email is enabled), `https://slack.com` and
  `https://hooks.slack.com` (if Slack is enabled), and `https://api.github.com` (if GitHub OAuth
  or the GitHub App is enabled). Users' browsers talk to `https://accounts.google.com` directly.

## Logs

Tidegate writes structured JSON lines to stdout containing `timestamp` (millisecond UTC), `level`
(`INFO`, `WARN`, `ERROR`), and `message`:

- Every HTTP request logs `message: "request"` with `method`, `path` (query string stripped),
  `status`, and `duration_ms`, plus `cause` at `ERROR` level for internal failures. Successful
  probes (`/health`, `200` on `/ready`) are omitted to keep logs quiet.
- Lifecycle events (startup, shutdown, migrations) log one line per step.
- CLI commands (`create-organization`, `erase-person`) send structured logs to stderr so stdout
  stays clean and machine-readable (such as printing only the org ID or what changed).
  `erase-person` logs only the person's ID.
- Request headers and bearer tokens are never logged. Email logs record outbox ID, kind, and org,
  never recipients or message bodies. Alert evaluations log how many alerts fired.
- Fatal startup errors print plain text to stderr and exit non-zero.

There is no Prometheus/metrics endpoint; load balancer metrics and Postgres metrics cover
operational monitoring. See [operating.md](operating.md) for what to watch and how to diagnose
issues.

## Migration notes

Every migration keeps the schema usable by the immediately preceding release unless noted below.
Note that backward compatibility means older replicas ignore features they don't know about (for
example, pre-migration-4 Node replicas did not enforce budget statuses; every Rust build enforces
them).

### Breaking migrations (5 and 6)

**Migration 5** transitions from the legacy Node server to the Rust server and changes split keys
in `spend` from `text` to `jsonb`, which the Node server cannot read. Once applied, Node replicas
fail spend queries until replaced by Rust replicas, so roll the Deployment immediately after
`migrate`. Rolling back to a Node image after migration 5 is not supported; fix forward instead.

**Migration 6** is the strictest exception. It removes per-tenant locking and introduces dedicated
counter columns that pre-migration-6 builds don't maintain. Although an old replica could run on
schema 6, its writes would corrupt state: settlements and price changes would drift from `spend`
(causing double reconciliation), change sequences wouldn't advance (breaking subsequent writes),
admin counts wouldn't update, restored budgets could re-count archived spend, and budgeted
reservations would fail. No pre-migration-6 replica may run once migration 6 is applied:

1. Take a database snapshot; it is your only rollback option.
2. Stop all old replicas (use a `Recreate` rollout instead of a rolling update). Requests will be
   unavailable for roughly a minute until new replicas become ready.
3. Run `migrate`. Its first statement refuses to proceed while any connection named `tidegate`
   (the pre-migration-6 application name) is still connected.
4. Start the new replicas.

Rolling back across migration 6 is not supported, even briefly; fix forward or restore the snapshot
(which loses all subsequent data). If an old replica did serve against schema 6, all counter
columns must be rebuilt from source rows just as migration 6 initializes them. Starting with
migration 6, every build sets its Postgres application name to `tidegate-<schema_version>`
(`tidegate-6` through `tidegate-26`), allowing future breaking migrations to detect incompatible
replicas. After migration 6 rolls out, deployments return to standard rolling updates.

### Rolling migrations (7–26)

- **Migration 7:** adds three nullable columns to `sessions` (sign-in provider, verified email,
  and hosted domain), ignored by older replicas.
- **Migration 8:** adds the `retention` table (retention window and `keptSince`), ignored by older
  replicas. Orgs default to keeping everything until an operator sets retention; take a snapshot
  before configuring your first retention limit, since purges are permanent.
- **Migration 9:** adds `person_identities` (backfilled from `people.google_subject`) and
  `identity_links`. New builds continue writing `google_subject` and backfill missing identity
  rows on Google sign-in, keeping old and new replicas interoperable during the rollout. Enable
  `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` after the rollout completes, since old replicas
  ignore them.
- **Migration 11:** adds two columns with defaults to `budgets` (reconcile claim timestamp and
  due counter), makes `reconciled_at` non-null, and adds a claim index (briefly blocking writes to
  `budgets` while building). During the rollout, an old replica may clear a due flag before
  in-flight reservations commit; the daily audit catches any stragglers.
- **Migration 12:** adds the `abort_unless` SQL helper so reservation writes commit atomically
  without wrapping in a multi-statement transaction (DESIGN.md, "Concurrency"). Old replicas keep
  using transactions alongside new replicas during the rollout.
- **Migration 13:** adds budget alert tables (pre-populating default 100% spent and 100% pace
  alerts for existing daily-or-longer budgets) and a nullable per-member preference column on
  `memberships`. Budgets created by old replicas during the rollout won't get default alerts until
  an admin adds them. You can set `SMTP_` variables and `MAIL_FROM` before or after the rollout
  (old replicas ignore them; without SMTP, alerts still fire without queuing email).
- **Migration 14:** adds the `denials` table to count denied reservations alongside grants
  (DESIGN.md, "Request"). Denials handled by old replicas during the rollout simply aren't
  recorded in that month's count.
- **Migration 15:** adds a nullable inviter column and daily invitation index to the email outbox.
  Old replicas leave it null and don't send invitation emails during the rollout.
- **Migration 16:** adds Slack channel configuration, filters, OAuth state, and the Slack outbox.
  Set `SLACK_CLIENT_ID` and `SLACK_CLIENT_SECRET` only _after_ the rollout completes; otherwise a
  replica without Slack credentials could claim an alert firing and send email without queuing the
  Slack post.
- **Migration 17:** adds `tenants.defaults` to track applied default meter revisions. Old replicas
  continue using the default value (`1`) during rollout; the next `migrate` applies any remaining
  revisions.
- **Migration 18:** adds GitHub App installation, job, run, and duration tables, ignored by older
  replicas.
- **Migration 19:** adds budget display names (`budgets.name`, lowercase `name_key`, active unique
  index `budgets_names_in_effect`, and a temporary trigger naming inserts from pre-19 replicas by
  their ID).
- **Migration 20:** adds `default_meters` and `default_prices` (synced by `migrate` on every
  deploy), the `tenant_prices` view combining deployment list prices with organization prices, and
  nullable `budget_meters.price_from` for budgets tracking list-priced meters. Old replicas read
  only `prices` (which retains the per-organization list-price copies from revision 3) so pricing
  matches during the rollout. Migration 22 removes those copies.
- **Migration 21:** adds nullable price-tier columns to `prices` and `default_prices`, appends them
  to `tenant_prices`, and adds the `price_step` SQL function. Old replicas write untiered prices and
  charge all reservations at the base rate. Wait until the rollout finishes before configuring
  tiered prices so old replicas don't charge large requests at the base rate (reconciliation
  corrects active budgets afterward).
- **Migration 22:** deletes the per-organization list-price copies from defaults revision 3, so
  those meters use the deployment's list prices, and marks dollar budgets that held a copy for a
  recount. Replicas on schema 20 or 21 price spend the same either way. Pre-20 replicas would see
  those meters unpriced, so the migration refuses to run while one is connected (application name
  `tidegate-19`). Finish the schema 20 rollout first.
- **Migration 23:** adds `slack_channels.access_changes` and `slack_channels.no_budgets`, and
  `slack_installs.access_changes`, all defaulting to `false`, so existing channels keep getting
  exactly what they did. Old replicas ignore the columns: they post no access changes, and a
  channel they re-add or change keeps its access-changes setting. Wait for the rollout to finish
  before adding channels with the new choices: if Slack's callback lands on an old replica, it
  drops the access-changes choice, and fails an addition set to no budget alerts (the admin adds
  the channel again).
- **Migration 24:** adds a nullable mailbox column to the email outbox, which the daily limits on
  invitation and confirmation emails count by. Old replicas leave it null, and those emails count by
  their recipient. The build that needs schema 24 also has a stricter email rule; see below.
- **Migration 25:** adds `github_jobs.cancelled_at`, `github_jobs.force_cancelled`, and
  `github_jobs.default_branch`, ignored by older replicas. An old replica that picks up a denied job
  during the rollout cancels its run without recording when, so the run may not be force-cancelled
  later, and marks a denied job's completion as handled without counting its minutes.
- **Migration 26:** adds `oauth_clients.unused_since`, and four indexes on the agent registration,
  code, and grant tables, used to delete unused registrations. Building them briefly blocks writes
  to those tables (about half a second with 2 million registrations), so an agent connecting at that
  moment waits. Old replicas ignore both. Until the rollout finishes, they keep deleting expired
  rows during requests, and as an agent registers, every registration over a day old that isn't
  connected.

### Emails on file (schema 24)

Starting with schema 24, an email must be a plain lowercase ASCII address such as `ada@example.com`,
with no display name, brackets, quotes, or accented characters, and at most 64 characters before
the `@`. Earlier builds accepted some addresses that break this rule. They stay on file and still
appear as recorded, including in History, but Tidegate doesn't send budget alerts to them. Run this
query before upgrading to find any:

```sql
-- Emails on file that aren't plain addresses
WITH on_file (kind, id, email) AS (
  SELECT 'person', id, email FROM people
  UNION ALL
  SELECT 'alert address', tenant_id, address FROM alert_addresses
)
SELECT kind, id, email FROM on_file
WHERE email NOT LIKE 'deleted-%@deleted.invalid' -- People erased with erase-person
  AND (length(email) > 254
    OR email !~ $rule$^(?=.{1,64}@)[a-z0-9!#$%&'*+/=?^_`{|}~-]+(\.[a-z0-9!#$%&'*+/=?^_`{|}~-]+)*@([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$$rule$)
ORDER BY kind, id;
```

It normally returns no rows. If it returns any:

- **A person:** they keep their access, but get no budget alerts. To erase one, run `erase-person`
  with the email as it is on file. Don't correct it first, because the command finds emails and
  history entries about them by that address. Otherwise, correct it in a read-write `psql` session
  with `UPDATE people SET email = '<email>' WHERE id = '<id>'`. If someone else already has the
  corrected email, use a placeholder such as `unused-1@example.invalid`, then have an admin remove
  the duplicate on **Settings > People**.
- **An alert address:** Tidegate treats it as unset, so budget alerts go to the organization's
  admins, and logs a warning each time. An admin can set a new address on **Settings > Alerts**.

The same build stops accepting personal Google accounts registered with a non-Gmail address (see
[OAuth & Slack setup](#oauth--slack-setup)). People who have already signed in with one keep their
access. Someone who was added by email and hasn't signed in yet needs a Gmail or Google Workspace
account for that address, or to be added by GitHub username.
