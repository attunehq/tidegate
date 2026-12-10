---
title: "What Tidegate is"
summary: "Budgets and spend tracking for the usage-priced APIs your services call, reserved before each request."
order: 0
---

# What Tidegate is

Tidegate tracks and caps what your organization's services spend on usage-priced APIs: model
providers, Pipedream, Google Maps, or anything else that bills per call, token, or credit.

Before calling a paid API, a service asks Tidegate to **reserve** the call's estimated cost. If
every budget that covers the call has room, Tidegate grants the reservation and records the spend;
otherwise, it denies the request and records nothing. The service then makes the vendor call
itself and can **settle** the reservation afterward with the actual cost.

## What Tidegate is not

Tidegate is not a proxy. It never sees your vendor requests or holds your vendor credentials, and
it only knows about the calls your services report to it. Enforcement is advisory: a service can
skip reserving or ignore a denial. Tidegate's numbers are only as accurate as your services'
integration.

## Guide map

### Start here

- [Getting started](getting-started.md) walks a new organization through creating its first API
  key, pricing a meter, setting a budget, and making a reservation.
- [Calling Tidegate from a service](services.md) covers the HTTP API for reserving, settling, and
  handling errors.
- [Performance](performance.md) covers how much latency a reservation adds and the throughput
  limits to design around.

### Core concepts

- [Meters](meters.md) define what a vendor charges for, measured in the vendor's units.
- [Prices](prices.md) convert meter units into dollars for reporting and dollar budgets.
- [Budgets](budgets.md) cap spend on one or more meters over repeating time windows.
- [Budget alerts](alerts.md) post to Slack as spend approaches a limit, and Slack channels can
  also get access changes.
- [Apps](apps.md) represent the individual services or products that spend, each with its own keys
  and budgets.
- [Environments](environments.md) separate production spend from staging and development.
- [Spend](spend.md) breaks down your spend over any time range by app, environment, vendor, meter,
  or label.
- [Reservations and settlements](reservations.md) explain how individual spend records work.

### Integrations

- [GitHub Actions](github-actions.md) caps the minutes your CI jobs consume and stops jobs that
  exceed a budget.
- [Connecting an agent](agents.md) connects coding agents like Claude Code, Codex, Antigravity,
  and Grok Build to read your spend and manage Tidegate for you.

### Administration and billing

- [API keys](keys.md) authenticate your services with Tidegate.
- [Signing up and organizations](organizations.md) covers Google and GitHub sign-in, creating
  organizations, invitations, and account lifecycle.
- [People and roles](people.md) explains admin vs. member permissions and managing your team.
- [History](history.md) logs every configuration change in your organization.
- [Data retention](retention.md) explains how long reservations and denials are kept.
- [Plans and billing](plans.md) covers hosted Tidegate tiers, request counting, and invoices.

Each organization has its own meters, budgets, apps, keys, people, and spend. If you belong to
more than one organization, switch between them using the menu at the bottom of the sidebar (or
your initial in the top-right corner on mobile). Tidegate is designed for desktop screens; on a
phone, it prompts you to switch to a wider display.

## Getting help

To join an organization or change your role in one, ask an admin. They invite people and manage
roles on the People page ([People and roles](people.md)). Once invited, sign in and
[accept the invitation](organizations.md#accepting-an-invitation). To start your own organization,
see [Creating an organization](organizations.md#creating-an-organization).

For general questions, ask in Tidegate's GitHub community at
[tidegate.attune.inc/community](https://tidegate.attune.inc/community). Post questions in
Discussions so answers stay searchable for others, and file bugs as issues in the same repository.
Attune's team monitors both. Because they are public, never include API keys or customer data.

If your organization is on a paid plan, you can also email
[support@tidegate.attune.inc](mailto:support@tidegate.attune.inc) or reach out in the shared
Slack channel Attune set up with you.

Regardless of your plan, email [support@tidegate.attune.inc](mailto:support@tidegate.attune.inc)
for anything that shouldn't be public (such as security issues) or for account requests only Attune
can handle: sign-ins blocked by an email conflict,
[closing an organization](organizations.md#closing), or
[deleting your account](organizations.md#deleting-your-account).
