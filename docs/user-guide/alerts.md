---
title: "Budget alerts"
summary: "Budget alerts post to Slack channels as spend approaches a limit, before reservations get denied."
order: 6
---

# Budget alerts

Budget alerts post to admin-configured [Slack channels](#slack-channels) when spend approaches a
limit, giving you time to raise the cap or investigate unexpected usage before
Tidegate starts denying requests. Each budget can have up to 10 alerts, using two trigger types:

- **Spent:** fires when spend in the current window reaches a percentage of the limit (such as 80%
  or 100%).
- **Pace:** fires when spend is on track, at the window's rate so far, to reach a percentage of
  the limit before the window resets. A 100% pace alert warns you early that a budget is projected
  to run out.

Alert thresholds can be set anywhere from 1% to 1000%. Thresholds above 100% let you track how far
a budget has overshot its limit due to settlements or retroactive price updates.

## Only budgets of a day or longer

**Budgets with windows shorter than a day don't support alerts.** An hourly window resets before
most people would even read an alert, and rate-limit alerts would create constant noise. Monitor
short-window budgets through their denials and the Budgets page. Their detail panels note that
alerts aren't supported and omit the **Change alerts** control. Daily, weekly, monthly, and any
other windows of at least 24 hours support alerts.

## Where it all lives

| Setting           | Location                                       | Who can change it           |
| ----------------- | ---------------------------------------------- | --------------------------- |
| A budget's alerts | Budgets page (budget detail panel or row menu) | Admins, the API, and agents |
| Slack channels    | **Settings > Alerts**                          | Admins (members can view)   |

## Changing a budget's alerts

Every new eligible budget starts with two default alerts: **100% spent** and **on pace for 100%**.
Click a budget on the Budgets page to view its current alerts in the detail panel (for example,
"80% spent · on pace for 120%"). Admins can update them via **Change alerts** in the detail panel
or row menu: choose **Spent** or **On pace for**, set a percentage, and use **Add alert** or the
`×` button to add or remove rules (up to 10). Saving replaces the full list; saving an empty list
disables alerts for that budget. Alerts can also be updated through the API or an
[agent](agents.md), and every change is logged in [History](history.md) with the before and after
values.

On the Budgets page, each budget bar includes a tick mark showing how far through the current
window you are. If spend passes that tick, usage is ahead of an even pace and projected to hit the
limit before reset (triggering a 100% pace alert). Like pace alerts, the tick appears once 10% of
the window has elapsed. For split budgets, the top bar reflects the highest-spending label value,
and each value listed underneath has the same tick mark.

## When an alert fires

Tidegate evaluates budget alerts roughly once per minute. Each alert fires at most once per
window. After sending, it stays quiet until the next window begins or an admin changes the budget's
limit (which re-arms it). If multiple alerts for the same budget trigger during the same check
(such as 80% spent and 100% pace), Tidegate combines them into a single post.

For budgets [split by a label](budgets.md#splitting-by-a-label), each label value is checked
independently against the full limit, just like reservations. If multiple values cross a
threshold in the same check, one post lists the top 20 by spend along with a count of how many
others crossed.

Pace alerts don't evaluate until 10% of the window has elapsed, preventing brief early spikes from
producing wild projections. Once actual spend reaches a threshold, a pace alert at that percentage
won't fire; a spent alert covers that condition instead.

Frozen and archived budgets aren't evaluated. If an archived budget is later restored, evaluation
resumes and any alert whose threshold was crossed while it was archived will fire.

## Slack channels

Alerts post to as many Slack channels as you want, across one or multiple Slack workspaces. Each channel receives either:

- **Every budget's alerts**, including any budgets created in the future, or
- **Chosen budgets and apps**: alerts from specific budgets you select plus all budgets (present
  and future) belonging to selected [apps](apps.md). Organization-wide budgets don't belong to an
  app, so select them individually.

This lets a team channel and an on-call channel both follow a specific app, while a company-wide
channel follows everything. Each Slack message shows which alerts fired and current spend, links
directly to the budget on the Budgets page (scrolling to and highlighting it), and notes why the
channel received it with a link to update the subscription.

To connect a channel, an admin goes to **Settings > Alerts**, clicks **Add channel**, chooses
which alerts the channel should receive, and clicks **Continue to Slack**. Slack prompts you to
pick a workspace and channel and authorize Tidegate (some workspaces require a Slack admin to
approve the app first). Slack then redirects you back to the Alerts page, and Tidegate posts a
welcome message in the channel right away to confirm delivery. Complete the Slack authorization
within 10 minutes in the same browser session, or start over. Adding a channel that's already
connected updates its alert selection.

Tidegate can only post to channels explicitly connected this way and cannot read any messages in
Slack. Admins can change a channel's subscriptions or remove it from its row menu; members can
view connected channels and their filters. Removing a channel in Tidegate stops posts immediately;
to also remove the app from Slack, have a Slack admin uninstall or remove the integration there.
Every channel addition, update, and removal is recorded in [History](history.md).

**If a channel stops receiving posts**, its row shows **Not posting** along with the reason (for
example, the channel was archived or deleted, Tidegate was removed from the workspace, or
workspace permissions blocked posting). Fix the issue in Slack and add the channel again to resume
delivery. If a budget or app selected for a channel is later deleted, it's dropped from the
channel's filter; if nothing remains selected, the row notes that the channel won't receive any
alerts.

If a Tidegate deployment doesn't have Slack configured, the Alerts page notes this and hides the
option to add channels.

## Setting alerts with the API

`PUT /tenants/{tenant}/budgets/{id}/alerts` replaces all alerts on a budget:

```json
{
  "alerts": [
    { "kind": "spent", "percent": 80 },
    { "kind": "spent", "percent": 100 },
    { "kind": "pace", "percent": 100 }
  ]
}
```

The endpoint returns the updated budget state with its alerts sorted. It requires an admin session
or a [manager key](keys.md), and rejects budgets with windows shorter than a day
(`422 AlertsNeedDailyWindows`) unless `alerts` is empty. Agents can update alerts using the
`set_budget_alerts` tool. Initial Slack channel connections must be set up in the web app, while
the API lets you list, update, and remove connected channels via
`GET /tenants/{tenant}/slack-channels` and its related endpoints.
