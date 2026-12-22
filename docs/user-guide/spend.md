---
title: "Spend"
summary: "Break down what your services spent over any time range by app, environment, vendor, meter, or label."
order: 10
---

# Spend

The Spend page shows what your services spent over any date range and lets you break it down by
[app](apps.md), [environment](environments.md), vendor, [meter](meters.md), or any label attached
to your [reservations](reservations.md).

## Reading the chart

Each bar represents one day, week, or month in your local time zone, showing total dollar spend
calculated from each meter's [price](prices.md) at the time of each reservation. When filtered to
a single meter, you can also view the chart in that meter's native units.

Reservations appear in the time bucket when they were made, using their settled quantity once
settled or their estimate until then. Settling a reservation later never shifts it into a
different period.

Spend on a meter that was unpriced at the time of the reservation has no dollar value. The page
lists those unpriced units next to the total (for example, "$1,240.00 from Nov 4 – Dec 4, 2026,
plus 107 `serp.searches` with no price") and keeps rows with only unpriced usage in the table,
showing their unit counts in grey where dollar amounts would normally appear.

If nothing in the current view has a price, the page switches to counting units instead of showing
$0.00 everywhere (such as "107 `serp.searches` from Nov 4 – Dec 4, 2026"). When multiple unpriced
meters are selected (whose units can't be summed), the header lists each meter's units separately and
hides the chart until you filter to one meter. You can also toggle between dollars and units
manually with **Measure**.

## Compared with before

Below the total, Tidegate compares the selected range against the immediately preceding period of
the same length using the same filters: "↑ 14% from $1,080.00 the 30 days before", "↓" for a
decrease, "Unchanged" when equal, or "Nothing spent the 30 days before" if the prior period had no
spend. If the current range has $0 spent, it still shows the drop ("↓ 100%"). The comparison
window depends on the selected range:

- **Last 7, 30, or 90 days** (and custom ranges): the same number of days immediately preceding
  the start date.
- **This month:** the same day range of the prior month (for example, December 1–4 vs.
  November 1–4). When the prior month is shorter, March 1–31 compares against all of February.
- **Last month:** the month before that.
- **Last 12 months:** the same period one year earlier.

Unsettled reservations are counted at their estimates in both periods, so comparisons may shift
slightly as reservations settle. If the comparison window extends further back than your
organization's retained data ([Data retention](retention.md)), Tidegate notes that instead of
showing a partial comparison. **This month** can always be compared, because last month is always
retained in full.

## Grouping

**Group by** breaks each bar down by a single dimension: app, environment, vendor, meter, or the
values of a label such as `member`. The top five groups by spend each get their own color, and the
remaining groups are combined into "others". The table beneath the chart lists every group sorted
from highest to lowest spend, along with its share of the total.

Reservations missing a value for the selected dimension are grouped together, such as "No app"
for organization-level keys, or "No member" for reservations without a `member` label.

**Then by** adds a second grouping dimension (such as spend per member inside each app). The chart
displays combined series like "summarizer · ada", and the table nests each secondary group under
its parent row.

Click **Break down…** on any table row to drill down a level: it filters to just that row (just
like **Only this**) and groups by the dimension you choose. You can drill down as deeply as you
need (for instance, from "summarizer" by `member`, then from "ada" by meter). Active filters appear
next to **Filter**, and your browser's Back button steps back out.

## Filtering

Use **Filter** to limit the view to specific apps, environments, vendors, or meters. To filter by a
label's value, group by that label and click **Only this** on the value's row in the table. **Only
this** works for any other group too. Selections within the same dimension match any selected value
(OR), while selections across different dimensions must all match (AND).

The date range, grouping, and filters are all stored in the URL, so you can bookmark or share any
view. Clicking an app on **Settings > Apps** opens its pre-filtered Spend view.

## Very large reports

A report can be up to 32 MiB, which is roughly 200,000 rows. Each row is one group's spend on one
meter in one day, week, or month, so three months by day for 600 customers on three meters is about
162,000 rows. If a report would be larger, the page shows "This report is too large to show. Choose
a shorter range, longer periods, a filter, or a different grouping." This happens when you group by a
label with many values, either one that differs on every reservation, such as a request ID, or one
with thousands of values, such as a customer, over many days. To make the report smaller:

- Choose a shorter date range, or longer periods (months instead of days).
- Use **Filter** to keep only one app, environment, vendor, or meter.
- Group by a label with fewer values, or by one dimension instead of two.

The API returns the same refusal as `422` with `_tag` `SpendReportTooLarge` and the limit in bytes as
`maxBytes`. An agent's `spend_report` tool has a lower limit, 2 MiB or roughly 14,000 rows, and
returns the refusal as an error. No rows are ever left out: Tidegate returns the whole report or
refuses it.

## Spend and budgets

[Budgets](budgets.md) track current-window spend against configured caps. The Spend page lets you
explore all spend across any date range, whether or not a budget covers it.

Agents can query the same breakdowns using the `spend_report` tool (bucketed by UTC days, weeks,
or months). Because agents read tabular rows rather than charts, they can group by multiple
dimensions at once.

The Spend page only shows spend still within your organization's retention window. If your
selected range extends earlier, the page notes where retained data begins; see
[Data retention](retention.md).
