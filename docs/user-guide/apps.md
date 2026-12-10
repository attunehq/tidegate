---
title: "Apps"
summary: "Apps separate spend across your services or products, giving each its own API keys and budgets."
order: 8
---

# Apps

An app represents a service or product within your organization whose spend you want to track and
cap separately, such as a summarizer, a support bot, or a nightly batch job. Apps share your
organization's [meters](meters.md) and [prices](prices.md), while keeping their own API keys,
budgets, and spend attribution.

An app is identified solely by its **ID** (such as `summarizer`), using letters, digits, `.`, `_`,
`:`, and `-`. Admins create apps on **Settings > Apps**.

## Whose spend is whose

Each [API key](keys.md) is bound to either one app or none, fixed at creation time. Every
reservation made with an app's key is attributed to that app. Services never pass an app name in
API requests, so one service can't accidentally or intentionally spend against another app's
budget.

Reservations made with an organization-level key (one with no app) aren't attributed to any app
and only count against organization-wide budgets.

Each key is also tied to an [environment](environments.md) like `production` or `staging`. If an
app runs in multiple environments, create a key for each one: both keys spend under the same app
in their respective environments, letting you budget the app overall or per environment.

## Budgets for an app

A [budget](budgets.md) can cover either a single app or the entire organization:

- An app budget counts only reservations made by that app's keys.
- An organization-wide budget counts every reservation, regardless of which key made it.

Because a reservation must fit every matching budget, app budgets act as sub-limits inside
organization budgets. You can set a total cap on a meter for the whole organization and then
allocate smaller caps to each app. The Budgets page automatically nests each app's budgets under
the organization-wide budget they fall within.

## One app's spend

Click any app on **Settings > Apps** to jump straight to its breakdown on the [Spend](spend.md)
page, grouped by meter over the last 30 days (or any date range you choose).

## Apps and labels

Use **apps** to identify _which service_ is calling (enforced by the API key) and **labels** to
describe _attributes of an individual call_ (passed in the request, such as the end user). Apps
isolate services from each other's budgets; labels subdivide a service's own spend.

## Removing an app

An admin can delete an app (along with its budgets) if it has no active keys and no recorded
spend; revoke its keys first. Once any reservation has been attributed to an app, it can't be
deleted so historical spend never loses its app. A deleted app's ID can be reused.
