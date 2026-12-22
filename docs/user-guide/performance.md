---
title: "Performance"
summary: "How much latency a reservation adds, how fast one budget can take reservations, and what Attune's benchmarks measured."
order: 3
---

# Performance

Your services call Tidegate before every paid API call, so each reservation adds to that call's
latency. This page covers how much time Tidegate takes, where its throughput limits are, and how to
design an integration around them. The numbers come from Attune's benchmark of December 9, 2026;
[How we measured](#how-we-measured) describes the setup and lists the full results.

## Latency

Tidegate takes about 4–5 ms at the median to grant a reservation, and 10–13 ms at p99. Settling a
reservation takes about 4 ms at the median and under 7 ms at p99. Reading a budget's current state
takes under 2 ms.

Here is where the time goes in a median reservation (3.95 ms, measured at 947 reservations/sec):

| Step                                    | Time    |
| --------------------------------------- | ------- |
| Tidegate server CPU                     | 0.10 ms |
| Database query                          | 0.68 ms |
| Network round trip to the database      | 1.00 ms |
| Writing the reservation durably to disk | 2.17 ms |

More than half of that time is spent making the reservation durable. Tidegate returns a grant only
after the database has flushed it to disk, so a database crash can't lose a granted reservation.

Each granted reservation, settlement, and budget read takes a single database round trip. A denied
reservation takes one or two more, to work out which budget refused it and to record the denial.
The first call after an admin changes your organization's meters, prices, budgets, or keys also
takes one extra round trip while Tidegate reloads its configuration.

### Your side of the call

These times start when your request reaches Tidegate. Your service also pays its own network round
trip to `tidegate.attune.inc`, which, over the public internet, is often longer than Tidegate's own
time. To keep each call to a single round trip:

- **Reuse HTTP connections.** Keep one HTTP client per process with keep-alive enabled. Opening a
  new connection for every call adds round trips for the TCP and TLS handshakes.
- **Settle off the critical path.** Your service doesn't need to wait for a settlement before
  responding to its own caller. Settle in the background after the vendor call returns, retrying
  with the same `id` if it fails ([Settle after the call](services.md#settle-after-the-call)).

## Throughput

### Reservations that share a budget

Each budget keeps a running spend total for its current window (one total per value for a
[split budget](budgets.md)). A reservation adds to the total of every budget that covers it, and
two reservations that add to the same total take turns. Reservations that touch different totals
run in parallel.

This caps how fast one budget can take reservations, regardless of how many servers Tidegate runs:

- About **470 reservations/sec** when every reservation adds to the same totals.
- About **250 reservations/sec** when each one is also settled for a different amount than it
  reserved, since that settlement also updates the totals. A settlement for the exact reserved
  amount doesn't touch them.

An organization-wide budget that covers every call applies this cap to your whole organization. For
scale, 250 reservations/sec sustained is about 650 million a month, more than 30 times the Pro
plan's 20 million ([Plans and billing](plans.md)). A split budget, such as one cap per customer,
only makes reservations for the same customer take turns.

### Concurrent requests from one key

Each API key gets a bounded number of requests in flight at once, and one spend report at a time.
Requests past that wait in line briefly. If one can't finish within a few seconds, Tidegate rejects
it with `429` (`TooManyRequests`) without taking effect, so you can safely retry it after the
`Retry-After` delay ([Other errors](services.md#other-errors)). Seeing these often means your
service is sending more concurrent calls than it needs.

### Spend reports

A [spend report](spend.md) adds up raw reservations, so it gets slower as your history grows. In
the benchmark, 30-day reports for busy organizations (up to about 255,000 reservations a month)
took 0.5–0.7 seconds each. Use spend
reports for dashboards and periodic reporting, not on a per-request path. To check how much room a
budget has left, read the budget's state instead, which takes under 2 ms. A split budget's state
takes longer to read the more label values have spend in its window.

A report can be up to 32 MiB. A larger one returns `422` (`SpendReportTooLarge`); see
[Very large reports](spend.md#very-large-reports). Read the response as it arrives, without pausing.
Tidegate closes the connection of a client that stops reading for 60 seconds, or sooner if it needs
the memory for other responses, starting with clients that pause or read slowly. Your HTTP client
then reports an error, such as a reset connection or an incomplete response, and you can request the
report again.

## Self-hosting

On your own deployment, the database, not the Tidegate server, sets both latency and throughput.
The benchmark's results suggest three rules:

- **Run Tidegate in the same availability zone as Postgres.** Each extra millisecond of network
  round trip adds directly to every call. With a 2.5 ms round trip (typical across zones), median
  reservations took 6.8 ms instead of 4.7 ms.
- **Use a Postgres instance that doesn't throttle CPU.** The benchmark used two full cores. A
  burstable instance (such as AWS's `t` classes) slows to a fraction of a core once it runs out of
  CPU credits under sustained load.
- **Add replicas for capacity, not for a shared budget's cap.** More Tidegate replicas add capacity
  for reads and for traffic spread across many budgets, up to what Postgres can serve. The cap on
  reservations that share a budget depends mostly on how fast Postgres flushes to disk, so neither
  more replicas nor more Postgres CPU raises it.

See [Deploying Tidegate](https://github.com/attunehq/tidegate/blob/main/docs/deploy.md) for sizing
each replica.

## How we measured

The December 9, 2026 benchmark used:

- **Two Tidegate servers**, each limited to one CPU core.
- **Postgres 17 sized like a small AWS RDS instance** (`db.t4g.small`: 2 cores, 2 GiB of memory),
  with a 1 ms network round trip and a 1 ms delay on each disk flush to match RDS storage.
- **200 organizations** with 7,344 budgets and 1.5 million past reservations. Traffic was skewed
  toward a few organizations: the busiest made 17% of the calls, and the busiest ten made half.
- **Callers** that each send their next request as soon as the previous one returns.

| Workload                                              | Callers | Throughput | p50     | p95      | p99      |
| ----------------------------------------------------- | ------- | ---------- | ------- | -------- | -------- |
| Reserve                                               | 1       |            | 4.73 ms | 11.42 ms | 13.01 ms |
| Reserve                                               | 4       | 947/sec    | 3.95 ms | 6.47 ms  | 9.58 ms  |
| Reserve                                               | 16      | 2,878/sec  | 3.72 ms | 15.62 ms | 32.75 ms |
| Settle                                                | 1       |            | 4.31 ms | 5.13 ms  | 6.59 ms  |
| Reserve, then settle                                  | 16      | 1,478/sec  |         |          |          |
| Read one budget's state                               | 16      | 7,251/sec  | 1.43 ms | 1.81 ms  |          |
| List budgets                                          | 16      | 6,858/sec  | 1.79 ms | 2.48 ms  |          |
| List meters                                           | 16      | 11,058/sec | 1.41 ms | 1.79 ms  | 1.99 ms  |
| Reserve, every call on the same budget totals         | 64      | 476/sec    |         |          |          |
| Reserve, then settle, all in one organization         | 16      | 252/sec    |         |          |          |
| Mixed: 80% reserve then settle, 20% reads and reports | 64      | 761/sec    |         |          |          |

Throughput for reserve-then-settle workloads counts settled reservations. At 16 callers, the 2-core
database was close to its CPU limit, which is why tail latency rises there.

The full report, including earlier runs, the cross-zone results, and how to run the benchmark
yourself, is in
[docs/benchmarks.md](https://github.com/attunehq/tidegate/blob/main/docs/benchmarks.md).
