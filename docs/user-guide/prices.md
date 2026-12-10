---
title: "Prices"
summary: "Prices convert a meter's units into dollars for spend reports and dollar-based budgets."
order: 5
---

# Prices

A price defines what a meter's units cost in dollars. Tidegate uses prices to calculate dollar
totals on the Spend page and to evaluate [dollar budgets](budgets.md). Unit-based budgets ignore
prices entirely.

Prices are stored as **micro-dollars** (millionths of a dollar) per a given number of units,
matching how most vendors publish rates. For example, $2.50 per million tokens is stored as
2,500,000 micro-dollars per 1,000,000 units, allowing individual units to cost a fraction of a
micro-dollar.

## Prices over time

Each price has a start timestamp and stays in effect until the next price for that meter begins,
so a meter's prices never overlap. When a vendor changes its pricing, add a new price effective
from the change date; earlier spend continues to use the previous rate.

Spend is priced dynamically based on the price active when each reservation was made. Adding or
removing a price retroactively reprices spend during that period. Any spend recorded before a
meter's first price has no dollar value, and the Budgets page notes how many unpriced units a
budget contains.

You can't add a second price at a timestamp that already has one with a different rate; delete the
existing price first. Removing a price extends the preceding price forward until the next one.
Because dollar budgets reflect current price history, adding or removing a price recalculates
their spend for the affected window. You can't delete a meter's earliest price while a dollar
budget tracks that meter, since doing so would leave existing spend unpriced.

## Higher rates for large requests

Some vendors charge a higher rate for large requests. For example, Claude Haiku 5.5 bills every
token of a request at 5× once the prompt exceeds 100,000 tokens. You can model this by adding
**tiers** to a price. Tiers have two parts:

- **Meters to count (`over`):** Tidegate sums a reservation's quantities across these meters to
  determine which tier applies (for a model prompt, its input and cache meters). This list doesn't
  need to include the priced meter itself, since an output token rate can depend on prompt length.
  Specify 1 to 16 meters; all of them must exist when you set the price.
- **Steps (`steps`):** Each step defines a minimum starting total (`from`, at least 1) and the rate
  for that tier, quoted per the same number of units as the base price. Specify 1 to 8 steps in
  strictly increasing order.

A reservation pays the rate of the highest step its combined total reaches for every unit of the
priced meter, not just the units above the threshold (matching how model providers bill long
prompts). Reservations below the first threshold pay the base rate.

For example, a Haiku 5.5 input price of $1 per million tokens with a tier starting at 100,001
tokens for $5 per million, counting input, cache-read, and both cache-write meters, looks like this
in the API:

```json
{
  "meter": "anthropic.claude-haiku-5-5.input-tokens",
  "startsAt": 0,
  "microdollars": 1000000,
  "units": 1000000,
  "tiers": {
    "over": [
      "anthropic.claude-haiku-5-5.cache-read-tokens",
      "anthropic.claude-haiku-5-5.cache-write-1h-tokens",
      "anthropic.claude-haiku-5-5.cache-write-5m-tokens",
      "anthropic.claude-haiku-5-5.input-tokens"
    ],
    "steps": [{ "from": 100001, "microdollars": 5000000, "units": 1000000 }]
  }
}
```

A reservation of 60,000 input tokens and 50,000 cache-read tokens totals 110,000, so all 60,000 input
tokens cost $5 per million. Tidegate evaluates tiers using estimated quantities on reserve, then
re-evaluates them using actual quantities on settlement, repricing the full reservation if the
actual total crosses a threshold in either direction. Keep these details in mind:

- **One reservation per model call.** Because Tidegate sums quantities per reservation, combining
  multiple short calls into one reservation can trigger a tier none of them would reach on its own.
- **Deleted meters contribute zero.** If a meter listed in `over` is later deleted, the tiers keep
  working and simply treat that meter as `0`.
- **Unit budget dollar limits use the base rate.** Because a unit budget's limit doesn't correspond
  to a single request, its dollar equivalent is calculated at the base rate. The budget's dollar
  spend still prices each reservation at its actual tier.
- **Tiers aren't inherited automatically in the API.** Adding a new price via the API without
  `tiers` creates an untiered price, even if the previous price had tiers. In the web app, **Set
  price** pre-fills the meter's latest tiers under **Higher rates for large requests** so you can
  keep or edit them.

Both the Meters page and History display each price's tier steps and counted meters underneath its
base rate.

## List prices

Many [default meters](meters.md#the-meters-every-organization-has) come priced at the vendor's
public pay-as-you-go rate, labeled **list price** on the Meters page. Tidegate keeps list prices up
to date: when a vendor changes a rate, Tidegate adds the new price on its effective date and dollar
budgets recalculate their spend accordingly.

If you have negotiated rates or plan discounts, add your own price starting from its effective
date. List prices continue pricing earlier spend, while your own prices take over from that date
forward (even if Tidegate later publishes a new list price). To override all historical spend for a
meter, set your price's start date on or before the meter's first list price. Removing all of your
own prices for a meter reverts it to its list prices.

List prices can't be deleted directly, only overridden with your own prices. Custom meters and
default meters redefined with a different vendor or vendor meter have no list prices.
