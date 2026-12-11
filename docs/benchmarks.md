# Benchmarks

This document covers Tidegate's latency, bottlenecks, and throughput limits, measured with
`crates/bench` (`tidegate-bench`) and `tools/bench.sh`. The harness simulates a realistic
multi-tenant SaaS workload: hundreds of organizations of varying sizes with heavily skewed traffic
hitting multiple replicas at once. See [Results](#results) for the latest numbers and deployment
takeaways; re-run the suite after changes to the store, schema, or connection pool.

## Running it

Requires Docker allocated at least 8 CPUs and 8 GiB of RAM (Colima's default macOS VM is enough).
Everything else builds inside the benchmark containers.

```sh
tools/bench.sh up      # start Postgres, migrate, seed 1.5M reservations, and start replicas
tools/bench.sh run     # run the benchmark matrix (JSONL output in target/bench/results.jsonl)
tools/bench.sh down    # tear everything down, including the database
```

`up` takes ~25 minutes (almost all of it seeding 1.5 million reservations), and `run` takes ~1
hour. Tune the workload via environment variables (see `tools/bench.sh` for defaults): `ORGS` and
`HISTORY` for seeding; `REPLICAS` for replica count; and `DELAYS`, `COMMIT_US`, `SKEW`,
`SCENARIOS` (with per-scenario concurrency like `saas:16,64`, or global `CONCURRENCIES`), and
`SECONDS_EACH` for runs. Use `tools/bench.sh servers` to rebuild, migrate, and restart replicas
against an already seeded database.

## What it runs

- **Postgres 17 sized like a small AWS RDS instance** (`db.t4g.small`: 2 vCPUs, 2 GiB RAM, with
  matching `shared_buffers`, `work_mem`, and `max_connections`) and `pg_stat_statements` tracking
  planning time. `tc netem` injects `DELAYS` ms onto outgoing Postgres packets to model VPC
  round-trip latency (1 ms same-AZ, 2.5 ms cross-AZ), and `commit_delay` adds `COMMIT_US`
  (1,000 µs) to writes to model RDS storage flush latency (roughly 10× slower than a laptop SSD).
  Unlike a burstable RDS instance, the container never runs out of CPU credits (see
  [Results](#results)).
- **`REPLICAS` servers** (default 2), each capped at 1 CPU with the default 10-connection pool,
  request logging, and reconciliation enabled. Before runs start, reconciliation audits for the
  top `QUIET_JOB` (30) busiest orgs are deferred so a heavy pass doesn't skew whichever random
  scenario it overlaps; all other budgets reconcile normally.
- **Seed data (`tidegate-bench seed`):** `ORGS` organizations (default 200), each with 1–4 apps
  (each having a `production` key, plus a `staging` key for the first app), an org-level key,
  3–8 priced meters, 3–8 unit budgets per meter (org monthly/daily, app monthly, batch-job daily,
  and per-customer splits on half of the meters), and two cross-meter dollar budgets (org-wide and
  first app). It then seeds `HISTORY` settled reservations (default 1.5 million) across the past
  30 days following the same Zipf skew as live load, with unreachable limits so every reservation
  executes the full grant path.
- **Load generator (`tidegate-bench run`):** closed-loop workers distributed across replicas,
  sending their next request immediately after receiving each response following a warm-up.
  Target organizations follow a Zipf distribution (`SKEW`, default 1): out of 200 orgs, the busiest
  receives 17% of traffic and the top 10 receive 50%. Each reservation charges one meter with
  customer and job labels, touching 4–7 budgets.

| Scenario         | Workload per worker                                                                                                            |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `saas`           | Mixed traffic: 80% reserve-then-settle; 20% reading a single budget, listing budgets, listing meters, or a 30-day spend report |
| `reserve-settle` | Reserve followed by settle                                                                                                     |
| `reserve`        | Reservations only                                                                                                              |
| `reserve-hot`    | Maximum contention: every reservation hits the exact same spend rows (busiest org, one meter, one customer)                    |
| `budget`         | `GET /budgets/{id}`                                                                                                            |
| `budgets`        | `GET /budgets`                                                                                                                 |
| `meters`         | `GET /meters` (key lookup + minimal read; baseline authenticated endpoint cost)                                                |
| `spend-month`    | `POST /spend` (30-day breakdown by day, app, and meter)                                                                        |
| `health`         | `GET /health` (pure HTTP stack overhead)                                                                                       |
| `idle`           | No client traffic (measures background reconciliation cost alone)                                                              |

Each run captures per-operation throughput, latency percentiles, status counts, container CPU per
request for both Tidegate and Postgres, Postgres transaction/WAL volume per request, and the
slowest SQL statements with planning, execution, and buffer stats.

## Results

The latest numbers are in [Single-round-trip verified cache and HTTP hot path](#single-round-trip-verified-cache-and-http-hot-path)
(December 9, 2026). The sections before it preserve the original December 3 baseline and the
December 4 single-statement commit milestone on the same 200-organization, 1.5M-reservation harness.

### Baseline (December 3, 2026)

Measured December 3, 2026 on schema 6 (after removing per-tenant locks). Multi-org runs were
re-captured after fixing a generator bug that had concentrated skewed traffic onto a single org
and spread uniform traffic across only 25 of 200 orgs. Subsequent changes (counting in-flight
reservations on budget creation and running the admission gate on every tenant call) moved
single-caller reservation latency from 11.6 ms to 13.0 ms. Baseline parameters: 200 orgs, 7,344
budgets, 1.5M reservations, 2 replicas, 1 ms RTT, 1 ms commit delay unless noted. Throughput is
measured in **settled reservations/sec** (each = 1 reserve + 1 settle); latencies are p50 / p99.

**The Rust server is not the bottleneck.** A replica uses 0.004 ms CPU on `/health` (209,000
req/s across two cores), 0.09–0.3 ms on typical API calls (0.2 ms per reservation, 0.3 ms for
listing budgets), and 1.1 ms for a 30-day spend report. Across every ledger workload, the server
replicas stayed mostly idle.

**Postgres CPU and network round trips are the bottleneck.**

| Call         | Postgres CPU | Latency (p50 / p99)         | Max throughput (2 replicas) |
| ------------ | ------------ | --------------------------- | --------------------------- |
| reserve      | ~1.1 ms      | 11.6 / 14.8 ms (1 caller)   | see below                   |
| settle       | ~1.1 ms      | 6.7 / 8.6 ms (1 caller)     | see below                   |
| budget       | 0.5 ms       | 10.3 / 11.7 ms (16 callers) | 1,820/sec                   |
| budgets      | 0.74 ms      | 9.2 / 14.0 ms (16 callers)  | 1,720/sec                   |
| meters       | 0.19 ms      | 4.3 / 6.1 ms (16 callers)   | 3,600/sec                   |
| 30-day spend | 1,400 ms     | 690 / 810 ms (1 caller)     | ~1.4/sec                    |

At the time of this baseline, a reservation required 6 DB round trips (pool ping, key lookup,
facts read, `BEGIN`, write, `COMMIT`) and a settlement required 3. Each extra millisecond of
network RTT adds directly to latency: from another AZ (2.5 ms RTT), reservation latency climbs to
19.3 ms and settlement to 10.4 ms. Peak read throughput is bounded by connection pool size (20
connections total), not Postgres CPU. Each reserve+settle pair generated 6–13 KB of WAL.

**Write throughput depends heavily on traffic distribution across tenants.**

| Traffic distribution                         | Settled/sec     | Postgres CPU |
| -------------------------------------------- | --------------- | ------------ |
| Uniform (`SKEW=0`)                           | 1,159           | 1.6 cores    |
| Skewed (`SKEW=1`, top org = 17%)             | 1,113           | 1.6 cores    |
| Skewed, cross-AZ (2.5 ms RTT)                | 540             | 1.3 cores    |
| Single organization                          | 168–181         | 0.9 cores    |
| Same spend rows (`reserve-hot`)              | 229 (unsettled) | 1.0 cores    |
| Mixed workload (`saas`, 64 callers), uniform | 966             | 1.5 cores    |
| Mixed workload, skewed                       | 586             | 1.9 cores    |
| Mixed workload, skewed, cross-AZ             | 413             | 1.5 cores    |

Across many organizations (even with Zipf skew), 2-core Postgres CPU sets the ceiling at ~1,100
settled reservations/sec; increasing concurrency from 16 to 64 to 256 callers pushes reservation
p50 from 10 ms to 30 ms to 116 ms at roughly flat throughput.

A single organization hits its own per-tenant ceiling of ~175 settled reservations/sec regardless
of replica count (188 on 1 replica, 176 on 2, 202 on 4) because every reservation locks the
org-wide budget spend rows from write through `COMMIT` (at least one RTT + commit flush). Extra
callers simply queue: p50 rises from 34 ms (16 callers) to 176 ms (64) to 725 ms (256). Under
skewed multi-tenant load at 1,100/sec, the busiest org's 17% share (~190/sec) arrives right at
that per-org ceiling. Without a load gate, waiting calls also monopolized the 10-connection pool
and starved other tenants, driving a 4.3 ms `/meters` read up to 114 ms (515 ms p99).

Mixed skewed traffic settled fewer reservations than uniform traffic while burning more Postgres
CPU because skewed spend reports more often hit the busiest orgs (pushing `/meters` to 27 ms p50
/ 112 ms p99).

**Spend reports are the most expensive operation.** A 30-day report for the busiest org (~255,000
monthly reservations) consumes 1.4 s of Postgres CPU. Four concurrent reports took 2.7 s p50 / 5 s
p99 (two timed out at 5 s), and mixed-workload reports hit 2.2–2.9 s p99 while competing for pool
slots and CPU with reservations.

**Reconciliation performance (before and after optimization).** Originally, reconciliation paged
quadratically: each page re-scanned from the start of the window, taking minutes over a 255k-line
monthly budget. Holding a long snapshot also prevented Postgres vacuum from reclaiming dead tuples
on hot spend rows, causing overlapping writes to read 40× more buffers. Visiting all 7,344 budgets
sequentially every 2 seconds took two hours per full cycle.

After fixing keyset pagination and switching to on-demand reconciliation plus daily audits
(DESIGN.md, "The reconciling job"), a backfill pass over the busiest org (300,000 reservations in
a 30-day window across 50 orgs / 7,300 budgets) dropped from 43–47 s to 2.1 s on a 5-meter budget,
and from 7 s to 1 s on a single-meter budget (60k lines). Price-only passes stayed at 1.2 s, and
idle ticks take ~2 ms reading a single index.

**Storage.** Each reservation uses ~3.8 KB including indexes, 75% of that in `charges` (5 rows per
reservation in this seed). Across 1.5M reservations (5.7 GB total), `charges_by_spend` alone took
1.6 GB.

**Deployment takeaways.** This benchmark gave Postgres 2 unrestricted cores, and mixed workloads
used 1.5–1.9 cores. A burstable RDS instance (which throttles to 20% CPU once credits exhaust)
would saturate far earlier under sustained load. Key production recommendations:

- Keep single-org bursts and spend reports from starving the pool, eliminate per-call connection
  pings, and commit reservation writes in a single statement without holding row locks across an
  extra round trip (all three implemented below).
- Run a non-burstable Postgres instance with RAM exceeding your working set.
- Place Tidegate replicas in the same availability zone as Postgres.

_(Note: After the baseline above was captured, Tidegate stopped pinging connections before every
call (cutting reservations to 5 RTTs and settlements to 2) and added the per-replica load gate
described in DESIGN.md, "Load".)_

### Single-statement reservation commits

Measured December 4, 2026 comparing `main` (with on-demand reconciliation) against schema 12's
single-statement reservation commit (DESIGN.md, "Concurrency") on the same seed, 2 replicas, 1 ms
RTT, and 1 ms commit delay. Anchored reservations (nearly all traffic) now take 3 round trips and
hold spend row locks only during the statement and commit (no extra round trip before `COMMIT`).
Settlements also skip rewriting unchanged spend rows. Ranges below span 20-second runs (two per
scenario including one post-`CHECKPOINT`, plus three for `saas`).

| Run                                            | Before      | After       |
| ---------------------------------------------- | ----------- | ----------- |
| Single org (`SKEW=20`), 16 callers (settled/s) | 191         | 236         |
| Single org, 64 callers                         | 169–185     | 238–249     |
| Single org, 256 callers                        | 185         | 274         |
| Same spend rows (`reserve-hot`), 16 callers    | 272         | 455         |
| Same spend rows, 64 callers                    | 261–264     | 469–474     |
| Multi-org (`SKEW=1`), 64 callers (settled/s)   | 1,051–1,185 | 1,538–1,558 |
| Multi-org, 256 callers                         | 1,188       | 1,619       |
| Mixed (`saas`), 64 callers (settled/s)         | 537–554     | 490–635     |

Single-org throughput increased by 25–50%, with 64-caller reservation p50 dropping from 150–166 ms
to ~113 ms. Hot-row contention throughput jumped 75%. Postgres CPU per request also dropped, from
0.60–0.66 ms to 0.47–0.57 ms across orgs, and from 2.0–2.4 ms to 1.7–2.0 ms on hot rows (less
time spent spinning on row locks). Multi-org throughput now tops out around ~1,550 settled
reservations/sec on 2 Postgres cores. Mixed workload numbers vary mainly with which busy orgs get
drawn for spend reports.

Post-`CHECKPOINT` WAL volume fell as well: 5.6 KB vs. 8.8 KB per hot reservation, and 4.5–4.8 KB
vs. 5.3–5.7 KB per settled reservation. (Without a fresh checkpoint, the faster build triggers
checkpoints sooner against the 1 GB `max_wal_size`, inflating apparent WAL to 11–34 KB/request due
to full-page writes.)

Single-org throughput still tops out around ~250 settled reservations/sec because each reservation
(and each spend-changing settlement) holds org-wide budget row locks through its ~1 ms WAL flush.
Pushing past that would require relaxing durability (`synchronous_commit`) or sharding spend rows,
which carry crash-recovery or read-path tradeoffs Tidegate intentionally avoids.

### Single-round-trip verified cache and HTTP hot path

Measured December 9, 2026 on `main` (`bcb51a8`, schema 23) using the same `tools/bench.sh` seed
(200 organizations, 7,344 budgets, 1,500,000 settled reservations, 7.5M charges, 2 replicas capped
at 1 CPU each, `db.t4g.small`-sized Postgres 17 with 2 CPUs and 2 GiB RAM, 15-second runs after a
5-second warm-up).

Warm reservations, settlements, budget state reads, and key-authenticated config reads now execute
in **1 Postgres round trip** (`1.00–1.04` transactions/request) using a per-replica verified cache
that re-checks `tenants.last_change`, `api_keys`, budget status/limits/`due_marks`, and guarded
`spend` updates atomically in Postgres (DESIGN.md, "Concurrency"). Clean connections are reused
through a brief shelf to avoid per-release `sqlx` `ping()` round trips, settlements materialize
per-meter prices once, and the HTTP layer enables `TCP_NODELAY`, single-pass bearer hashing,
zero-clone body reads, lock-free load-gate estimates, borrowing param decoding, and batched stdout
request logging.

**Same-AZ (1 ms RTT, 1 ms commit delay) vs. baseline:**

| Call                                    | Baseline (Dec 3)                           | Current (Dec 9)                                   | Postgres CPU     |
| --------------------------------------- | ------------------------------------------ | ------------------------------------------------- | ---------------- |
| `meters` (16 callers)                   | 3,600/s (4.3 / 6.1 ms p50/p99)             | **11,058/s** (1.41 / 1.79 / 1.99 ms p50/p95/p99)  | 0.053 ms/req     |
| `budget` (16 callers)                   | 1,820/s (10.3 / 11.7 ms p50/p99)           | **7,251/s** (1.43 / 1.81 ms p50/p95)              | 0.276 ms/req     |
| `budgets` (16 callers)                  | 1,720/s (9.2 / 14.0 ms p50/p99)            | **6,858/s** (1.79 / 2.48 ms p50/p95)              | 0.291 ms/req     |
| `reserve` (1 caller)                    | 11.6–13.0 ms p50                           | **4.73 / 11.42 / 13.01 ms** p50/p95/p99           | 1.03–1.44 ms/req |
| `reserve` (4 callers)                   | —                                          | **947/s** (3.95 / 6.47 / 9.58 ms p50/p95/p99)     | 0.834 ms/req     |
| `settle` (1 caller)                     | 6.7 / 8.6 ms p50/p99                       | **4.31 / 5.13 / 6.59 ms** p50/p95/p99             | 0.36 ms SQL exec |
| `reserve` (16 callers)                  | —                                          | **2,878/s** (3.72 / 15.62 / 32.75 ms p50/p95/p99) | 0.602 ms/req     |
| `reserve-settle` (16 callers)           | ~10 ms p50                                 | **1,478 settled/s** (3.83 / 3.79 ms p50)          | 0.603 ms/req     |
| `reserve-hot` (16 / 64 callers)         | 229/s (Dec 3), 455–474/s (Dec 4)           | **470 / 476/s**                                   | 1.31–1.37 ms/req |
| `saas` mixed (64 callers, skewed)       | 586 (Dec 3), 490–635 (Dec 4) settled/s     | **761 settled/s** (1,707 req/s total)             | 1.160 ms/req     |
| Single org (`SKEW=20`, 16 / 64 callers) | 168–181 (Dec 3), 236–249 (Dec 4) settled/s | **252 / 247 settled/s**                           | 1.62–1.97 ms/req |

At 4 callers (947 reservations/sec, 0.79 Postgres cores), the 3.95 ms median reservation breaks down
into 0.10 ms Rust server CPU, 0.68 ms Postgres SQL execution, 1.00 ms VPC round trip, and ~2.17 ms
for the durable WAL flush.

**Cross-AZ (2.5 ms RTT, 1 ms commit delay) vs. baseline:**

Collapsing 3–6 round trips to 1 round trip removes most of the cross-AZ throughput drop. Multi-org
`reserve-settle` at 64 callers now matches same-AZ throughput on 2 Postgres cores.

| Call                                  | Baseline (Dec 3, 2.5 ms RTT) | Current (Dec 9, 2.5 ms RTT)                     |
| ------------------------------------- | ---------------------------- | ----------------------------------------------- |
| `reserve` (1 caller)                  | 19.3 ms p50                  | **6.73–6.87 ms p50**                            |
| `settle` (1 caller)                   | 10.4 ms p50                  | **6.45 ms p50**                                 |
| `reserve-settle` (16 callers, skewed) | —                            | **1,377 settled/s** (5.22 / 5.14 ms p50)        |
| `reserve-settle` (64 callers, skewed) | 540 settled/s                | **1,508 settled/s** (2.8×)                      |
| `saas` mixed (64 callers, skewed)     | 413 settled/s                | **636 settled/s** (1.54×)                       |
| `meters` (16 callers)                 | —                            | **4,433/s** (3.52 / 4.55 / 5.12 ms p50/p95/p99) |
| `budget` / `budgets` (16 callers)     | —                            | **4,326 / 4,599/s** (3.70 / 3.37 ms p50)        |

**Co-located / zero artificial delay (0 ms RTT, `commit_delay=0`):**

With network delay and artificial commit delay disabled on the 1.5M-row container database, server
CPU stays at **0.02–0.10 ms/request** (0.045 ms/request per replica at 3,123 reserve+settle req/s)
and warm SQL execution time drops to **0.03–0.06 ms** for reads, **0.33 ms** for settlements, and
**0.60 ms** for reservations:

| Call (0 ms RTT, 0 µs commit delay)             | Throughput                    | Latency (p50 / p95 / p99)                                       |
| ---------------------------------------------- | ----------------------------- | --------------------------------------------------------------- |
| `meters` (1 / 16 callers)                      | 4,434 / 17,542 req/s          | 0.21 / 0.24 / 0.35 ms (1c); 0.88 / 1.11 / 2.24 ms (16c)         |
| `budget` (1 / 16 callers)                      | 6,529 / 30,047 req/s          | 0.14 / 0.24 / 0.28 ms (1c); 0.33 / 0.67 / 1.78 ms (16c)         |
| `budgets` (1 / 16 callers)                     | 1,755 / 5,664 req/s           | 0.56 / 0.73 / 0.87 ms (1c); 1.58 / 2.70 / 46.11 ms (16c)        |
| `reserve` (1 / 4 / 16 callers, container disk) | 309 / 1,349 / 2,839 req/s     | 2.96 / 2.76 / 2.10 ms p50 (0.60 ms SQL exec + ~2.2 ms VM fsync) |
| `reserve-settle` (16 callers, container disk)  | 1,562 settled/s (3,123 req/s) | 1.88 / 1.90 ms p50                                              |

On fast local storage (NVMe/tmpfs, where WAL fsync takes ~0.15 ms rather than ~2.2 ms on Colima's
virtual disk, 20 orgs, 10-connection pool), end-to-end warm reservations measure **0.58 ms p50 /
0.65 ms p95 / 0.91 ms p99** at 1 caller (1,690/s) and **0.57 ms p50 / 0.77 ms p95 / 0.96 ms p99**
at 4 callers (6,664/s), with warm settlements at **0.54 ms p50 / 0.69 ms p95** (4 callers).

**Remaining bottlenecks.** On single-budget reads (`GET /budgets/{id}`), Postgres re-planned the
array-parameterized query on most calls under `plan_cache_mode = auto` (0.22 ms plan vs. 0.04 ms
exec at 1 ms RTT), though throughput still reached 7,251/s (30,047/s at 0 ms RTT). On writes,
single-organization throughput remains bounded at ~250 settled reservations/sec by durable WAL
flushes while holding org-wide budget spend rows, and 30-day spend reports remain the dominant CPU
consumer in mixed workloads (~500–700 ms per report on 1.5M rows).

### Spend report SQL and key-verified metadata

Measured December 11, 2026 comparing `main` (`e561529`) against the combined spend report query and
key-verified metadata path on the 200-organization, 1.5M-reservation (2.26M-line) `tidegate-bench`
seed (Zipf 1.0, top org ~256k reservations, 15-second runs after a 5-second warm-up against local
Postgres).

Each warm key-authenticated `POST /spend` now runs in 4 Postgres round trips (down from 8 on
`main`): `BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout = ...`, a
compile-checked metadata statement verifying `api_keys` while reading live `tenant_prices` and
`retention.kept_since`, a single parallel-safe `UNION ALL` statement combining spend aggregation
(joining `unnest(part_nums)` against `width_bucket` so Postgres chooses an in-memory
`Partial HashAggregate` instead of spilling an external merge sort) with `DISTINCT
jsonb_object_keys(r.labels)` (keeping label-key output bounded by distinct key names rather than
distinct label values), and `COMMIT`. Tiered meters continue to evaluate steps through `price_step`.

Three workload shapes were measured side by side against `main`:

1. **Standard seed:** untiered prices, 50 `customer` values and 2 `job` values per org.
2. **Tiered prices:** 2-step tiers added to all 4 LLM token meters (`opus-*` and `sonnet-*`, half of
   the catalog) so `price_step` runs on roughly half of all reservation lines.
3. **High-cardinality labels:** every reservation given a unique `request_id` label (1.5M distinct
   `labels` objects, ~256k on the busiest org), `VACUUM ANALYZE`d before measurement.

| Workload (`spend-month`, 15s, Zipf 1.0) | Metric                     | Before (`main`)               | After                            | Change                 |
| --------------------------------------- | -------------------------- | ----------------------------- | -------------------------------- | ---------------------- |
| Standard, 1 caller                      | Throughput (completed)     | 0.80/s (12)                   | **1.00/s (15)**                  | **+25%**               |
| Standard, 1 caller                      | Avg Postgres exec / report | 1,226.7 ms (1,028 + 199)      | **819.8 ms**                     | **-33%**               |
| Standard, 4 callers                     | Throughput (completed)     | 1.87/s (28)                   | **2.60/s (39)**                  | **+39%**               |
| Standard, 4 callers                     | p50 latency                | 1,066.0 ms                    | **853.5 ms**                     | **-20%**               |
| Standard, 4 callers                     | Avg Postgres exec / report | 1,002.6 ms (876 + 127)        | **726.3 ms**                     | **-28%**               |
| Tiered prices (4/8 meters), 1 caller    | Avg Postgres exec / report | 7,133.9 ms (7,068 + 66)       | **5,480.1 ms**                   | **-23%**               |
| Tiered prices (4/8 meters), 4 callers   | Avg Postgres exec / report | 7,492.1 ms (7,411 + 81)       | **4,022.2 ms**                   | **-46%**               |
| High-cardinality labels, 1 caller       | p50 / p99 latency          | 309.0 / 3,868.7 ms            | **210.7 / 3,102.7 ms**           | **-32% / -20%**        |
| High-cardinality labels, 4 callers      | Throughput (completed)     | 1.40/s (21)                   | **2.73/s (41)**                  | **1.95×**              |
| High-cardinality labels, 4 callers      | p50 / p95 / p99 latency    | 908.8 / 5,832.7 / 13,279.2 ms | **752.1 / 3,194.9 / 6,750.2 ms** | **-17% / -45% / -49%** |
| High-cardinality labels, 4 callers      | Avg Postgres exec / report | 1,298.5 ms (1,120 + 178)      | **665.7 ms**                     | **-49%**               |

On the busiest org (~256k reservations, ~385k lines), `EXPLAIN (ANALYZE, BUFFERS)` confirms the
combined `UNION ALL` statement runs both branches in parallel (`Parallel Bitmap Heap Scan` +
`Parallel Hash Join` with zero temp disk spill + 193 KiB `Partial HashAggregate` for spend, and
parallel `HashAggregate` for `label_keys`) in **466 ms** vs. **931 ms** (`781 + 150 ms`) on `main`,
with no regression on tiered meters or high-cardinality labels.
