---
title: "API keys"
summary: "How services authenticate with Tidegate: spender vs. manager roles, apps, environments, and rotation."
order: 13
---

# API keys

Services authenticate to Tidegate using API keys. Admins create and revoke keys on
**Settings > Keys**.

- **Spender** keys can reserve and settle spend, and read meters, prices, budgets, and spend
  reports. Issue a spender key to any service that calls paid APIs.
- **Manager** keys have all spender permissions and can also define apps, meters, prices, and
  budgets, useful for automation such as deploy scripts or infrastructure provisioning.

API keys cannot list, create, or revoke other keys.

## A key's app

Each key is scoped to either a single [app](apps.md) or none. Every reservation made with an app's
key counts against both that app's budgets and organization-wide budgets. A key without an app
counts only against organization-wide budgets. A key's app is fixed at creation; to move a service
to another app, issue a new key.

## A key's environment

Each key is also tied to a single [environment](environments.md), defaulting to `production`
unless you specify another (such as `staging`) at creation. Every reservation made with that key
counts against budgets for that environment as well as budgets spanning all environments. Like the
app, a key's environment cannot be changed afterward; issue a separate key for each place a service
runs.

## Secrets

API key secrets begin with `tg_`. Tidegate displays the secret only once upon creation and stores
only its hash, so copy it straight into your secret store. If you lose a secret, create a new key.
The creation dialog also includes a ready-to-run verification command that checks the key without
recording any spend.

Keys don't expire automatically. The Keys page tracks when each key was last used so you can spot
and clean up unused keys.

## Rotating a key

Create a new key, deploy it to your service, and then revoke the old one. Revocation takes effect
immediately: the next request using the old key is rejected.
