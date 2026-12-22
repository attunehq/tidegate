---
title: "Budgets"
summary: "Budgets cap spend in repeating time windows, either in a single meter's units or in dollars across multiple meters."
order: 6
---

# Budgets

A budget caps spend within each repeating time window. A reservation must fit within every
matching budget. If any budget lacks room, Tidegate denies the reservation and records nothing.

## Names and ids

Every budget has both a **name** (displayed in the web app, alerts, and denial messages) and an
**ID** (used by the API, agents, and URLs).

- A **name** is single-line free text up to 128 characters, such as `OpenAI – monthly, per user`.
  Active and frozen budgets must have unique names (case-insensitive), while archived budget names
  can be reused. You can rename a budget anytime from its menu, its detail panel, or
  `PUT /budgets/{id}/name`; renames are logged in history.
- An **ID** never changes. The New budget form lets Tidegate generate one automatically (such as
  `bgt_k3x9q0wz7m`), which you can view in the budget's detail panel. When defining a budget
  through the API, you can provide a `name`, an `id`, or both: if you omit `id`, Tidegate
  generates one, and resending the same definition with the same `name` returns the existing
  budget instead of creating a duplicate. If you omit `name`, Tidegate uses the ID as the name.
  Legacy budgets created before names existed also use their ID until you rename them.

## Units or dollars

Budgets measure spend in one of two ways:

- **In units:** tracks a single [meter](meters.md) in its own units (such as tokens or calls).
  Price changes never affect the limit. A rate limit is simply a unit budget on a meter that
  counts calls.
- **In dollars:** tracks one or more meters by converting each reservation using the
  [prices](prices.md) active when it was made. A single dollar budget can cover everything a
  vendor charges (for example, input and output tokens across every model), so switching models
  stays under the same cap. Note that a budget's meter list is fixed at creation: if you add a
  meter for a new model later, you'll need to replace the budget to include it (see
  [Changing a budget](#changing-a-budget)).

Because units from different meters can't be added together, multi-meter budgets are always in
dollars. Dollar limits are specified in dollars in the web app and in micro-dollars in the API.

Dollar budgets only count spend on priced meters: you can't create a dollar budget on a meter that
has no current price, and spend recorded before a meter's first price isn't counted. Each
reservation line's cost is rounded up to the nearest micro-dollar so a budget never undercounts.
Settlements adjust the budget using the settled quantities at the original reservation prices. If
a price is updated retroactively for the current window, the budget recalculates that spend at the
new rate, which (like an over-estimate settlement) can push spend above the limit.

## Windows

A budget's time windows repeat back-to-back from an **anchor** (the start timestamp of one
window). Each window has either a fixed duration (like a day) or a number of calendar months,
evaluated in UTC.

In the New budget form, **Resets** offers three presets, all resetting at 00:00 UTC: **Monthly**
(the 1st of each month), **Weekly** (Mondays), and **Daily** (every day). Choose **Custom** to
pick a duration in hours, days, weeks, months, or years (12 calendar months) and a starting date
and time in UTC or your browser's local time zone (the form displays the equivalent moment in the
other zone below). Local times skipped during a daylight-saving spring-forward are rejected;
ambiguous fall-back times use the first occurrence.

An anchored budget immediately counts matching spend that already happened in the current window.
For example, a monthly budget created on the 4th includes reservations made since the 1st. Before
you save, the form previews how much is already spent and how much room remains (or, for split
budgets, the highest spend among existing label values), warning you if the limit is already
exhausted so you know it will immediately begin denying requests until the next reset.

If you leave the anchor blank (empty start date in **Custom**, or omitted in the API), the first
window begins on the first matching reservation and subsequent windows repeat from there
(displayed on the Budgets page as, for example, "Every month from its first reservation").

Monthly windows clamp to the end of shorter months: a budget anchored on January 31 resets on
February 28 (or 29 in a leap year), then March 31. Windows also extend backward from the anchor,
so a future anchor timestamp is valid.

## Scoping and splitting

A budget can cover your whole organization or narrow down to specific traffic.

### Narrowing to an app

A budget can apply to a single [app](apps.md) or to the whole organization. An app budget only
counts reservations made with that app's keys, while an organization-wide budget counts every
reservation.

### Narrowing to an environment

A budget can apply to a single [environment](environments.md) (such as `staging`) or to all
environments. An environment budget only counts reservations made by keys in that environment. You
can combine app and environment filters on the same budget.

### Narrowing with labels

Reservations carry labels like `member=user_42` or `job=summary`. You can filter a budget to match
only specific labels. For example, `job=summary` caps summary jobs and ignores everything else. In
the New budget form, enter filters as comma-separated `key=value` pairs; escape a literal comma
as `\,` and a backslash before a comma as `\\`. If you duplicate a budget whose label values
contain leading/trailing whitespace or line breaks, those values are preserved intact even though
the form can't edit them directly.

### Splitting by a label

You can **split** a budget by one or more label keys to enforce the limit independently for each
distinct value. For example, splitting by `member` gives every user their own separate allowance
at the full limit. Any reservation missing a required split label is ignored by that budget, so
make sure your services always include it.

A budget can split into any number of values, and Tidegate enforces the limit for every one of them.
The Budgets page, the API, and [agents](agents.md) show the values that spent the most in the
current window, up to 1,000 at a time:

- Reading one budget returns its top 1,000 values.
- Listing budgets returns up to 1,000 values across all of them. If every budget's values fit, the
  list has them all. If not, each budget gets an equal share, and a budget with fewer values leaves
  the rest of its share to the others. A budget's top value is always included.

In an API response, `spend` holds the values shown, `splits` counts every value with spend, and
`total` adds up the spend of all of them. If `splits` is larger than the number of entries in
`spend`, some values were left out, so use `total` instead of adding up `spend`. To look up a value
that isn't shown, filter a [spend report](spend.md) to it.

## Budgets within budgets

The Budgets page organizes budgets by vendor and then by the meters they cover, rendering each
group as a hierarchy. A narrower budget appears nested beneath the closest broader budget that
covers all the same spend with the same unit and window length (for example: organization total,
then an app's share, then that app's bulk jobs, then per-user bulk jobs). Multi-meter budgets for
a single vendor appear at the top of that vendor's section, and budgets spanning multiple vendors
appear at the top of the page under **Across vendors**. You don't need to link parent and child
budgets manually; just create the narrower budget with matching meters, unit, and window length
and Tidegate nests it automatically.

If child budgets scoped by app, environment, or label values add up to more than their parent
budget, Tidegate flags it: either the child budgets are competing for the parent's shared limit,
or (if there's only one child) the child limit will never trigger because the parent cap hits
first.

## Creating and changing a budget

### Setting the limit

The New budget form creates dollar budgets: set the dollar limit, pick a reset window, and select
which meters to include from any vendor. You can search meters by ID, vendor, or vendor name, and
each vendor checkbox selects all matching priced meters under that vendor. (Unpriced meters can't
be included in a dollar budget. To create a unit-based budget on a single meter, use the API or an
agent.)

For split budgets, the form includes a helper to divide a total limit evenly across a target
number of split values. Note that Tidegate only stores the resulting per-value limit. Because it
discovers label values dynamically as reservations arrive, it doesn't dynamically re-divide a
shared pool across users.

### Changing a budget

You can edit a budget's limit directly, and the new limit applies starting with the next
reservation. All other properties—meters, unit, app, environment, labels, split, and window—are
fixed.

To change any fixed property, open the budget's menu or detail panel and choose **Duplicate as
new**. This pre-fills the New budget form with the original budget's settings (including its
windows) and generates a fresh numbered name that doesn't collide with any existing or archived
budget. Adjust what you need, save the new budget, archive the old one (which duplicating leaves
untouched), and optionally rename the new budget to the old name. A few edge cases when
duplicating:

- Because the form creates dollar budgets, duplicating a unit-based budget leaves the limit blank
  for you to fill in, and any currently unpriced meters start unchecked.
- To include a new model's meters in an existing dollar budget, duplicate it, check the new
  meters, and archive the old budget. The duplicate inherits the same window alignment, so it picks
  up existing spend in the current window automatically.
- If a split budget was originally configured using the even-share helper, the duplicate opens
  with the per-value limit that Tidegate actually stores.

An anchored budget backfills spend already in its current window; an unanchored budget starts
counting from its next reservation. Either way, any reservations made while the budget is being
created are accounted for by the time creation finishes. A reservation that lands at the exact
moment a price changes is repriced roughly 10 seconds later. Limit edits, freezes, and archives
apply to reservations starting after the change; reservations already in flight (for a millisecond
or so) are evaluated against the state active when they started.

## Freezing and archiving

**Freeze** a budget to immediately block all matching reservations regardless of current spend
until you unfreeze it. Denials from a frozen budget include `"frozen": true`.

**Archive** a budget to retire it. Archived budgets stop counting and enforcing spend and move to
the archived section on the Budgets page. Their records and IDs remain intact, while their names
become available for new budgets. You can restore an archived budget as long as no active or
frozen budget is using its name (rename one of them first if there's a conflict). Once restored,
it starts counting from the next reservation, so spend made while it was archived stays uncounted
(likewise, if a budget was archived before its initial backfill finished, restoring it doesn't
resume that backfill). Budgets are archived rather than deleted so you never lose the history of
what capped spend and when.

## Watching spend

On the Budgets page, each budget displays current-window spend against its limit (in dollars for
dollar budgets, and with a dollar equivalent for priced unit budgets). Spend bars turn yellow at
80% of the limit as a heads-up, and amber at 100% or above when matching reservations are being
denied until the next reset. Once 10% of the window has elapsed, striped projection bars show
where spend will land by the end of the window at the current pace: muted if it's on track to stay
under budget, or amber with an overflow marker if it's projected to hit the limit early (matching
a 100% [pace alert](alerts.md)). Hover over a gauge or open the budget's detail panel to see the
projection in plain text, such as "On pace to reach its limit tomorrow at 9:00 AM".

When any budgets require attention, a **Needs attention** section appears at the top of the page,
ordered by urgency (budgets to act on first, followed by ones to watch), explaining why each is
flagged:

- At or over its limit (with the reset time)
- On pace to hit its limit early (with the projected time)
- Frozen (blocking all matching reservations)
- At 80% or more of its limit

For split budgets, this section highlights whichever label value (such as a specific customer) is
furthest along, and counts the others that share its status. A count followed by a plus sign, such
as "and 499+ more", means at least that many do. Click any entry to open its detail panel. When
everything is healthy, the section stays hidden.

Each vendor's budgets are grouped under a collapsible vendor row (collapsed by default unless you
only have one vendor). The row summarizes how many budgets exist for that vendor, how many need
attention and why, and your organization's total spend with that vendor this month across all its
meters, with a link to view that breakdown on the Spend page. (For **Across vendors**, the spend
figure reflects the meters covered by those cross-vendor budgets.) Click a vendor row to expand or
collapse it; following a direct link to a budget or meter expands its vendor automatically. Click
any budget to open its detail panel. The selected budget is tracked in the URL, so links open the
exact same view and your browser's Back button closes the panel.

Budgets with windows of a day or longer also post alerts to Slack as spend approaches the limit:
by default, an alert at 100% spent and another when on pace to reach 100% before reset. Budgets
with shorter windows can't have alerts. See [Budget alerts](alerts.md) for configuring alert
thresholds and Slack channels.
