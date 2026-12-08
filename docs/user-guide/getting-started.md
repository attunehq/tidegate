---
title: "Getting started"
summary: "First steps for a new organization: create an API key, price a meter, set a budget, and reserve spend from a service."
order: 1
---

# Getting started

Sign up at [tidegate.attune.inc/sign-up](https://tidegate.attune.inc/sign-up) and create an
organization (see [Signing up and organizations](organizations.md) for details). You'll start as
the organization's admin and land on the Budgets page.

These setup steps require an admin. If you joined an existing organization as a member, you have
read-only access; ask an admin to make changes ([People and roles](people.md)).

Four steps get a service's spend tracked and capped:

1. [Create a key](#create-a-key) for the service.
2. [Price a meter](#price-a-meter) for what the vendor charges for, or define a new one.
3. [Set a budget](#set-a-budget) on the meter.
4. [Reserve from the service](#reserve-from-the-service) before each paid call.

Both the New meter and New budget forms offer a **Set up with your agent** option. Connect an
[agent](agents.md) such as Claude Code to Tidegate once, then describe what APIs you use and what
you want to cap. Tidegate generates a prompt for you: click **Copy prompt** and paste it into your
agent, which will propose the exact resources to create and wait for your confirmation. The steps
below walk through doing it by hand with **Set up manually**.

## Create a key

Go to **Settings > Keys** and click **New key**:

- **Name**: identify what holds the key, such as the service name.
- **Environment**: where the service runs. It defaults to `production`; enter something like
  `staging` for a staging deployment. See [Environments](environments.md).
- **Role**: choose **Spender** for a service that reserves and settles spend.

Click **Create key** and copy the secret straight into your service's secret store. Tidegate only
shows the secret once.

If you want to track and cap each service separately, create an [app](apps.md) for each one first
on **Settings > Apps** (**New app**). Once you have apps, the New key form includes an **App**
field. A key's app and environment can't be changed after creation. See [API keys](keys.md) for
more.

The Keys page also displays the base URL your services call, with your organization ID already
filled in.

## Price a meter

Every organization comes preloaded with meters for 21 popular usage-priced APIs: model providers
like OpenAI, Anthropic, and Gemini (with separate meters per model and token type), speech,
messaging, maps, search, and scraping APIs, plus GitHub Actions runners. See
[Meters](meters.md#the-meters-every-organization-has) for the full list. Go to
**Settings > Meters** to find the ones your service uses. Meters whose vendor publishes a single
pay-as-you-go rate come pre-priced at list rates; for any unpriced meter (or if you have custom
contract pricing), enter the rate your vendor quotes, such as $1.25 per 1M units
([Prices](prices.md)). You can delete any meters you won't use, though unused meters cost nothing
to keep around.

For a vendor or model that isn't preloaded, click **New meter**, then **Set up manually**:

- **Id**: the identifier services send when reserving, such as `openai.gpt-5.input-tokens`.
- **Vendor**: the vendor charging for it, such as `openai`.
- **Vendor's name**: how the vendor labels that usage item, such as `gpt-5 input`.
- **Price**: the current rate as quoted by the vendor, such as $1.25 per 1M units. If you're
  creating a meter solely to count calls for a rate limit, check **No price yet** instead.

Click **Define meter and price** (or **Define meter** if unpriced). A meter's ID, vendor, and
vendor's name are permanent once created, and you should keep its unit consistent. Read
[Choosing the unit](meters.md#choosing-the-unit) before creating one. You can update a meter's
price at any time ([Prices over time](prices.md#prices-over-time)).

## Set a budget

Dollar budgets calculate spend using each meter's price, so price a meter before adding it to a
budget. For a preloaded meter, price it first and then click **New budget** on the Budgets page.
When you define a new custom meter with a price, Tidegate immediately prompts you to create a
budget for it. Click **Set up manually**, and the form opens with that meter already selected.

- **Meters**: the meters the budget tracks. If you opened the form from the Budgets page, search
  for and check the meters you want. Unpriced meters can't be selected for a dollar budget.
- **Limit**: the maximum dollar spend allowed before the budget resets.
- **Resets**: how often the budget resets, such as **Every month**.
- **App** (shown once you have apps): apply the budget across all apps or restrict it to a single
  app's keys.

Tidegate suggests an **Id** based on your selections. Open **Advanced** to filter the budget by
labels, scope it to a specific environment (once you have more than one), or split it by a label
key (for example, one limit per customer). Click **Define budget**. See [Budgets](budgets.md) for
full details on each option.

## Reserve from the service

Before making a paid API call, have your service reserve the estimated cost using its API key:

```sh
curl -X POST https://tidegate.attune.inc/tenants/$TIDEGATE_ORGANIZATION/reservations \
  -H "Authorization: Bearer $TIDEGATE_KEY" \
  -H "Content-Type: application/json" \
  -d '{ "id": "summary-8f14e45f", "quantities": { "openai-gpt5-input": 4000 }, "labels": {} }'
```

Every reservation must include `labels` (pass `{}` if you don't have any), since budgets filter
and split on them.

A `200` response means every matching budget had room and the spend has been recorded, so proceed with
the vendor call. A `429` means a budget denied the request and nothing was charged. Once the
vendor call finishes, your service can settle the reservation with the actual usage. See
[Calling Tidegate from a service](services.md) for both endpoints and error handling.

You'll now see the spend appear against the budget's current window on the Budgets page.

## Next

- [Invite your teammates](organizations.md#inviting-people).
- [Connect an agent](agents.md) to inspect spend and manage budgets from your editor.
- Explore spend by app, environment, vendor, meter, or label on the [Spend](spend.md) page.
- Review what your plan includes in [Plans and billing](plans.md).
