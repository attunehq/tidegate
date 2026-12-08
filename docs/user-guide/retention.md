---
title: "Data retention"
summary: "How long your organization retains reservations, and how purges affect the Spend page and API reports."
order: 17
---

# Data retention

Tidegate keeps your organization's [reservations and settlements](reservations.md), including their
labels, for the length of your retention window. On Attune's hosted Tidegate, your plan determines
that window; on self-hosted deployments, data is kept forever unless your operator configures a
limit. All other data stays as long as your organization exists: [apps](apps.md),
[meters](meters.md), [prices](prices.md), [budgets](budgets.md), [API keys](keys.md),
[people](people.md), and [history](history.md).

## What is deleted, and when

Once an hour, Tidegate purges reservations (along with their settlements) and denial records older
than your retention window. Two safeguards keep certain records longer:

- **This month and last month are always kept intact.** Reservations are retained until the
  calendar month following the one they occurred in has ended in every time zone, regardless of
  how short your retention window is, ensuring you can always pull a complete report for the prior
  month.
- **Active budget windows are protected.** Any reservation counted in a budget's current window
  (including archived budgets) is kept until that window ends so active budget totals never drop
  mid-window. A budget with a long window, such as a year, retains its full year of reservations
  even if your retention window is shorter.

Purged data cannot be recovered. Because a reservation's ID is purged along with it, reusing an ID
from a deleted reservation would be treated as a brand-new reservation (in practice, services retry
within minutes, not months).

## Kept since

Tidegate tracks a `keptSince` watermark that advances as old reservations are purged. Reports
start from this timestamp:

- On the [Spend](spend.md) page, if your selected date range extends earlier than `keptSince`,
  Tidegate displays a notice showing where retained data starts. Earlier days appear blank rather
  than zero because the data is gone, not because spend was zero, and period-over-period
  comparisons are omitted if the comparison window predates `keptSince`.
- Both the `spend_report` agent tool and the HTTP spend report API return `keptSince` and exclude
  anything earlier. You can also query it directly via `GET /tenants/{tenant}/retention`.

`keptSince` stays `null` until your organization has a retention window configured and the hourly
purge has run at least once. Once set, nothing earlier than `keptSince` is retained, even if no
records existed to delete on that run.
