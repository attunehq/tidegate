---
title: "Environments"
summary: "Environments separate production, staging, and development spend so each can have its own budgets."
order: 8
---

# Environments

An environment identifies where a service runs, such as `production`, `staging`, `development`, or
a developer's laptop. Environments keep non-production usage isolated so you can set small caps on
staging and local development, budget production separately, and compare spend across deployments.

An environment is identified solely by its **name** (such as `staging`), using letters, digits,
`.`, `_`, `:`, and `-`. You don't need to register environments ahead of time; referencing a new
name when creating a key or budget is enough. Every organization includes `production` by default.

## Whose spend is where

Every [API key](keys.md) is tied to a single environment chosen at creation (`production` by
default). Every reservation made with that key is recorded in that environment. Because services
never specify an environment in API requests, a staging deployment can't spend against production
budgets or bypass them by claiming a different environment.

Create one key per deployment environment and store it in that environment's secrets: a production
key in production, a staging key in staging, and a development key for local work.

Keys created before environments were introduced, and all reservations made with them, belong to
`production`.

## Budgets for an environment

A [budget](budgets.md) applies to either a single environment or all environments:

- An environment-scoped budget counts only reservations made by keys in that environment.
- An unscoped budget counts reservations across every environment.

Reservations must fit every matching budget, so scopes stack naturally. For example, on one meter
you might define:

- `anthropic-monthly` (all environments): an overall cap across everything.
- `production-monthly` (`production`): production's share of the monthly cap.
- `staging-per-user` (`staging`, split by `member`): a per-user limit in staging.
- `development-daily` (`development`): a small daily cap on local testing.

You can also scope a budget to both an app and an environment (for example, one service's staging
spend). Because a single budget covers either one environment or all of them, create a separate
budget for each environment you want to cap independently, which is usually what you want anyway,
since production and development rarely share the same limits.

## Spend by environment

On the [Spend](spend.md) page, you can group by environment on its own or alongside another
dimension (such as spend by app and environment), and filter to specific environments.

## Environments and labels

A **label** is request metadata sent by your service; an **environment** is bound to the API key
itself. Passing a label named `environment` is treated like any other label and does not affect
the reservation's environment.
