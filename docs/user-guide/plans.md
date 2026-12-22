---
title: "Plans and billing"
summary: "Hosted Tidegate plans (Free, Pro, and Enterprise): what counts as a request, overage behavior, spend retention, and managing billing."
order: 19
---

# Plans and billing

This page applies to Attune's hosted Tidegate service at `tidegate.attune.inc` (available to
organizations in the United States). Self-hosted deployments have no plans, request quotas, or
billing.

| Plan       | Price           | Monthly requests | Spend retention |
| ---------- | --------------- | ---------------- | --------------- |
| Free       | $0              | 500,000          | 45 days         |
| Pro        | $100/month      | 20,000,000       | 1 year          |
| Enterprise | Custom contract | Per contract     | Per contract    |

Every plan includes unlimited users and every feature described in this guide. Self-serve
organizations start on the Free plan ([Getting started](getting-started.md)). Organizations
provisioned directly by Attune use their contracted plan.

For organizations on a plan, **Settings > Billing** shows your current tier, monthly request usage
against your quota, up to 12 prior months of request counts alongside each month's quota, and your
spend retention window. Everyone in the organization can view the Billing page, while only admins
can upgrade or manage payment settings ([People and roles](people.md)).

## What counts as a request

A request is any [reservation](reservations.md) evaluated by your budgets, whether granted or
denied. Settling a reservation afterward does not count as a second request.

- **Denials count.** Every denied reservation counts as a request, and retrying a denied ID
  re-evaluates budgets and counts again.
- **Idempotent retries on grants count once.** Resending a reservation ID that was already granted
  returns the original grant immediately without re-evaluating budgets, so retries don't inflate
  your request count.
- **A denied GitHub Actions job counts twice if it ran.** Tidegate's GitHub App counts the denial,
  then records the minutes the job used before it stopped as a second reservation
  ([GitHub Actions](github-actions.md#what-a-denial-stops)).
- **Validation and auth errors are free.** Requests rejected before budget evaluation (such as an
  undefined meter, a conflicting reservation ID, or an invalid API key) don't count.
- **Reads and configuration changes are free.** Spend reports, web app browsing, agent reads, API
  reads, and changes to meters, budgets, keys, or people never count.

Usage resets each calendar month in UTC, regardless of when you upgraded. Counts refresh hourly,
and the Billing page notes the last update time in your local time zone (for example, "Counted as
of 2\:00 PM.").

## Near and over your limit

Because a Tidegate denial stops your services from making paid API calls, exceeding your plan's
request quota, or experiencing a failed payment, never causes Tidegate to reject reservations.

- **At 80%** of your monthly quota, admins see a banner across the web app (for example, "You've
  used 82% of this month's 500,000 requests on Free.") with an **Upgrade to Pro** button (or
  **Contact us** on Pro and Enterprise).
- **At 100%,** everyone in the organization sees a banner (such as "This organization has reached
  this month's 500,000 requests on Free: 512,340 so far. Nothing is refused.") alongside the same
  button for admins. Reservations continue to be governed solely by your [budgets](budgets.md).
- **Sustained overages:** if usage stays above your plan limit, Attune may reach out to your
  admins about upgrading to a plan that fits. If overages continue after that, Attune may suspend
  or close the organization as permitted by the [Terms](https://tidegate.attune.inc/terms).

## How long spend is kept

Your plan sets your organization's spend retention window: 45 days on Free, 1 year on Pro, and per
contract on Enterprise. See [Data retention](retention.md) for purge details and safeguards; in
particular, the current month and previous month are always retained in full on every plan.

When you downgrade to a shorter retention window (for example, when Pro ends), your previous
retention window stays in effect for the rest of the current calendar month and all of the next
month. After that grace period, the shorter window takes effect and older spend is permanently
deleted.

## Upgrading to Pro

To upgrade, an admin clicks **Upgrade to Pro** on **Settings > Billing**. This opens Stripe
Checkout to collect a billing email, payment method, billing address, and optional tax ID or promo
code. Pro is $100 USD/month plus applicable sales tax, billed monthly starting on the upgrade
date.

After checkout, Stripe redirects you back to the Billing page, which updates to Pro as soon as
Stripe confirms payment (usually before the page finishes loading). While confirmation is pending,
the page displays a waiting message and hides **Upgrade to Pro**; trying to upgrade again from
another tab or banner is blocked to prevent duplicate charges. If confirmation takes more than two
minutes, refresh the page after a few minutes rather than paying again.

Pro takes effect immediately: your current month's usage counts against Pro's 20,000,000 request
quota, and spend retention extends to 1 year right away.

## Paying, invoices, and cancelling

Once an organization has visited Stripe Checkout, **Manage billing** appears on the Billing page
(and stays available even after Pro ends so you can still access past invoices). Clicking it opens
Stripe's customer portal, where an admin can:

- Update the payment card
- View and download past invoices
- Cancel Pro

Stripe emails receipts and failed-payment alerts to the billing email entered at checkout;
Tidegate does not send billing emails itself.

**Cancelling** takes effect at the end of your current paid billing period. Your organization
remains on Pro until then (with the end date displayed on the Billing page), then drops back to
Free. No partial-period refunds are issued except as provided in the
[Terms](https://tidegate.attune.inc/terms). See [How long spend is kept](#how-long-spend-is-kept)
for how downgrading affects historical spend.

**If a payment fails,** your organization stays on Pro while Stripe retries the charge for up to
two weeks. Admins see a banner at the top of every page ("Your last payment for Pro failed. Stripe
will try it again; update the card to keep Pro.") with a **Manage billing** link to update the card.
If all retries fail, Stripe cancels Pro and your organization reverts to Free.

**Closing your organization** ([Closing](organizations.md#closing)) cancels Pro immediately with
no refund for the remaining period except as provided in the Terms. If Attune later reopens the
organization, it resumes on Free and an admin will need to upgrade again.

## Enterprise

Enterprise plans are custom contracts with Attune covering request volume, retention window, and
pricing. The Billing page displays your contracted monthly requests, retention period, and either
the contract end date or that it renews until ended. To adjust an Enterprise plan or upgrade from
Pro, click **Contact Attune** on the Billing page.

Moving to Enterprise does not automatically cancel an existing Pro Stripe subscription. **Manage
billing** remains available on the Billing page so an admin can cancel Pro in Stripe and continue
downloading old invoices.

## Support

Anyone can ask questions or report issues in Tidegate's public GitHub community at
[tidegate.attune.inc/community](https://tidegate.attune.inc/community); just leave out API keys and
customer data. Pro customers can also email
[support@tidegate.attune.inc](mailto:support@tidegate.attune.inc) or use their shared Slack
channel with Attune. Enterprise support follows your contract. Regardless of plan, email
[support@tidegate.attune.inc](mailto:support@tidegate.attune.inc) for anything private, including
security disclosures or billing questions.
