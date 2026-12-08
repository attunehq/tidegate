---
title: "Reservations and settlements"
summary: "How services reserve a call's estimated cost beforehand and settle it afterward with the actual cost."
order: 10
---

# Reservations and settlements

Reservations are the raw spend records in Tidegate. Services create them using [API keys](keys.md);
people and agents have read-only access to the resulting spend through budgets and reports.

## Reserving

Before making a paid API call, a service reserves its estimated cost by sending quantities for one
or more meters along with any labels your budgets match on. Tidegate automatically tags the
reservation with the [app](apps.md) (if any) and [environment](environments.md) bound to the API
key. It checks every matching budget and, if all of them have room, charges them atomically.
Otherwise, it denies the request, identifies the budget that blocked it, and records nothing.

Your service supplies each reservation's ID. Retrying a reservation with the same ID and matching
parameters returns the original grant without double-charging, making retries safe after network
timeouts. Reusing a granted ID with different quantities or labels, or from a key belonging to a
different app or environment, is rejected with a conflict error. Denials record nothing, so retrying
a previously denied ID evaluates the budgets fresh.

Reservations never expire automatically. They remain stored for at least your organization's
retention window, and often longer (see [Data retention](retention.md)). Once a reservation has
been purged, attempting to settle it returns a not-found error.

## Settling

Settling is optional. Once the vendor call completes, your service can settle the reservation with
the actual usage across the exact same meters that were reserved. The actual quantities replace
the estimate in the budget window where the reservation was originally made, even if that window
has already ended.

A reservation can be settled at most once; retrying the same settlement with identical quantities
returns the original result. If actual usage exceeds the estimate, settling can push a budget over
its limit, and subsequent reservations against that budget will be denied until the window resets.

## Estimating

Reserve the upper bound of what you expect a call to cost, then settle with the real usage
afterward. Over-estimating temporarily holds extra budget until settlement; under-estimating
allows a budget to overshoot before settlement catches up.

For meters with [higher rates for large requests](prices.md#higher-rates-for-large-requests),
reserved quantities also determine which rate tier applies. Count a model call's prompt tokens
before reserving rather than passing an oversized round estimate, because crossing a tier threshold
reserves every token at the higher rate. Reserve each model call separately so multiple short calls
aren't combined into a higher tier. Settling reprices the full reservation based on the tier matched
by its actual quantities.
