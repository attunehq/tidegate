---
title: "Calling Tidegate from a service"
summary: "How services call Tidegate's HTTP API to reserve spend before a paid API call and settle it afterward."
order: 2
---

# Calling Tidegate from a service

Services call Tidegate's HTTP API using an [API key](keys.md) passed as a bearer token in the
`Authorization` header. Never put an API key in a URL.

All endpoints for your organization live under:

```
https://tidegate.attune.inc/tenants/{organization}
```

where `{organization}` is your organization ID. You can copy this full base URL from
**Settings > Keys**. The examples below read it from `$TIDEGATE_ORGANIZATION`.

The full API is specified by our OpenAPI schema at `https://tidegate.attune.inc/openapi.json`,
which you can use to generate a typed client in most languages. For how much latency each call adds
and how to keep it low, see [Performance](performance.md).

## Reserve before the call

```sh
curl -X POST https://tidegate.attune.inc/tenants/$TIDEGATE_ORGANIZATION/reservations \
  -H "Authorization: Bearer $TIDEGATE_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "id": "summary-8f14e45f",
    "quantities": { "openai-tokens": 4000 },
    "labels": { "member": "user_42", "job": "summary" }
  }'
```

- `id`: a caller-chosen ID unique to this call. Retrying with the same ID is idempotent and never
  double-charges.
- `quantities`: a map of meter IDs to estimated whole-number units. One reservation can include
  multiple meters.
- `labels`: key-value metadata that budgets filter and split on. Always include every label key
  that a split budget depends on, or that budget won't count the call.

You never pass an [app](apps.md) or [environment](environments.md) in the request body; Tidegate
derives both from the API key.

A granted reservation returns `200` with the reservation ID and timestamp. A denied reservation
returns `429` identifying the budget that blocked it, along with its window, limit, current spend,
and requested amount:

```json
{
  "_tag": "Denied",
  "message": "budget summaries-per-member has 98,500 of its 100,000 openai-tokens spent for member=user_42 in this window, so it refused 4,000 more. It resets Feb 1, 2026, 00:00 UTC.",
  "budget": "bgt_k3x9q0wz7m",
  "budgetName": "summaries-per-member",
  "split": { "member": "user_42" },
  "window": { "start": 1767225600000, "end": 1769904000000 },
  "unit": "units",
  "limit": 100000,
  "spent": 98500,
  "requested": 4000,
  "frozen": false
}
```

`budget` is the budget's permanent ID, while `budgetName` is its human-readable name (used in
`message`, editable by admins). Timestamps are in epoch milliseconds. `unit` indicates whether
`limit`, `spent`, and `requested` are measured in the meter's `units` or in `microdollars` (for a
dollar budget, summing across all covered meters in the reservation). `frozen` is `true` when an
admin has frozen the budget, blocking all matching reservations regardless of spend until unfrozen.

## Settle after the call

```sh
curl -X POST https://tidegate.attune.inc/tenants/$TIDEGATE_ORGANIZATION/settlements \
  -H "Authorization: Bearer $TIDEGATE_KEY" \
  -H "Content-Type: application/json" \
  -d '{ "id": "summary-8f14e45f", "quantities": { "openai-tokens": 3127 } }'
```

Pass the exact same set of meters that you reserved. See
[Reservations and settlements](reservations.md) for how settlements affect budget windows.

## When Tidegate is unreachable

Decide at each call site how to handle Tidegate being unreachable: **fail closed** when exceeding
a budget is unacceptable, or **fail open** when an outage would cost more than temporary
untracked spend.

## Other errors

Every error response is a JSON object with `_tag` (a machine-readable error code), `message` (a
human-readable explanation), and any error-specific fields. Branch on the HTTP status and `_tag`,
and log `message` for debugging. Don't parse `message`, as its wording may change.

- `400` (`BadRequest`): invalid request payload, with `message` pinpointing the issue (for
  example, `body.labels: key "bad key": "bad key" is not a label key: ...`). Unknown fields,
  malformed label keys, and non-integer quantities are all rejected.
- `415` (`UnsupportedMediaType`): missing or wrong `Content-Type: application/json` header.
- `413` (`PayloadTooLarge`): the request body is over 128 KiB (2 MiB for spend queries).
- `408` (`RequestTimeout`): the request body took more than 10 seconds to arrive. Nothing took
  effect, so you can safely retry it.
- `401`: API key is missing, revoked, or belongs to another organization.
- `403`: the key's role doesn't allow this operation.
- `404`: settling a reservation ID that doesn't exist.
- `409`: the reservation ID was already used with different quantities, labels, app, or
  environment, or was already settled with different quantities.
- `422`: an undefined meter ID, a settlement whose meters don't match its reservation, or a dollar
  budget covering a meter with no current price (`UnpricedMeter`, fixed by an admin adding a
  price). A spend report over the [size limit](spend.md#very-large-reports) also returns `422`
  (`SpendReportTooLarge`).
- `429` (`TooManyRequests`): too many concurrent requests from your key are in flight for Tidegate
  to serve this one within a few seconds, so it was shed without taking effect. Because budget
  denials also return `429`, inspect `_tag` to tell them apart. Each API key, user session, and
  agent gets a bounded concurrency allowance (and one concurrent spend report); excess requests
  queue in order until it becomes clear they can't finish in time. Wait for the `Retry-After`
  duration and retry; if this happens frequently, reduce client concurrency. Just after a Tidegate
  deploy, or after an hour without requests, a key's first request counts toward the allowance for
  its IP address instead, which it shares with other clients at that address.
- `503` (`Unavailable`): Tidegate is overloaded (`code: "busy"`), which can also interrupt a large
  request body that is slow to arrive, or it is temporarily unable to reach
  its database (`code: "database_unavailable"`). Wait the number of seconds in the `Retry-After`
  header (also included as `retryAfter` in the JSON body) and retry the exact same request. Retrying
  a reservation or settlement with the same `id` is always safe. If the call still fails once your
  timeout budget is exhausted, handle it according to your
  [unreachable](#when-tidegate-is-unreachable) policy.
