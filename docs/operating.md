# Operating Tidegate

This runbook is for operators troubleshooting a Tidegate deployment or investigating why a
caller's requests are being refused. Start with the symptom you observe to find the cause and fix.
For deployment configuration, migrations, health checks, and database setup, see
[deploy.md](deploy.md).

## Triage

| Symptom                                                     | Go to                                                           |
| ----------------------------------------------------------- | --------------------------------------------------------------- |
| `/ready` isn't `200`, or no replicas are ready              | [Not ready](#not-ready)                                         |
| A caller gets `429` with `_tag` `Denied`                    | [Budget spent](#budget-spent)                                   |
| A caller gets `401` or `403`                                | [Key refused](#key-refused)                                     |
| A caller gets `429 TooManyRequests` or `503 Unavailable`    | [Calls turned away for load](#calls-turned-away-for-load)       |
| Callers see `5xx` errors or timeouts                        | [Tidegate is failing or slow](#tidegate-is-failing-or-slow)     |
| A service's calls are refused and you don't know why yet    | [A caller's calls are refused](#a-callers-calls-are-refused)    |
| Postgres CPU stays high                                     | [The database is busy](#the-database-is-busy)                   |
| Postgres disk usage is growing fast                         | [The database is growing](#the-database-is-growing)             |
| Replicas are crash-looping or exiting at startup            | [Replicas restarting](#replicas-restarting)                     |
| A release's replicas never become ready, or `migrate` fails | [A migration fails](#a-migration-fails)                         |
| Someone can't sign in to the web app                        | [Signing in to the pages fails](#signing-in-to-the-pages-fails) |
| Budget alert emails aren't arriving                         | [Budget alerts aren't arriving](#budget-alerts-arent-arriving)  |
| Slack budget alerts or access changes aren't arriving       | [Slack posts aren't arriving](#slack-posts-arent-arriving)      |
| GitHub Actions jobs aren't being metered or cancelled       | [GitHub jobs aren't metered](#github-jobs-arent-metered)        |
| Spend or budget numbers look wrong                          | [Spend numbers look wrong](#spend-numbers-look-wrong)           |
| You need to inspect state in Postgres                       | [Diagnostic queries](#diagnostic-queries)                       |
| You know the cause and need the recovery steps              | [Fixes](#fixes), then [What not to do](#what-not-to-do)         |

## Orientation

Tidegate enforces budgets for usage-priced APIs. Before making a paid call, a service reserves the
estimated cost; Tidegate grants it or denies it with `429`, and the service only proceeds if
granted. Because of this, a Tidegate outage typically surfaces first as downstream services
stopping their paid API calls.

| Component     | Role                                                                                                                                                                                                 |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Server        | `tidegate serve`: stateless replicas sharing only Postgres. The load balancer routes traffic only to replicas where `/ready` returns `200`.                                                          |
| `migrate`     | `tidegate migrate`, run before rolling out new replicas (Job, pre-deploy hook, or init container). Upgrades the schema to the release's required version; `serve` refuses to run on an older schema. |
| Database      | Postgres, holding 100% of Tidegate's state (keys, budgets, reservations, spend, users, history).                                                                                                     |
| Sign-in       | Google OAuth (`GOOGLE_CLIENT_ID`) and optional GitHub OAuth (`GITHUB_CLIENT_ID`) for the web app. Services use API keys; MCP agents use Tidegate's own OAuth server.                                 |
| Public origin | `PUBLIC_ORIGIN`, required for browser users and MCP agents. API-key calls work over any hostname that reaches the replicas (including internal cluster addresses).                                   |

**Your tools:** `psql`, the `tidegate` CLI commands, replica logs, and `jq`. A self-hosted
Tidegate holds one organization (`org_default`), which the queries and fixes below refer to as
`<organization>`. The CLI commands run
inside the container image ([deploy.md](deploy.md#processes)), either exec'd into a running replica
or run in a one-off container (every command except `check-ready` needs only `DATABASE_URL`).
Throughout this guide, `tidegate <command>` means either:

```sh
kubectl exec deploy/tidegate -- /app/tidegate <command>          # inside a running Kubernetes replica
docker run --rm -e DATABASE_URL <image> <command>                # one-off container
```

Open `psql` in read-only mode unless a fix explicitly requires writes, and set `PGAPPNAME` so your
session is easy to distinguish from Tidegate replicas:

```sh
PGOPTIONS='-c default_transaction_read_only=on' PGAPPNAME="operator $USER" psql "$DATABASE_URL"
```

**First three checks in any incident:** verify `/ready` (`tidegate check-ready`), scan non-2xx or
slow log entries from the past hour, and check
[budgets against their limits](#budgets-against-their-limits).

### Reading the logs

The server emits one JSON log line per HTTP request to stdout, excluding healthy probes (`/health`
and `200` responses from `/ready`; `503` responses from `/ready` are logged):

```text
{"timestamp":"2026-12-02T02:32:25.293Z","level":"INFO","message":"request","method":"POST","path":"/tenants/org_example/reservations","status":200,"duration_ms":27}
```

`duration_ms` is the request duration in milliseconds, and `path` omits query strings. Internal
server failures (`5xx`) log at `ERROR` with the full error chain joined by `: ` in `cause`. Fatal
startup failures print plain text (`ERROR: ...`) to stderr and exit `1`. Bearer tokens are never
logged. To filter logs down to errors and slow requests:

```sh
sed 's/^[^{]*//' \
  | jq -cR 'fromjson? | select(.status >= 400 or .duration_ms > 1000 or .level != "INFO")
      | {at: .timestamp, status, ms: .duration_ms, path, error: .cause, message}'
```

The `sed` prefix strips log-collector metadata (like pod names). Note that `401` on `POST /mcp` is
expected; it's how MCP clients discover the OAuth server. Retain logs for weeks rather than hours:
rejected keys leave no database record, and `Tidegate is serving` lines mark every replica
restart.

## Symptoms

### Not ready

When no replica returns `200` on `/ready`, the load balancer removes all backends and callers time
out or fail. Check a replica directly; the response body explains why:

```sh
tidegate check-ready
```

| `/ready` response                                                 | Meaning                                                                                                               |
| ----------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `ready` (`200`)                                                   | Replica is healthy.                                                                                                   |
| `no database` (`503`)                                             | Postgres didn't respond. Logs show `/ready` at `ERROR` with `cause` starting `readiness: Postgres did not answer`.    |
| `the database's schema is version N; this server needs M` (`503`) | Schema is behind the server build (for example, after restoring an older backup). Run `migrate` and restart replicas. |
| `stopping` (`503`)                                                | Replica is draining during shutdown or deployment.                                                                    |

`check-ready` exits `0` silently on `200`; otherwise it prints the status and body (e.g.,
`ERROR: http://127.0.0.1:8080/ready answered 503: no database`) and exits `1`. `/ready` waits up
to `DATABASE_TIMEOUT_MS` for Postgres before returning `no database` (`did not answer within 5000
ms`), indicating Postgres isn't accepting connections. See
[Database unreachable](#database-unreachable).

| Observation                                                           | Likely cause                                                                      | Next step                                                                             |
| --------------------------------------------------------------------- | --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| `/ready` returns `no database` or Postgres refuses connections        | Replicas cannot connect to Postgres                                               | [Database unreachable](#database-unreachable)                                         |
| Replicas crash-loop or exit on startup                                | Startup failure                                                                   | [Replicas restarting](#replicas-restarting)                                           |
| New release replicas never become ready and `migrate` failed          | Failed migration (old replicas should still be serving unless stopped beforehand) | [A migration fails](#a-migration-fails)                                               |
| Replicas return `ready`, but `/ready` via `PUBLIC_ORIGIN` isn't `200` | Load balancer, proxy, or DNS misconfiguration                                     | Verify routing to `PORT` with paths unchanged and `/ready` configured as health check |

Once the underlying issue resolves, replicas return to `ready` automatically within seconds.

#### Database unreachable

- **Postgres is restarting, upgrading, or in maintenance:** wait. Tidegate reconnects
  automatically once Postgres accepts connections again.
- **Postgres disk is full:** see [The database is growing](#the-database-is-growing).
- **Postgres is up, but replicas still fail to connect:** check replica logs.
  `password authentication failed for user` means `DATABASE_URL` doesn't match the Postgres role
  (or replicas have a stale secret). Update it and restart. `failed to lookup address information`
  means the hostname in `DATABASE_URL` doesn't resolve (common after restoring to a new instance).

If the database is lost or corrupted, restore from backups ([deploy.md](deploy.md#database)). Any
reservations or keys created after the restore point are lost.

### The database is busy

Postgres CPU has been pinned for minutes. Because writes hold row locks until commit, a slow
database backs up other reservations targeting the same budgets. On a burstable RDS instance,
exhausted CPU credits can throttle Postgres to a fraction of a core.

Inspect [active sessions](#what-postgres-is-doing) to see running queries and check logs for high
`duration_ms`. Common causes:

- **Reservation spike:** check [reservations per 10 minutes](#reservations-per-10-minutes). A
  buggy caller in a tight loop stands out as one app/environment far above baseline; have its owner
  stop it.
- **Heavy spend reports:** `POST /tenants/<org>/spend` scans raw reservations per bucket (called
  by the Budgets and Spend pages). Look for slow `/spend` and `/budgets` requests in the logs. A
  report over 32 MiB (2 MiB from an agent) returns `422 SpendReportTooLarge` after
  the database has done most of the work, so a caller repeating one still costs CPU. Have its owner
  shorten the range, add a filter, or group by a label with fewer values.
- **Ad-hoc operator queries:** appear in `pg_stat_activity` under their `application_name`
  (`PGAPPNAME`).

If the traffic is legitimate, scale up Postgres CPU or move to a non-burstable instance; adding
Tidegate replicas does not reduce Postgres CPU ([benchmarks.md](benchmarks.md)).

### The database is growing

Check which tables are consuming disk space:

```sql
SELECT relname, pg_size_pretty(pg_total_relation_size(relid)) AS size, n_live_tup
FROM pg_stat_user_tables
ORDER BY pg_total_relation_size(relid) DESC;
```

Reservations, reservation lines, and charges account for nearly all disk usage and grow linearly
with paid calls. They are kept indefinitely unless an organization configures a retention window
(`set-retention`, [deploy.md](deploy.md#processes)), because reconciliation and spend reports rely
on them. Add storage, though if total table size is much smaller than disk usage, check for a
runaway caller or WAL bloat first.

### A caller's calls are refused

Check the exact response Tidegate returned:

| Response                                                                          | Meaning                                                                                                  |
| --------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `429 {"_tag":"Denied","budget":...,"limit":...,"spent":...,"requested":...}`      | Blocked by a budget. See [Budget spent](#budget-spent).                                                  |
| `401 {"_tag":"Unauthorized",...}`                                                 | API key is invalid or doesn't belong to this org. See [Key refused](#key-refused).                       |
| `403 {"_tag":"Forbidden",...}`                                                    | Key role lacks permission for this endpoint. See [Key refused](#key-refused).                            |
| Timeout / connection error                                                        | Tidegate is down or stalled. See [Tidegate is failing or slow](#tidegate-is-failing-or-slow).            |
| `503 {"_tag":"Unavailable","code":"busy",...}` or `"code":"database_unavailable"` | Load shedding or DB connection drop. See [Calls turned away for load](#calls-turned-away-for-load).      |
| `503 {"_tag":"Unavailable",...}` with another `code` and `Retry-After`            | Rejected by a custom deployment admission policy (the default binary admits all calls); check `message`. |
| `429 {"_tag":"TooManyRequests","retryAfter":...}` with `Retry-After`              | Per-caller concurrency limit hit. See [Calls turned away for load](#calls-turned-away-for-load).         |
| `500`, or load balancer `502`/`503`                                               | Server error or unhealthy backend. See [Tidegate is failing or slow](#tidegate-is-failing-or-slow).      |
| `422 {"_tag":"UnknownMeter","meter":...}`                                         | Meter ID isn't defined in this org; define it on **Settings > Meters** or fix the caller's meter ID.     |
| `409 {"_tag":"ReservationConflict","id":...}`                                     | ID already used by another reservation: caller bug, unless [CI is metered twice](#ci-metered-twice).     |
| `400 {"_tag":"BadRequest","message":...}` or `415 UnsupportedMediaType`           | Malformed request payload or missing JSON content type; `message` pinpoints the error (caller bug).      |
| `413 {"_tag":"PayloadTooLarge",...}`                                              | Request body over 128 KiB (2 MiB for spend queries and MCP, 25 MiB for GitHub webhooks) (caller bug).    |
| `408 {"_tag":"RequestTimeout",...}`                                               | The request body took over 10 seconds to arrive: a stalled client or a very slow network. Safe to retry. |
| Any failure on a settlement                                                       | Vendor call succeeded, but actual cost wasn't recorded; reservation remains at its estimate.             |

Every Tidegate error returns JSON with `_tag`, a plain-sentence `message`, and error-specific
fields. Any non-JSON body or unexpected status came from a proxy or load balancer in front of
Tidegate. Check the last row of [Not ready](#not-ready).

On Tidegate's side, request logs record every response status. In Postgres, Tidegate only stores
denial timestamps (in `denials`, for request counting) and records nothing for invalid keys, so
request logs and caller logs are the only record of which budget or key failed. Tally statuses by
endpoint:

```sh
sed 's/^[^{]*//' \
  | jq -rR 'fromjson? | select(.path? // "" | test("^/tenants/"))
      | "\(.status) \(.method) \(.path)"' \
  | sort | uniq -c | sort -rn
```

#### Budget spent

The `429` body names the blocking budget. Inspect its current usage with
[budgets against their limits](#budgets-against-their-limits). A budget at or above 100% denies
all matching reservations until its current window ends (`window_start_utc` + window length). A
frozen budget denies all matching requests regardless of spend (`"frozen": true`); an admin can
unfreeze it from the Budgets page.

Before raising a limit, verify the spend is legitimate:

- **Runaway caller:** check [reservations per 10 minutes](#reservations-per-10-minutes) for an app
  spiking above baseline. Raising the limit just burns more money; stop the caller instead.
- **Unsettled reservations:** reservations count at their estimate until settled, and estimates
  often overshoot actuals. Check [unsettled reservations](#unsettled-reservations) and
  [estimates against actuals](#estimates-against-actuals), and inspect caller logs to see why
  settlements aren't landing.
- **Over-estimate settlement:** a settlement higher than its estimate charges the original window
  retroactively and can push a budget over 100%.

If the spend is genuine, an org admin raises the cap
([Raise a budget's limit](#raise-a-budgets-limit)). Raising a spending limit is the org admin's
call, not the operator's, unless explicitly authorized.

#### Key refused

`401` means the bearer token isn't a valid key for the org in the URL (revoked, mistyped, wrong
org, or malformed; keys are `tg_` followed by 43 characters). `403` means the key is valid for that
org, but its role lacks permission (spender keys reserve, settle, and read; only humans manage
keys and membership).

Look up a caller's key by SHA-256 hash without ever printing the secret:

```sh
hash=$(printf '%s' "$TIDEGATE_KEY" | shasum -a 256 | cut -d' ' -f1)
psql "$DATABASE_URL" -c "SELECT tenant_id, id, name, role, app_id, environment,
  to_timestamp(last_used_at / 1000) AS last_used FROM api_keys WHERE hash = '$hash'"
```

Note that services loading secrets only at startup will keep using a rotated-out key until
restarted.

- **Row found:** the key is active. Verify `tenant_id` matches the URL, `role` allows the call,
  and `environment` is right (a `development` key deployed to production spends against
  development budgets).
- **No row:** the key was revoked or never existed. Check [key history](#key-history) to see who
  revoked it and when. Revoked keys cannot be restored; [replace the key](#replace-a-services-key).

#### CI metered twice

An organization can meter its GitHub Actions jobs with both Tidegate's GitHub App and
`attunehq/tidegate-action`. They reserve each job under the same ID, usually with different minutes
or labels. The App is usually first, so the action's call gets a `409` for nearly every job. This is
expected: the job goes ahead and is counted once. The action's log shows
`Tidegate already holds github-actions:<job>`.

### Calls turned away for load

Each replica queues database-backed requests FIFO against `DATABASE_POOL_SIZE` (default 10) slots,
capping any single caller (API key, user session, agent, or client IP) at `LOAD_PER_CALLER` (4)
and spend reports at 1 per caller / 2 per replica. A token that hasn't authenticated on the replica
in the last hour, which includes every token just after a deploy, counts as its client IP for its
first request. All client IPs together get at most half of the slots.
If estimated queue + execution time exceeds `LOAD_BUDGET_MS` (5s default; 15s for spend reports),
the request is rejected immediately without executing ([deploy.md](deploy.md#load)).

- **`429 TooManyRequests`:** one caller saturated its own concurrency allowance while other
  callers remain unaffected. `Retry-After` indicates queue drain time. Have the caller reduce
  concurrency or back off and retry. (If _many_ callers hit `429` at once, Postgres is likely slow;
  see below.)
- **`503 Unavailable` (`code: "busy"`):** the replica's entire pool is saturated across callers,
  either from traffic growth or slow Postgres queries holding slots too long. Check
  [the database](#the-database-is-busy) and slow request logs first; if Postgres is healthy, add
  replicas (keeping total pool connections within `max_connections`). If only sign-ins, OAuth
  requests, webhooks, invalid tokens, and the first request from each key after a deploy or an idle
  hour get `503` while other requests with working keys don't, the half of the slots that client IPs
  share is full. The logged `cause` says `the replica's memory for request bodies is full` when the
  limit reached was that memory instead. That `503` usually goes to an upload that stalled or was
  slow, or to a caller with many requests queued, which Tidegate cut off to make room. Almost every
  reservation and settlement is small enough (up to 8 KiB) not to need that room.
- **`503 Unavailable` (`code: "database_unavailable"`):** a dropped DB connection or pool timeout.
  A brief burst right after a Postgres restart or failover is normal as idle connections recycle
  and clears within a second. If it persists, see [Database unreachable](#database-unreachable).

A client whose connection closes partway through a large response, such as a spend report, usually
stopped reading it, paused, or read it slowly. Tidegate cuts off a response when its client takes
nothing for 60 seconds, or sooner when the replica needs the memory for other responses
([deploy.md](deploy.md#load) has the order). The request is still logged with its original status,
since the response was complete when it was cut off.

A sign-in or integration that fails with `this replica has too many calls to other services in
flight` in the logged `cause` reached the limit on requests waiting for Google, GitHub, or Slack,
which usually means one of them is responding slowly.

A `429` from `POST /oauth/register` is a rate limit on connecting new agents, not load. Its body has
`error: "temporarily_unavailable"`. Each replica accepts one registration a second from an IP
address (bursts of 30) and 20 a second in total (bursts of 100). Agents already connected are
unaffected. If people on different networks get it at the same time, check that
`TRUSTED_PROXY_HOPS` matches your proxies, since otherwise they all share the proxy's address.

Someone reconnecting an agent may see `This agent isn't registered with Tidegate` in the browser.
Tidegate deletes the registration of an agent that has had no access for a day once another agent
registers, or sooner if very many agents have registered ([deploy.md](deploy.md#processes)). They
clear the agent's saved sign-in and connect it again, which registers it again
([Reconnecting an agent](user-guide/agents.md#reconnecting-an-agent)).

Count load rejections by status, path, and cause:

```sh
sed 's/^[^{]*//' \
  | jq -rR 'fromjson? | select(.status? == 429 or .status? == 503)
      | "\(.status) \(.method) \(.path) \(.cause // "")"' \
  | sort | uniq -c | sort -rn
```

(`429` with `_tag: "Denied"` is a budget cap, not load shedding; see [Budget spent](#budget-spent).)

### Tidegate is failing or slow

Callers see `500`s, load balancer `502`/`503`s, or timeouts. If no replicas are ready, start at
[Not ready](#not-ready). Otherwise filter error and slow logs ([Reading the logs](#reading-the-logs))
and check load balancer error metrics.

Tidegate does not lock organizations globally. Writes only lock the specific spend rows they modify
until commit, so reservations only serialize when hitting the same budget, and reads never block.
Queries and lock waits time out after `DATABASE_TIMEOUT_MS` (5s) and return `500`. Check `cause`
in the log line:

| `cause` contains                                                                              | Meaning                                                                                | Next step                                                                                        |
| --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `canceling statement due to statement timeout`                                                | Query ran or waited > 5s                                                               | [The database is busy](#the-database-is-busy), [What Postgres is doing](#what-postgres-is-doing) |
| `canceling statement due to lock timeout`                                                     | Waited > 5s for a row lock held by another session                                     | [Sessions waiting on a lock](#sessions-waiting-on-a-lock)                                        |
| `deadlock detected` or `violates foreign key constraint`                                      | Concurrent race (e.g., deleting a meter mid-reservation); no partial write occurred    | Rare occurrences are safe (caller retries). Frequent ones are a bug; file with logs              |
| `no database connection was free in time`, `pool timed out`, `Connection refused`, `os error` | Postgres unreachable or pool exhausted (returns `503 database_unavailable`, not `500`) | [Database unreachable](#database-unreachable)                                                    |

Tidegate's own transactions release locks within 5 seconds, so any multi-second lock holder is an
external session (often an operator's `psql` left open in a transaction):
[terminate it](#end-a-session-that-holds-a-lock).

Concurrent reservations targeting the same budget serialize on its spend row across all replicas;
see [benchmarks.md](benchmarks.md) for throughput ceilings.

Replicas also run the background reconciliation job every 2 seconds to keep charges in sync with
reservations and prices (DESIGN.md, "Concurrency"), picking up budgets marked due ≥10s ago or not
audited in 24h. Failed passes log `The reconciling job's pass failed` (`ERROR`) and retry a minute
later. Occasional failures are harmless; repeated failures on the same budget mean price updates
or new-budget backfills aren't completing; file a bug with the logs. `The reconciling job skipped
lines it can't count` (`WARN`) simply means a dollar budget encountered reservations from before a
meter's first price; it's harmless and stops once the window ends (or once an admin adds an
earlier price).

### Replicas restarting

Inspect the crashed container's previous logs or recent `ERROR: ` lines:

| Last log line                                                                                                 | Cause                                        | Fix                                                                                              |
| ------------------------------------------------------------------------------------------------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `ERROR: The environment is not a valid configuration:` + list                                                 | Missing or malformed env vars                | Fix deployment env vars ([deploy.md](deploy.md#environment))                                     |
| `ERROR: The database's schema is version N, and this server needs M.`                                         | Server is newer than database schema         | Run `migrate` and restart; if it fails, see [A migration fails](#a-migration-fails)              |
| `ERROR: could not read the database's schema version: ...password authentication failed`                      | Wrong Postgres password                      | [Database unreachable](#database-unreachable)                                                    |
| `ERROR: could not read the database's schema version: ...pool timed out while waiting for an open connection` | Postgres unreachable or refusing connections | [Database unreachable](#database-unreachable)                                                    |
| `ERROR: could not read the database's schema version: ...failed to lookup address information`                | Postgres hostname doesn't resolve            | [Database unreachable](#database-unreachable)                                                    |
| `ERROR: could not load the web app:`                                                                          | Missing built web assets at `CLIENT_DIR`     | Rebuild the container image (old replicas keep serving)                                          |
| None (`OOMKilled` by orchestrator)                                                                            | Exceeded container memory limit              | Check logs for huge `/spend` responses and raise memory limit ([deploy.md](deploy.md#resources)) |

During Postgres restarts or failovers, replicas recycle dropped connections without exiting (and
`/health` does not query Postgres, so liveness probes won't restart them).

### A migration fails

Each release runs `migrate` before starting new replicas while old replicas continue serving, so a
failed migration normally causes no downtime. The exception is a stop-the-world migration like
migration 6 ([deploy.md](deploy.md#migration-notes)): if it fails while old replicas are stopped, verify
`schema_migrations` doesn't include version 6, bring the previous build back up to restore
service, and investigate afterward. Once version 6 is applied, never roll back.

```sql
SELECT version, applied_at FROM schema_migrations ORDER BY version;
```

A successful `migrate` logs `Migrated the database's schema from version N to M.` or
`The database's schema is already version M.` A failed run prints
`ERROR: could not migrate the database: applying version N failed:` followed by the Postgres error.
Each migration runs inside a single transaction, so failures leave no partial changes:

- `canceling statement due to statement timeout` or `lock timeout`: a migration ran or waited on a
  table lock longer than 30 minutes (`migrate`'s timeout). Check
  [what Postgres is doing](#what-postgres-is-doing) for a blocking session; otherwise file a bug.
- `a replica of the build before schema 6 is still connected`: migration 6 refuses to run while
  any connection named `tidegate` (pre-schema-6 replicas or tools) is active. Stop all old
  replicas and close any matching sessions, then retry `migrate`.
- `spend rows are not the sum of their charges`: migration 6 detected pre-existing drift between
  `spend` and `charges`. Run [Spend against its lines](#spend-against-its-lines) to inspect the
  mismatched rows, restart the previous build to restore service, and file a bug with the rows.
- Any other SQL error: file a bug with the error output.

To roll back a release, simply redeploy the previous image; all migrations except two stay backward
compatible. Never roll back past **migration 5** (Node-to-Rust transition) or **migration 6**
(removed tenant locks; old builds corrupt spend). Always fix forward instead. The only way back
past migration 6 is restoring a pre-migration snapshot, losing all subsequent reservations.

### Signing in to the pages fails

| Symptom                                                              | Cause                                                                                                                 | Fix                                                                                                                                                                                                                                                                                                                                 |
| -------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Google: `Error 400: redirect_uri_mismatch`                           | OAuth client redirect URIs don't include `<PUBLIC_ORIGIN>/auth/callback`                                              | Add it in Google Cloud Console (**Google Auth Platform > Clients**)                                                                                                                                                                                                                                                                 |
| Google: `Error 401: invalid_client` or `deleted_client`              | `GOOGLE_CLIENT_ID` doesn't match an active client                                                                     | Verify `GOOGLE_CLIENT_ID` against Google Cloud Console                                                                                                                                                                                                                                                                              |
| Google: `Error 403: org_internal`                                    | User isn't in the Google Workspace owning the Internal OAuth consent screen                                           | Expected if restricted; otherwise switch consent screen to External (Tidegate still only admits invited emails)                                                                                                                                                                                                                     |
| Tidegate `Not signed in`: "Google's answer couldn't be used"         | Token exchange with Google failed; check `/auth/callback` logs (`A sign-in failed`, `cause`)                          | `the token endpoint answered 401`: `GOOGLE_CLIENT_SECRET` is wrong or deleted; add a new secret, deploy, restart, then delete the old one. `the token endpoint could not be reached`: replicas lack egress to `https://oauth2.googleapis.com`. Otherwise file a bug with the log line                                               |
| Tidegate `Not in Tidegate yet`                                       | The organization hasn't added this email                                                                              | Have an admin add them on **Settings > People** ([Add a person](#add-a-person-or-make-the-organization))                                                                                                                                                                                                                            |
| Tidegate `Google can't confirm your email`                           | An unlinked personal Google account with a non-Gmail address, which Google verified only once                         | Sign in with a Gmail or Google Workspace account for the address, or have an admin add their GitHub username on **Settings > People**. The page is the same whether or not the address was added                                                                                                                                    |
| Tidegate `Sign-in expired`                                           | Sign-in took > 10 minutes, browser dropped the cookie, or flow started on a different origin                          | Retry sign-in from `PUBLIC_ORIGIN`                                                                                                                                                                                                                                                                                                  |
| GitHub: "The `redirect_uri` is not associated with this application" | OAuth App callback URL isn't `<PUBLIC_ORIGIN>/auth/github/callback`                                                   | Update callback URL in GitHub (**Settings > Developer settings > OAuth Apps**)                                                                                                                                                                                                                                                      |
| GitHub: `404` on `github.com/login/oauth/authorize`                  | `GITHUB_CLIENT_ID` doesn't match an existing OAuth App                                                                | Verify `GITHUB_CLIENT_ID` against GitHub                                                                                                                                                                                                                                                                                            |
| Tidegate `GitHub sign-in is off`                                     | `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` aren't set (GitHub routes return `404`; setting only one fails startup) | Expected if GitHub sign-in is disabled; otherwise set both variables and restart replicas                                                                                                                                                                                                                                           |
| Tidegate `Not signed in`: "GitHub didn't sign you in"                | User cancelled authorization on GitHub or callback lacked a code                                                      | Retry (expected if user declined)                                                                                                                                                                                                                                                                                                   |
| Tidegate `Not signed in`: "GitHub's answer couldn't be used"         | GitHub token exchange or user lookup failed; check `/auth/github/callback` logs (`A sign-in failed`, `cause`)         | `incorrect_client_credentials`: `GITHUB_CLIENT_SECRET` is wrong (reset, update env, restart). `bad_verification_code`: code expired/reused (retry). Unreachable endpoints: check egress to `github.com` / `api.github.com`. `user endpoint answered 401`: app suspended or revoked mid-flow (retry). Otherwise file a bug with logs |
| Tidegate `GitHub isn't linked`                                       | GitHub account isn't linked to any user and wasn't invited by username (Tidegate never matches GitHub by email)       | Admin adds them by GitHub username on **Settings > People**, or user signs in with Google and links GitHub under **Settings > Your account**                                                                                                                                                                                        |
| People page: "GitHub didn't answer whose account that is"            | GitHub user lookup failed during `POST /tenants/{tenant}/members`; check `Finding a GitHub account failed` in logs    | `answered 401`: fix `GITHUB_CLIENT_SECRET`. `answered 403`/`429`: hit the OAuth App's 5,000 req/hr limit; retry after reset. Unreachable: check egress to `https://api.github.com`                                                                                                                                                  |
| Tidegate `Linked to someone else`                                    | That Google or GitHub account is already linked to another Tidegate user                                              | Link a different account, or sign in as the existing user ([People and organizations](#people-and-organizations))                                                                                                                                                                                                                   |
| Tidegate `Email already in use`                                      | Email belongs to an existing Tidegate user tied to a different provider account                                       | Sign in with the existing account; merging duplicate accounts requires manual DB intervention                                                                                                                                                                                                                                       |
| Signed in, but `403` on an organization                              | User is not a member of that organization                                                                             | Have an admin invite/add them                                                                                                                                                                                                                                                                                                       |

Web sessions last 30 days before requiring re-authentication.

### Budget alerts aren't arriving

Each replica evaluates active budget alerts once a minute, queues outbound emails, and sends from
the outbox every 5 seconds (DESIGN.md, "Alerts"). Check these steps in order:

1. **Is email enabled?** Run `curl -s "$PUBLIC_ORIGIN/features"` and confirm `"mail":true`. If
   `false`, either `SMTP_HOST` is unset or `MAIL=off`. Configure `SMTP_*` and `MAIL_FROM` (or
   remove `MAIL=off`; see [deploy.md](deploy.md#environment)) and restart replicas. Note that
   enabling email immediately evaluates and sends any alerts already crossed in the current window.
2. **Did the alert fire?** Check [Budget alerts and who gets them](#budget-alerts-and-who-gets-them).
   Each alert fires once per window, split, and limit (re-arming on a new window or limit edit),
   stops for the window once it has fired for 1,000 splits, never fires on frozen, archived, or
   sub-daily budgets, and pace alerts wait until 10% of the window has elapsed (staying silent once
   actual spend hits the target). Check logs for `Budget alerts fired` (`fired`, `mails`) or errors
   (`Checking budget alerts failed` / `Checking a budget's alerts failed`).
3. **Are there eligible recipients?** The same query shows recipients: a confirmed org alert
   address plus opted-in members who have signed in at least once. Users who have never signed in
   are never emailed. Admins default to on unless the org has a confirmed alert address; members
   default to off (**Settings > Your account**). If `Budget alerts fired` logs `mails: 0`, nobody
   was eligible. If an email on file isn't a plain address (possible only for one stored before
   schema 24), alerts skip it and log `An organization's alert address on file isn't an address, so
   its admins were mailed` or `A member's email on file isn't an address, so budget alerts skipped
   them`; see [Emails on file](deploy.md#emails-on-file-schema-24).
4. **Did SMTP delivery succeed?** Check [Mail in the outbox](#mail-in-the-outbox) for attempts and
   `last_error`. Logs show `Mail sent`, `Sending mail failed; it will be tried again`, or
   `Sending mail failed, and it won't be tried again` (with `mail`, `kind`, `tenant`, and `error`; never
   recipient or body).

| Outbox status                                  | Cause                                                                            | Fix                                                                                                                                |
| ---------------------------------------------- | -------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `last_error` shows connection, TLS, or timeout | Replicas can't reach `SMTP_HOST:SMTP_PORT`, or `SMTP_TLS` mismatches the port    | Verify settings against your SMTP provider (`starttls` on 587, `tls` on 465)                                                       |
| `last_error` is SMTP 5xx (e.g., `535`)         | Bad SMTP credentials or unauthorized `MAIL_FROM` address                         | Fix `SMTP_USERNAME`, `SMTP_PASSWORD`, or `MAIL_FROM` and restart (retries run ~2 hours, so queued messages still deliver if fixed) |
| `attempts` climbing, `due` in the future       | Exponential backoff retrying (1m → doubling up to 1h, 8 attempts total)          | Fix underlying cause; next retry will send                                                                                         |
| `given_up` set                                 | Exhausted 8 retries or got a permanent recipient rejection (`550`, `551`, `553`) | Fix cause; failed mail isn't resent automatically, but future alerts will send                                                     |
| `sent` set, but recipient didn't receive it    | SMTP relay accepted the message                                                  | Check SMTP provider logs and recipient spam folder (emails are plain text from `MAIL_FROM` with `Auto-Submitted: auto-generated`)  |
| Alert fired, no outbox row                     | No eligible recipients at firing time                                            | Review steps 1 and 3                                                                                                               |

Alert-address confirmation emails use the same outbox (`kind: alert_address_confirmation`).
Resending sends a fresh 7-day link, at most once a minute. Two daily limits also apply, and
exceeding either returns `TooManyConfirmations` until the next day:

- 5 per mailbox across all orgs. An address and its `+tag` variants share one mailbox, as do a Gmail
  address's spellings with and without dots, so a new address can be over the limit already.
- 10 per org.

### Slack posts aren't arriving

The same alert job queues Slack posts for connected channels (DESIGN.md, "Slack"), and each
replica's Slack sender delivers them every 5 seconds. An access change (a member added, removed,
or given another role, or a key created or revoked) queues its posts in the transaction that makes
it, to every channel whose `access_changes` is true, and only on a replica with Slack configured.
Check in order:

1. **Is Slack enabled?** Run `curl -s "$PUBLIC_ORIGIN/features"` and check for `"slack":true`. If
   `false`, set `SLACK_CLIENT_ID` and `SLACK_CLIENT_SECRET` ([deploy.md](deploy.md#environment))
   and restart replicas.
2. **Did the alert fire for this channel?** Check step 2 of
   [Budget alerts aren't arriving](#budget-alerts-arent-arriving) (`Budget alerts fired` logs
   `posts`), then inspect [Slack channels and posts](#slack-channels-and-posts). Channels filtered
   to specific budgets/apps only receive alerts for those selections (org-wide budgets don't belong
   to an app and must be selected individually; deleted budgets/apps drop out of filters).
3. **Is the channel marked broken?** A non-null `problem` means Slack rejected posting to that
   channel (`Slack stopped taking a channel's posts; none is posted there until it is added again`),
   and the Alerts page displays **Not posting**:

| `problem`           | Cause                                                                 | Fix                                                                          |
| ------------------- | --------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `archived`          | Channel was archived in Slack                                         | Unarchive the channel, then have an admin re-add it on **Settings > Alerts** |
| `channel_not_found` | Channel was deleted or is no longer accessible                        | Have an admin re-add the channel or choose another                           |
| `removed`           | Tidegate Slack app was uninstalled or its webhook was revoked         | Have an admin re-add the channel (re-installs the app)                       |
| `prohibited`        | Workspace policy restricts posting in this channel (e.g., `#general`) | Choose a different channel or adjust Slack workspace permissions             |

4. **Did delivery succeed?** Check the `slack_outbox` query for attempts and `last_error`, and
   logs for `Slack post sent`, `Posting to Slack failed; it will be tried again`, or
   `Posting to Slack failed, and it won't be tried again` (`post`, `kind` of `budget_alert`,
   `channel_added`, or `access_change`, `tenant`, and `error`; webhooks and message text are never
   logged).

If connecting a channel fails during OAuth, Tidegate redirects back to **Settings > Alerts** with
a reason: `cancelled` (declined in Slack), `expired` (> 10 minutes, already completed, mismatched
browser cookie, or signed out), `forbidden` (no longer an admin), or `off`. Other failures (such
as token exchange errors) show `The channel wasn't added` (`502`); check the request log for
`invalid_client_id`, `bad_client_secret`, or `bad_redirect_uri` to catch misconfigured `SLACK_*`
variables or redirect URLs.

### GitHub jobs aren't metered

Tidegate's GitHub App (DESIGN.md, "GitHub Actions") ingests GitHub job webhooks and processes them
on every replica: reserving minutes, cancelling denied runs, and counting finished jobs. If
**Settings > GitHub** shows failed or missing jobs:

1. **Is the App enabled?** `curl -s "$PUBLIC_ORIGIN/features"` should return `"githubApp": "<slug>"`.
   `null` means the `GITHUB_APP_*` variables aren't set ([deploy.md](deploy.md#the-github-app))
   and `/github/webhook` returns `404`.
2. **Are webhooks arriving?** Check `POST /github/webhook` in logs: `202` = job/run accepted,
   `204` = ping or ignored event, `401` = signature mismatch against `GITHUB_APP_WEBHOOK_SECRET`,
   `400` = invalid payload, `503` = turned away for load ([above](#calls-turned-away-for-load)). If
   no lines appear, inspect **Recent Deliveries** in the GitHub App's
   **Advanced** settings to check reachability. GitHub doesn't auto-retry failed webhooks, so use
   **Redeliver** (idempotent on already-received events).
3. **Is the installation connected?** Run [GitHub connections](#github-connections). Webhooks for
   unconnected installations are accepted and ignored. If `uninstalled` is set, the App was removed
   from GitHub; reinstalling creates a new installation ID that an admin must connect again.
4. **What happened to the job?** Run [GitHub jobs](#github-jobs) and check `outcome` / `reason`:

| Job state                                                | Cause                                                                                                                                        | Fix                                                                                                                        |
| -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `skipped`, `unpriced`                                    | Custom larger-runner label has no mapped meter                                                                                               | Admin maps the label on **Settings > GitHub**                                                                              |
| `skipped`, `free` or `self-hosted`                       | Public-repo standard runner or self-hosted runner (unbilled by GitHub)                                                                       | Expected unless the org opts in via connection settings                                                                    |
| `skipped`, `meter-missing` or `unpriceable`              | Target meter is missing, or unpriced while covered by a dollar budget                                                                        | Define or price the meter on **Settings > Meters**                                                                         |
| `skipped`, `never-ran`                                   | Job cancelled or skipped before starting on a runner                                                                                         | Expected (0 billable minutes)                                                                                              |
| `covered`                                                | `attunehq/tidegate-action` already reserved the job's planned minutes or more, on the same meter, app, environment, and labels               | Expected; `settled` is set once the job completes and all its minutes are counted                                          |
| `denied`, `cancelled_at` set, `due` 5 minutes later      | The run was cancelled and has 5 minutes to clean up before it is force-cancelled                                                             | Expected; `due` clears if the job completes first                                                                          |
| `denied`, `settled`                                      | The denied job completed and the minutes it ran are counted                                                                                  | Expected; they can put a budget over its limit                                                                             |
| `due` set, `tries` climbing, `last_error` set            | Retrying with backoff (5s → doubling up to 5m, 80 attempts max, about 6 hours). **Settings > GitHub** counts the job as failed from the 10th | Check `last_error` (GitHub unreachable, token rejected, or DB error); fixing it lets the next retry succeed                |
| `due` set, `denied`, `last_error` shows a cancel error   | GitHub rejected the cancellation (e.g., `403` after Actions write permission removed, or from a rate limit)                                  | Restore App permissions on GitHub; the run continues until a retry succeeds, and its minutes are counted once it completes |
| `due` set, `denied`, `last_error` shows a `409`          | GitHub couldn't force-cancel the run as it stands, usually because it is already over and its completion was lost                            | Redeliver the completion from the GitHub App's **Advanced** settings; otherwise the next retry can succeed                 |
| `due` null, `last_error` set, not `settled`              | Exhausted 80 attempts                                                                                                                        | Fix underlying cause, then [Retry a GitHub job](#retry-a-github-job). The job's completion also starts its attempts over   |
| `settled`, `last_error` says minutes couldn't be counted | The job's meter was deleted, or left unpriced under a dollar budget, before the job completed                                                | Define or price the meter, then [Retry a GitHub job](#retry-a-github-job)                                                  |

Logs mirror these states: `A GitHub job's step failed` (retrying), `A GitHub job's step failed
for the last time` (gave up), and `GitHub couldn't be asked who owns an installation` (`502`
during connection).

If an admin can't connect an installation, the error identifies which side to check:

- `404 InstallationNotFound`: the App isn't installed there (or was uninstalled), the installation
  is suspended, or the admin's linked GitHub account isn't an active member of that GitHub
  organization. The response is the same for each, so it never reveals that someone else's
  installation exists. Check the installation on GitHub (unsuspend it if needed) and which GitHub
  account the admin linked.
- `403 NotGitHubOwner`: the admin's linked GitHub account is a member of the GitHub organization
  but not an owner. One of its owners has to connect it.

### Spend numbers look wrong

The Spend and Budgets pages query the exact same tables as the SQL below. Narrow down the issue:

- **Spend looks too high:** unsettled reservations count at their estimates. Run
  [Unsettled reservations](#unsettled-reservations) and
  [Estimates against actuals](#estimates-against-actuals) to check estimate inflation.
- **Spend is lower than the vendor invoice:** Tidegate only tracks calls services report to it.
  Compare [Spend by app, environment, and meter](#spend-by-app-environment-and-meter) against the
  vendor's usage report for the same window to spot uninstrumented callers or low settlements.
- **Spend shows under the wrong app or environment:** attribution comes strictly from the API key.
  Verify which key the service is using ([Key refused](#key-refused)).
- **Dollar totals are missing:** usage recorded before a meter's first price has no dollar value
  and displays as unpriced units. Add an earlier price on **Settings > Meters**.
- **A new budget shows zero spend:** unanchored budgets start counting at their next reservation
  (never retroactively). Anchored budgets backfill current-window spend synchronously on creation,
  with reconciliation picking up any failed pass ~10 seconds later. Archiving a budget halts
  backfill, and restoring it does not resume it.
- **Creating a budget hits a lock timeout (`500`):** creation briefly waits (1–2 ms) on active
  reservations so none slip past its initial backfill. Under extreme single-tenant write load this
  can time out; simply retry.
- **A price update hasn't reflected in a budget:** price changes synchronously recalculate affected
  dollar budgets, with reconciliation catching any racing reservations within ~10s. Check
  [Charges against their lines](#charges-against-their-lines) for any lag.
- **Budget spend disagrees with charges:** [Spend against its charges](#spend-against-its-charges)
  must always return zero rows. Any returned row is a Tidegate bug: file it with the output and
  never hand-edit `spend`.

## Diagnostic queries

Run these in a read-only `psql` session (see [Orientation](#orientation)), or save to a file and
run `psql "$DATABASE_URL" -f file.sql`. Pass `psql` formatting flags first (`--csv`, `-x` for
expanded output, `-At` for bare values). All timestamps are stored as epoch milliseconds and
converted to UTC in the queries. Tidegate's test suite executes every `sql` block below against
the live schema to guarantee they stay accurate. Never include `api_keys.hash` or `sessions.hash`
in shared output.

#### Budgets against their limits

Current-window spend vs. limit for every budget, highest percentage first. Split budgets show one
row per active split value against the full limit. Unanchored budgets with no spend have no active
window yet. `unit` is either `units` (meter units) or `microdollars`.

```sql
-- Each budget's spend in its current window, against its limit. Windows repeat back to back from
-- the budget's anchor, or its first reservation; month windows clamp to the month's last day
-- (crates/domain/src/rules/windows.rs).
WITH b AS (
  SELECT tenant_id, id, app_id, environment, limit_quantity,
         CASE WHEN meter_id IS NULL THEN 'microdollars' ELSE 'units' END AS unit,
         (window_length->>'milliseconds')::bigint AS length_ms,
         (window_length->>'count')::int AS length_months,
         coalesce(anchor, first_charged_at) AS anchor_ms,
         timestamp 'epoch' + coalesce(anchor, first_charged_at) * interval '1 millisecond' AS anchor_utc,
         now() AT TIME ZONE 'UTC' AS now_utc,
         (extract(epoch FROM now()) * 1000)::bigint AS now_ms
  FROM budgets
), months AS (
  SELECT b.*, floor(((extract(year FROM now_utc) - extract(year FROM anchor_utc)) * 12
                     + extract(month FROM now_utc) - extract(month FROM anchor_utc))
                    / length_months)::int AS k
  FROM b
), current_window AS (
  SELECT months.*, CASE
    WHEN anchor_ms IS NULL THEN NULL
    WHEN length_ms IS NOT NULL THEN
      anchor_ms + floor((now_ms - anchor_ms)::numeric / length_ms)::bigint * length_ms
    WHEN anchor_utc + make_interval(months => k * length_months) > now_utc THEN
      (extract(epoch FROM anchor_utc + make_interval(months => (k - 1) * length_months)) * 1000)::bigint
    ELSE
      (extract(epoch FROM anchor_utc + make_interval(months => k * length_months)) * 1000)::bigint
  END AS window_start
  FROM months
)
SELECT w.tenant_id, w.id AS budget, w.app_id AS app, w.environment, s.split,
       w.unit, coalesce(s.quantity, 0) AS spent, w.limit_quantity AS "limit",
       round(100.0 * coalesce(s.quantity, 0) / nullif(w.limit_quantity, 0), 1) AS percent,
       timestamp 'epoch' + w.window_start * interval '1 millisecond' AS window_start_utc
FROM current_window w
LEFT JOIN spend s ON (s.tenant_id, s.budget_id, s.window_start) = (w.tenant_id, w.id, w.window_start)
ORDER BY percent DESC NULLS LAST, budget, s.split;
```

#### A budget's definition and recent windows

```sql
SELECT b.id, CASE WHEN b.meter_id IS NULL THEN 'microdollars' ELSE 'units' END AS unit,
       coalesce(b.meter_id, (SELECT string_agg(bm.meter_id, ', ' ORDER BY bm.meter_id)
                             FROM budget_meters bm
                             WHERE (bm.tenant_id, bm.budget_id) = (b.tenant_id, b.id))) AS meters,
       b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
       b.window_length, to_timestamp(b.anchor / 1000) AS anchor,
       to_timestamp(b.first_charged_at / 1000) AS first_charged,
       to_timestamp(s.window_start / 1000) AS window_start, s.split, s.quantity
FROM budgets b
LEFT JOIN spend s ON (s.tenant_id, s.budget_id) = (b.tenant_id, b.id)
WHERE b.id = '<budget>'
ORDER BY s.window_start DESC
LIMIT 20;
```

#### Spend by app, environment, and meter

Past 24 hours by reservation timestamp, using actual quantities where settled.

```sql
SELECT r.tenant_id, r.app_id AS app, r.environment, l.meter_id AS meter,
       count(*) AS reservations, sum(coalesce(l.actual, l.estimate)) AS units,
       count(*) FILTER (WHERE r.settled_at IS NULL) AS unsettled
FROM reservations r
JOIN reservation_lines l ON (l.tenant_id, l.reservation_id) = (r.tenant_id, r.id)
WHERE r.reserved_at >= (extract(epoch FROM now() - interval '24 hours') * 1000)::bigint
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4;
```

#### Reservations per 10 minutes

Reservation rate per app and environment over the past 6 hours, useful for spotting a runaway loop
or a caller that went silent.

```sql
SELECT to_timestamp(floor(reserved_at / 600000.0) * 600) AS at, app_id AS app, environment,
       count(*) AS reservations
FROM reservations
WHERE reserved_at >= (extract(epoch FROM now() - interval '6 hours') * 1000)::bigint
GROUP BY 1, 2, 3
ORDER BY 1 DESC, 2, 3;
```

#### Unsettled reservations

Reservations older than an hour that haven't settled yet and are still counted at their estimates.

```sql
SELECT tenant_id, app_id AS app, environment, count(*) AS unsettled,
       to_timestamp(min(reserved_at) / 1000) AS oldest, to_timestamp(max(reserved_at) / 1000) AS newest
FROM reservations
WHERE settled_at IS NULL
  AND reserved_at < (extract(epoch FROM now() - interval '1 hour') * 1000)::bigint
GROUP BY 1, 2, 3
ORDER BY unsettled DESC;
```

#### Estimates against actuals

Settled reservations over the past 7 days, grouped by meter. A ratio far below 1 indicates heavy
over-estimation, meaning unsettled reservations fill budgets prematurely.

```sql
SELECT l.meter_id AS meter, count(*) AS settled, sum(l.estimate) AS estimated,
       sum(l.actual) AS actual, round(sum(l.actual)::numeric / nullif(sum(l.estimate), 0), 2) AS ratio
FROM reservations r
JOIN reservation_lines l ON (l.tenant_id, l.reservation_id) = (r.tenant_id, r.id)
WHERE r.settled_at IS NOT NULL
  AND r.reserved_at >= (extract(epoch FROM now() - interval '7 days') * 1000)::bigint
GROUP BY 1
ORDER BY 1;
```

#### One reservation

Line items and charged budgets for a single reservation.

```sql
SELECT r.id, r.app_id, r.environment, r.labels,
       to_timestamp(r.reserved_at / 1000.0) AS reserved, to_timestamp(r.settled_at / 1000.0) AS settled,
       l.meter_id, l.estimate, l.actual,
       (SELECT string_agg(c.budget_id, ', ' ORDER BY c.budget_id) FROM charges c
        WHERE (c.tenant_id, c.reservation_id, c.meter_id) = (l.tenant_id, l.reservation_id, l.meter_id)) AS budgets
FROM reservations r
JOIN reservation_lines l ON (l.tenant_id, l.reservation_id) = (r.tenant_id, r.id)
WHERE r.id = '<reservation id>';
```

#### Keys

All active keys and their last-used timestamps. Usage is recorded once per minute per key (even
for `403` role refusals), so `last_used` can trail the latest request by up to a minute.

```sql
SELECT tenant_id, id, name, role, app_id AS app, environment,
       to_timestamp(created_at / 1000) AS created, to_timestamp(last_used_at / 1000) AS last_used
FROM api_keys
ORDER BY tenant_id, last_used_at DESC NULLS LAST;
```

#### Key history

Recent key creations and revocations, newest first. Revoked keys are deleted from `api_keys` and
exist only here.

```sql
SELECT c.tenant_id, to_timestamp(c.at / 1000) AS at, c.change->>'_tag' AS change,
       c.change->'key'->>'id' AS key_id, c.change->'key'->>'name' AS name,
       c.change->'key'->>'app' AS app, c.change->'key'->>'environment' AS environment,
       coalesce(p.email, c.actor->>'user', 'key ' || (c.actor->>'key')) AS by
FROM changes c
LEFT JOIN people p ON p.id = c.actor->>'user'
WHERE c.change->>'_tag' IN ('KeyCreated', 'KeyRevoked')
ORDER BY c.at DESC
LIMIT 30;
```

#### Budget history

Recent budget definitions, removals, limit updates, and status changes, newest first.

```sql
SELECT c.tenant_id, to_timestamp(c.at / 1000) AS at, c.change->>'_tag' AS change,
       coalesce(c.change->'budget'->>'id', c.change->>'budget') AS budget,
       c.change->>'before' AS before, c.change->>'after' AS after,
       coalesce(p.email, c.actor->>'user', 'key ' || (c.actor->>'key')) AS by
FROM changes c
LEFT JOIN people p ON p.id = c.actor->>'user'
WHERE c.change->>'_tag' IN ('BudgetDefined', 'BudgetRemoved', 'LimitChanged', 'BudgetStatusChanged')
ORDER BY c.at DESC
LIMIT 30;
```

#### Spend against its charges

Every `spend` row must match the sum of its `charges` rows; every write updates both atomically.
Expect zero rows.

```sql
-- Each budget's spend in each window, against what its charges add up to. Expect no rows.
SELECT s.tenant_id, s.budget_id, to_timestamp(s.window_start / 1000) AS window_start, s.split,
       s.quantity, coalesce(sum(c.amount), 0) AS from_charges
FROM spend s
LEFT JOIN charges c ON (c.tenant_id, c.budget_id, c.window_start, c.split)
                     = (s.tenant_id, s.budget_id, s.window_start, s.split)
GROUP BY s.tenant_id, s.budget_id, s.window_start, s.split, s.quantity
HAVING s.quantity <> coalesce(sum(c.amount), 0);
```

#### Charges against their lines

Every charge should match its underlying reservation line: the line's quantity (actual or
estimated) for unit budgets, or its cost at the reservation-time organization or list price (rounded
up to the micro-dollar, applying any matching price tier via `price_step`, schema 21) for dollar
budgets. Reconciliation fixes any racing writes or price updates in
active windows within ~10 seconds (or during the daily audit). Expect mismatches only in closed
windows after a retroactive price change (closed windows are not repriced). Persistent mismatches
in an active window mean reconciliation is failing; check logs for `The reconciling job's pass
failed`. `price = false` flags dollar-budget lines from before a meter's first price, which
reconciliation skips and logs.

```sql
-- Each charge whose amount differs from what its line adds now, newest window first.
SELECT c.tenant_id, c.budget_id, to_timestamp(c.window_start / 1000) AS window_start,
       c.reservation_id, c.meter_id, c.amount,
       CASE WHEN b.meter_id IS NOT NULL THEN coalesce(l.actual, l.estimate)
            ELSE div(coalesce(l.actual, l.estimate)::numeric * p.microdollars + p.units - 1,
                     p.units)
       END AS from_line,
       p.units IS NOT NULL OR b.meter_id IS NOT NULL AS price
FROM charges c
JOIN budgets b ON (b.tenant_id, b.id) = (c.tenant_id, c.budget_id)
JOIN reservation_lines l ON (l.tenant_id, l.reservation_id, l.meter_id)
                          = (c.tenant_id, c.reservation_id, c.meter_id)
JOIN reservations r ON (r.tenant_id, r.id) = (c.tenant_id, c.reservation_id)
LEFT JOIN LATERAL (
  SELECT coalesce(tier_microdollars[s.step], microdollars) AS microdollars,
         coalesce(tier_units[s.step], units) AS units
  FROM tenant_prices
  CROSS JOIN LATERAL (
    SELECT price_step(c.tenant_id, c.reservation_id, c.meter_id, r.reserved_at) AS step
  ) s
  WHERE tenant_id = c.tenant_id AND meter_id = c.meter_id AND starts_at <= r.reserved_at
  ORDER BY starts_at DESC LIMIT 1
) p ON b.meter_id IS NULL
WHERE c.amount IS DISTINCT FROM CASE
        WHEN b.meter_id IS NOT NULL THEN coalesce(l.actual, l.estimate)
        ELSE div(coalesce(l.actual, l.estimate)::numeric * p.microdollars + p.units - 1, p.units)
      END
ORDER BY c.window_start DESC
LIMIT 50;
```

#### Spend against its lines

Same invariant as [Spend against its charges](#spend-against-its-charges), computed directly from
reservation lines and prices (including any applicable price tier via `price_step`, schema 21). It
may also flag closed windows affected by retroactive price updates. `unpriced_lines`
counts dollar-budget lines lacking a price (should always be 0).

```sql
-- Each budget's spend in each window, against its lines priced as reserved. Expect no rows.
WITH charged AS (
  SELECT s.tenant_id, s.budget_id, s.window_start, s.split, s.quantity,
         coalesce(sum(CASE
           WHEN b.meter_id IS NOT NULL THEN coalesce(l.actual, l.estimate)
           ELSE div(coalesce(l.actual, l.estimate)::numeric * p.microdollars + p.units - 1, p.units)
         END), 0) AS from_lines,
         count(*) FILTER (WHERE b.meter_id IS NULL AND c.reservation_id IS NOT NULL
                            AND p.units IS NULL) AS unpriced_lines
  FROM spend s
  JOIN budgets b ON (b.tenant_id, b.id) = (s.tenant_id, s.budget_id)
  LEFT JOIN charges c ON (c.tenant_id, c.budget_id, c.window_start, c.split)
                       = (s.tenant_id, s.budget_id, s.window_start, s.split)
  LEFT JOIN reservation_lines l ON (l.tenant_id, l.reservation_id, l.meter_id)
                                 = (c.tenant_id, c.reservation_id, c.meter_id)
  LEFT JOIN reservations r ON (r.tenant_id, r.id) = (c.tenant_id, c.reservation_id)
  LEFT JOIN LATERAL (
    SELECT coalesce(tier_microdollars[s.step], microdollars) AS microdollars,
           coalesce(tier_units[s.step], units) AS units
    FROM tenant_prices
    CROSS JOIN LATERAL (
      SELECT price_step(c.tenant_id, c.reservation_id, c.meter_id, r.reserved_at) AS step
    ) s
    WHERE tenant_id = c.tenant_id AND meter_id = c.meter_id AND starts_at <= r.reserved_at
    ORDER BY starts_at DESC LIMIT 1
  ) p ON true
  GROUP BY s.tenant_id, s.budget_id, s.window_start, s.split, s.quantity
)
SELECT tenant_id, budget_id, to_timestamp(window_start / 1000) AS window_start, split, quantity,
       from_lines, unpriced_lines
FROM charged
WHERE quantity <> from_lines OR unpriced_lines > 0;
```

#### Admins against their memberships

Each organization tracks cached `admins` and `last_change` counters to enforce the last-admin
invariant and sequence history entries. Expect zero rows.

```sql
-- Each organization whose counts differ from the rows they count. Expect no rows.
SELECT t.id, t.name, t.admins, a.admin_memberships, t.last_change, h.highest_change
FROM tenants t
CROSS JOIN LATERAL (SELECT count(*) AS admin_memberships FROM memberships m
                    WHERE m.tenant_id = t.id AND m.role = 'admin') a
CROSS JOIN LATERAL (SELECT coalesce(max(sequence), 0) AS highest_change FROM changes x
                    WHERE x.tenant_id = t.id) h
WHERE t.admins <> a.admin_memberships OR t.last_change <> h.highest_change;
```

#### People and organizations

All organization members, their linked sign-in providers, and active session counts. Users who
have never signed in have no linked identity yet.

```sql
SELECT t.id AS organization, t.name, p.email, p.name AS person, m.role,
       (SELECT string_agg(i.provider, ', ' ORDER BY i.provider) FROM person_identities i
          WHERE i.person_id = p.id) AS signs_in_with,
       (SELECT count(*) FROM sessions s WHERE s.person_id = p.id
          AND s.expires_at > (extract(epoch FROM now()) * 1000)::bigint) AS live_sessions
FROM tenants t
LEFT JOIN memberships m ON m.tenant_id = t.id
LEFT JOIN people p ON p.id = m.person_id
ORDER BY t.name, p.email;
```

#### Budget alerts and who gets them

Configured alerts and recent firings per budget, followed by the org alert address and member
preferences. A `null` `setting` uses the role default (on for admins when no confirmed org address
exists; off for members).

```sql
SELECT a.tenant_id AS organization, a.budget_id AS budget, b.status, a.kind, a.percent,
       (SELECT string_agg(f.split::text || ' at ' || to_timestamp(f.fired_at / 1000)::text, '; '
                          ORDER BY f.fired_at)
        FROM alert_firings f
        WHERE (f.tenant_id, f.budget_id, f.kind, f.percent) = (a.tenant_id, a.budget_id, a.kind, a.percent)
       ) AS fired
FROM budget_alerts a
JOIN budgets b ON (b.tenant_id, b.id) = (a.tenant_id, a.budget_id)
WHERE a.tenant_id = '<organization>'
ORDER BY budget, a.kind, a.percent;
```

```sql
SELECT m.tenant_id AS organization, p.email, m.role, m.budget_alerts AS setting,
       EXISTS (SELECT 1 FROM person_identities i WHERE i.person_id = p.id) AS has_signed_in,
       a.address AS alert_address, a.confirmed_at IS NOT NULL AS address_confirmed
FROM memberships m
JOIN people p ON p.id = m.person_id
LEFT JOIN alert_addresses a ON a.tenant_id = m.tenant_id
WHERE m.tenant_id = '<organization>'
ORDER BY m.role, p.email;
```

#### Mail in the outbox

Last 50 emails, newest first (retained 7 days after completion). Never select `body` into shared
output; confirmation emails contain live confirmation links.

```sql
SELECT o.id, o.tenant_id AS organization, o.kind, o.recipient, o.attempts,
       to_timestamp(o.created_at / 1000) AS queued, to_timestamp(o.due_at / 1000) AS due,
       to_timestamp(o.sent_at / 1000) AS sent, to_timestamp(o.failed_at / 1000) AS given_up,
       o.last_error
FROM outbox o
ORDER BY o.created_at DESC
LIMIT 50;
```

#### Slack channels and posts

Connected Slack channels, their filters (`no_budgets` is a channel set to no budget alerts), whether
they get access changes, and any delivery problems, followed by the last 50 Slack posts (retained
7 days). Never select `webhook` into shared output: anyone holding it can post to
the channel.

```sql
SELECT c.tenant_id AS organization, c.workspace, c.channel, c.all_budgets, c.no_budgets,
       c.access_changes, c.problem,
       to_timestamp(c.added_at / 1000) AS added,
       ARRAY(SELECT b.budget_id FROM slack_channel_budgets b
             WHERE (b.tenant_id, b.workspace_id, b.channel_id) = (c.tenant_id, c.workspace_id, c.channel_id)) AS budgets,
       ARRAY(SELECT a.app_id FROM slack_channel_apps a
             WHERE (a.tenant_id, a.workspace_id, a.channel_id) = (c.tenant_id, c.workspace_id, c.channel_id)) AS apps
FROM slack_channels c
WHERE c.tenant_id = '<organization>'
ORDER BY c.workspace, c.channel;
```

```sql
SELECT o.id, o.tenant_id AS organization, c.channel, o.kind, o.attempts,
       to_timestamp(o.created_at / 1000) AS queued, to_timestamp(o.due_at / 1000) AS due,
       to_timestamp(o.sent_at / 1000) AS sent, to_timestamp(o.failed_at / 1000) AS given_up,
       o.last_error
FROM slack_outbox o
JOIN slack_channels c USING (tenant_id, workspace_id, channel_id)
ORDER BY o.created_at DESC
LIMIT 50;
```

#### GitHub connections

Connected GitHub App installations, their internal API keys, and settings.

```sql
SELECT i.tenant_id AS organization, i.id AS installation, i.account_login, i.account_kind,
       i.key_id, i.settings, to_timestamp(i.connected_at / 1000) AS connected,
       to_timestamp(i.uninstalled_at / 1000) AS uninstalled
FROM github_installations i
ORDER BY i.connected_at;
```

#### GitHub jobs

Last 50 GitHub Actions jobs received by the App, newest first (retained 7 days; DESIGN.md,
"GitHub Actions"). Look up a job's reservation in [One reservation](#one-reservation) using ID
`github-actions:<job>`. Minutes the App counted beside another caller's reservation, or for a job
that was denied or already over, are under an ID that starts with `github-actions:<job>:`.

```sql
SELECT j.tenant_id AS organization, j.installation_id AS installation, j.id AS job,
       j.run_id AS run, j.repository, j.name, j.labels, j.meter_id, j.outcome, j.reason,
       to_timestamp(j.cancelled_at / 1000) AS cancelled_at, j.force_cancelled, j.settled,
       j.tries, to_timestamp(j.due_at / 1000) AS due, j.last_error,
       to_timestamp(j.started_at / 1000) AS started,
       to_timestamp(j.completed_at / 1000) AS completed, to_timestamp(j.seen_at / 1000) AS seen
FROM github_jobs j
ORDER BY j.seen_at DESC
LIMIT 50;
```

#### What Postgres is doing

Active connections to Tidegate's database, longest-running transactions first. Replicas identify
themselves as `tidegate-<schema_version>` (e.g., `tidegate-17`); operator sessions show their
`PGAPPNAME`. Plain `tidegate` indicates a pre-schema-6 replica that must not be running.

```sql
SELECT pid, application_name, state, wait_event_type, wait_event,
       now() - xact_start AS in_transaction, now() - query_start AS in_query, left(query, 100) AS query
FROM pg_stat_activity
WHERE datname = current_database() AND pid <> pg_backend_pid()
ORDER BY xact_start NULLS LAST;
```

#### Sessions waiting on a lock

Blocked sessions alongside the sessions holding the locks they're waiting on.

```sql
SELECT waiting.pid, waiting.application_name, now() - waiting.query_start AS waiting_for,
       left(waiting.query, 80) AS query, holder.pid AS holder_pid,
       holder.application_name AS holder, holder.state AS holder_state,
       now() - holder.xact_start AS holder_in_transaction, left(holder.query, 80) AS holder_query
FROM pg_stat_activity waiting
JOIN LATERAL unnest(pg_blocking_pids(waiting.pid)) AS blocking(pid) ON true
JOIN pg_stat_activity holder ON holder.pid = blocking.pid
WHERE waiting.datname = current_database();
```

## Fixes

Always prefer the web app (`PUBLIC_ORIGIN`) or API over direct SQL: they validate invariants and
record audit history with the acting user. Admin privileges are required for configuration
changes. Connected MCP agents (`/mcp`) authorized by an admin can make the same changes except
managing people.

#### Restart the server

Rolling restarts (`kubectl rollout restart deployment/tidegate`) are safe at any time: old replicas
keep serving until replacements pass `/ready`. Restarting refreshes database connections and
environment variables.

#### Raise a budget's limit

In the web app, an admin opens the budget's row menu on the Budgets page and clicks **Change
limit**. The new limit takes effect on the next reservation and is logged in history. Agents can
use `set_budget_limit`, and manager keys can call
`PUT /tenants/<organization>/budgets/<budget>/limit` with `{"limit": <amount>}` (in meter units or
micro-dollars). Only the limit is editable; to change meters, scope, or windows, archive the
budget and create a new one.

#### Stop a budget's spend now

Freeze the budget to block all matching reservations immediately regardless of spend: click
**Freeze budget** in its row menu, call `set_budget_status` (`frozen`) via an agent, or send
`PUT /tenants/<organization>/budgets/<budget>/status` with `{"status": "frozen"}` using a manager
key. Send `{"status": "active"}` to unfreeze.

#### Replace a service's key

Revoked keys are permanently deleted and cannot be restored. To issue a replacement:

1. Have an admin create a new key on **Settings > Keys** with the same app, environment, and role
   (check [Keys](#keys) or [Key history](#key-history) if unsure). Copy the secret immediately; it's
   shown only once.
2. Put the secret straight into the caller's secret store (never in chat or scratch files) and
   restart the caller if it only reads secrets on startup.
3. Verify the new key shows up in [key lookup](#key-refused) with an updating `last_used`
   timestamp (within a minute of its first request), then revoke any old keys.

#### Add a person, or make the organization

Admins invite users on **Settings > People** by email (Google sign-in) or, if configured, by
GitHub username (bound to their numeric GitHub ID so username changes don't break access). Create
the organization once with its initial admin using `create-organization` (prints its ID,
`org_default`). An email must be a Gmail address or belong to a Google Workspace account, because
Tidegate matches a Google account to an email only when Google can confirm who holds it:

```sh
tidegate create-organization "<name>" <admin email>
tidegate create-organization "<name>" @<GitHub username>
```

Creating the org with a `@<GitHub username>` admin queries GitHub's API and therefore requires
the full server environment (`GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET`). Because Tidegate
holds a single organization, `create-organization` refuses once the org exists; to add another
admin when locked out, see
[Give the organization back an admin](#give-the-organization-back-an-admin).

To inspect the organization (ID, name, admin emails, member count, and UTC monthly request count
as tab-separated field/value lines):

```sh
tidegate show-organization
```

#### Erase a person

For user erasure requests, `erase-person` replaces the user's name, email, and Google ID with
placeholders, terminates sessions, unlinks Google/GitHub identities, and scrubs their name and
email from the organization's history. It refuses if the user is still a member (have them leave
or be removed first). Erasure is irreversible (though database backups retain deleted data until
expiration). Verify the request from the user's email on file before running:

```sh
tidegate erase-person --yes <email>
```

Without `--yes`, it dry-runs and prints what it would do.

#### Give the organization back an admin

Because Tidegate prevents removing the last admin, this is only needed if every admin is locked
out of their sign-in provider. This is the one recovery step performed in SQL and is not recorded
in audit history. With authorization from the organization's owner, grant admin access to a
lowercase Gmail or Google Workspace email in a read-write `psql` session:

```sh
psql "$DATABASE_URL" -c "
WITH person AS (
  INSERT INTO people (id, email, name, created_at)
  VALUES ('user_' || replace(gen_random_uuid()::text, '-', ''), '<email>', NULL,
          (extract(epoch FROM now()) * 1000)::bigint)
  ON CONFLICT (email) DO UPDATE SET email = excluded.email
  RETURNING id
), was AS (
  SELECT m.role FROM memberships m, person p
  WHERE m.tenant_id = '<organization>' AND m.person_id = p.id
), made AS (
  INSERT INTO memberships (tenant_id, person_id, role)
  SELECT '<organization>', id, 'admin' FROM person
  ON CONFLICT (tenant_id, person_id) DO UPDATE SET role = 'admin'
  RETURNING person_id
)
UPDATE tenants SET admins = admins + 1
WHERE id = '<organization>' AND EXISTS (SELECT 1 FROM made)
  AND NOT EXISTS (SELECT 1 FROM was WHERE role = 'admin')"
```

Expect `UPDATE 1` (or `UPDATE 0` if they were already an admin). Keeping `tenants.admins` in sync
lets the new admin remove locked-out admins afterward; verify
[Admins against their memberships](#admins-against-their-memberships) returns zero rows.

#### End a session that holds a lock

If [Sessions waiting on a lock](#sessions-waiting-on-a-lock) shows a non-Tidegate blocker (not
matching `tidegate-<n>`, such as an idle operator `psql` session in an open transaction),
terminate it:

```sh
psql "$DATABASE_URL" -c "SELECT pg_terminate_backend(<holder_pid>)"
```

Never terminate `tidegate-<n>` sessions manually; they time out and release locks on their own
within 5 seconds.

#### Retry a GitHub job

Once the underlying cause for a failed GitHub App job is fixed, reset its `due_at` and retry
counter in a read-write `psql` session so a replica picks it up within seconds. Steps are
idempotent and never double-count spend:

```sh
psql "$DATABASE_URL" -c "
UPDATE github_jobs SET due_at = (extract(epoch FROM now()) * 1000)::bigint, tries = 0,
       settled = false
WHERE tenant_id = '<organization>' AND id = <job> AND due_at IS NULL AND last_error IS NOT NULL"
```

Expect `UPDATE 1`. Drop the `tenant_id` and `id` predicates to retry all failed jobs.

#### Deploy, roll back, rotate a secret, restore the database

See [deploy.md](deploy.md): **Processes** and **Migration notes** for migrations and rollback rules, **Environment** for
secret rotation (deploy the new value, restart replicas, then revoke the old credential), and
**Database** for backup restores.

## What not to do

- **Don't edit budgets, keys, or spend in SQL.** Direct SQL bypasses validation and audit history,
  and breaks the `spend = sum(charges)` invariant. Stick to the explicit SQL recovery commands
  above.
- **Don't blindly raise a budget limit to clear `429`s.** Confirm spend is legitimate first: a
  budget denying a runaway loop is doing its job.
- **Don't add replicas to fix database slowness.** Latency bottlenecks live in Postgres, not the
  Rust server. Contending reservations serialize on spend rows regardless of replica count, and
  extra replicas add `DATABASE_POOL_SIZE` connections each.
- **Don't run migrations manually or edit `schema_migrations`.** Always use `tidegate migrate`,
  which runs each version transactionally.
- **Don't restore backups directly over the live database.** Restore into a new instance, verify
  it, then cut over `DATABASE_URL` (remembering that data after the restore point is lost).
- **Don't print API key secrets or token hashes.** Look keys up via SHA-256 hash without printing
  secrets, and never paste secrets into tickets or chat.
- **Don't leave a read-write `psql` session sitting in an open transaction.** Held row locks will
  cause live Tidegate writes to time out with `500`.
