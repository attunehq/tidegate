---
title: "GitHub Actions"
summary: "Cap CI spend by metering GitHub Actions jobs with Tidegate's GitHub App or workflow action and stopping jobs that exceed a budget."
order: 12
---

# GitHub Actions

GitHub bills each workflow job per minute based on its runner type, rounding each job up to the
next whole minute. Tidegate caps CI minutes the same way it caps any other API spend: each job
reserves estimated minutes before running, budgets grant or deny it, and Tidegate settles the
actual minutes once the job finishes.

Your organization already includes pre-priced meters for all GitHub Actions runners at GitHub's
list rates ([Meters](meters.md#github-actions-github)). You can meter jobs in two ways:

- **Tidegate's GitHub App:** installed once on your GitHub organization, it automatically meters
  every job across all repositories it has access to and cancels workflow runs when a budget is
  exhausted. It runs outside your workflows, so your repositories don't need any changes and there
  is no step for a workflow edit to remove ([What the App guarantees](#what-the-app-guarantees)).
- **The workflow action** ([`attunehq/tidegate-action`](https://github.com/attunehq/tidegate-action)):
  added as the first step of each job you want to cap. Nothing needs to be installed at the org
  level, but every workflow must include the step and a workflow edit can remove it.

Use the GitHub App if your Tidegate deployment has it enabled (check **Settings > GitHub**). You
can run both while migrating. Give the action's key the same app and environment as the App's
connection so each job is counted only once ([With the App](#with-the-app)).

## The GitHub App

GitHub sends Tidegate webhook events for every job in repositories where the App is installed.
Tidegate reserves estimated minutes when a job is queued, cancels the workflow run if a budget
denies it, and counts the minutes the job ran once it completes. Each job becomes a regular
[reservation](reservations.md) that counts against your [budgets](budgets.md) and appears on the
Spend page.

### What the App guarantees

For every job GitHub tells Tidegate about whose runner
[has a meter](#which-meter-a-job-counts-on):

- **Your budgets decide on the job's whole estimate,** as long as Tidegate hears about the job
  before it finishes. If something else already reserved the job (such as the action), that
  reservation counts only as far as it goes, and the App reserves the rest.
- **A denied job is stopped.** Tidegate cancels its workflow run. If the denied job is still going 5
  minutes later, Tidegate force-cancels the run, which overrides the workflow's own `if` conditions.
- **Every minute a job ran is counted once it completes, whatever happened to its reservation.**
  That includes minutes a denied job used before it stopped, and minutes left out by a reservation
  that was settled too low. They are counted even if they put a budget over its limit or the budget
  is frozen, because GitHub bills for them either way.

A reservation holds room in your budgets only until it is settled. If a job's reservation is settled
while the job is still running, any room it held beyond the settled minutes is free for other jobs
until the job completes, when its real minutes are counted. If a reservation is settled at more
minutes than the job ran, the higher number stays.

[What it can miss](#what-it-can-miss) covers lost events, runners without a meter, and requests
GitHub refuses.

### Connecting GitHub

Go to **Settings > GitHub**:

1. Follow the link to **install the App** on your GitHub organization (or personal account), and
   select either all repositories or the specific ones you want to meter.
2. GitHub redirects you back to Tidegate, where you can **connect** the installation by choosing
   the [app](apps.md) and [environment](environments.md) its jobs should spend under.

Connecting requires a Tidegate admin whose linked GitHub account is an owner of the target GitHub
organization (or the personal account itself). Link your GitHub account first under
**Settings > Your account**. Tidegate verifies ownership with GitHub because connecting gives your
budgets the power to cancel that GitHub organization's workflow runs.

If connecting fails:

- **"Your linked GitHub account doesn't own that GitHub App installation"** means the App isn't
  installed there, its installation is suspended, or your linked GitHub account isn't in that GitHub
  organization. Check that the installation still exists on GitHub and isn't suspended, and that you
  linked the right GitHub account.
- **"Your linked GitHub account isn't an owner of"** the organization means you're a member of it but
  not an owner. Ask one of its owners to connect it.

Each GitHub installation connects to a single Tidegate organization. Connecting automatically
creates a spender [API key](keys.md) named after the GitHub account that Tidegate uses internally
to record job reservations. It appears on the Keys page with its last-used timestamp (and both the
key and connection appear in [History](history.md)), though its secret is never exposed.

### Which meter a job counts on

Each job is charged to the meter matching its runner:

- **Standard GitHub runners** (`ubuntu-latest`, `ubuntu-24.04-arm`, `windows-2025`,
  `macos-15-xlarge`, etc.) map automatically to their corresponding meter, such as
  `github.actions-linux.minutes`. Labels match regardless of case, as they do on GitHub.
- **Larger runners** use custom labels your organization chose (like `ubuntu-8core`) that don't
  indicate runner size. Map each custom label to its meter (such as `github.linux-8-core.minutes`)
  in the connection's settings. Until mapped, those jobs aren't metered, and the GitHub settings page
  lists unmapped labels along with how many jobs ran on them in the past week. A job that targets a
  [runner group](https://docs.github.com/en/actions/how-tos/write-workflows/choose-where-workflows-run/choose-the-runner-for-a-job)
  without any label has nothing to map, so add a label to its `runs-on` to meter it.
- **Self-hosted runners** aren't billed by GitHub and are skipped by default unless you map
  `self-hosted` to a meter in the connection's settings.
- **Public repositories:** GitHub doesn't bill standard runners on public repos, so Tidegate skips
  them unless you enable counting them in settings. Larger runners on public repos are billed and
  counted automatically.

Jobs whose meter has been deleted, or that hit a dollar budget on an unpriced meter, are skipped.

### Estimates

Because a job's duration isn't known upfront, Tidegate learns from recent runs: for each distinct
job (by repository, workflow, job name, and matrix values), it reserves the second-longest
duration from the last 10 completed runs, preventing a single hung job from inflating every future
estimate. Jobs Tidegate hasn't seen finish yet use the connection's default estimate (10 minutes,
configurable in settings).

When the job finishes, Tidegate settles the reservation with the billable minutes GitHub reports
(from runner start to finish, rounded up to a whole minute). If a job runs longer than estimated,
settling can push a budget past its limit and cause subsequent jobs to be denied. A job Tidegate
first hears about after it finished is counted without asking your budgets, since it can no longer
be stopped.

### What a denial stops

When a budget denies a job, Tidegate cancels the entire workflow run (GitHub's API only cancels
whole runs, not individual jobs). It starts with a standard cancellation, so cleanup steps with
`if: always()` still run. A denied run gets 5 minutes to clean up. If the denied job is still going
after that, Tidegate force-cancels the run, which stops it whatever its `if` conditions say. If the
denied job stops in time, other jobs in the run that your budgets granted can finish their cleanup
steps, and their minutes are counted as usual.

Cancellation lands a few seconds after queuing, so a runner may already have picked up the job. The
minutes a denied job runs, including its cleanup, count against your budgets even though they put
them over their limits. The job then appears on the Spend page as a reservation as well as counting
as a denial, so it counts as two [requests](plans.md) toward your plan.

### The page

Each connection on **Settings > GitHub** shows a 7-day breakdown of jobs: reserved, denied (with
cancelled runs), reserved by the action, not metered, and failed. A failed job is one Tidegate has
tried and failed to process at least 10 times (about 20 minutes), such as when GitHub rejects a
cancellation. Tidegate keeps trying for about 6 hours; your Tidegate operator can inspect the details.

Admins can update a connection's settings (default estimate, public-repo standard runners, and
runner label mappings) or disconnect it. Disconnecting revokes its API key, and revoking that key
on the Keys page disconnects it as well. Past reservations remain, while future jobs stop being
metered or cancelled. If the App is uninstalled from GitHub, the page reflects that.

### What it can miss

GitHub does not automatically retry failed webhook deliveries, so Tidegate knows only what reaches
it:

- If a job's queued event is lost, Tidegate still counts the job's minutes when its completion
  arrives, though no budget could stop the run.
- If a job's completion is lost, a granted job stays counted at its estimate, or at what its
  reservation was settled at, and the minutes a denied job used aren't counted. A denied run is still
  force-cancelled after 5 minutes.
- If all webhooks for a job are lost, it isn't recorded.

Your Tidegate operator can redeliver missed webhooks from the GitHub App's settings.

Some jobs GitHub does report are also missed:

- Jobs on runners without a meter aren't counted or stopped. That includes jobs that target a runner
  group without a label ([Which meter a job counts on](#which-meter-a-job-counts-on)).
- If GitHub can't be reached or refuses a cancellation, the denied run continues until a retry
  succeeds. Tidegate retries for about 6 hours, and the GitHub settings page counts the job as failed
  after about 20 minutes.
- If a job's meter is deleted, or a dollar budget starts counting it while it has no price, before
  the job finishes, any minutes the job's reservation doesn't already hold aren't counted.

## The action

1. Create a spender [API key](keys.md) and save it as an Actions secret (for example,
   `TIDEGATE_KEY`) on your repository or GitHub organization.
2. Add the action as the first step of each job you want to cap, and match `timeout-minutes` to
   the reserved `minutes`:

```yaml
jobs:
  test:
    runs-on: ubuntu-latest
    timeout-minutes: 30
    permissions:
      contents: read
      actions: read
    steps:
      - uses: attunehq/tidegate-action@v1
        with:
          organization: org_0123456789abcdef01234567
          key: ${{ secrets.TIDEGATE_KEY }}
          minutes: 30
          if-unavailable: allow
      - uses: actions/checkout@v4
      # ...
```

The action detects the job's runner and reserves `minutes` against its meter. If denied by a
budget, the step fails (naming the budget) and dependent jobs are skipped. When the job ends
(whether it passes, fails, or is cancelled), the action settles the actual minutes used, rounded
up to match GitHub's billing.

Setting `timeout-minutes` equal to `minutes` ensures a job can never run longer than it reserved,
so granted jobs won't overshoot your budget. Denied jobs still incur the ~1 minute GitHub bills to
boot the runner and execute the check.

The `if-unavailable` input is required: choose `allow` to let jobs run or `deny` to fail them if
Tidegate is unreachable or no API key is available (for example, on pull requests from forks,
which don't receive secrets). Configuration errors (such as a revoked key, an undefined meter, or a
larger runner missing a `meter` input) always fail the job regardless of `if-unavailable`, so
misconfigurations can't silently disable metering.

The action requires `actions: read` permission to look up the job's runner and start time. It
skips standard runners in public repositories unless you set `count-free-minutes: true`, and skips
self-hosted runners unless you specify a `meter`. For larger runners with custom labels, pass the
target meter via `meter` (for example, `github.linux-8-core.minutes`).

### With the App

The GitHub App and the workflow action use the same reservation ID, meter, and labels for a given
job. If the action's API key has the same [app](apps.md) and [environment](environments.md) as the
App's connection, each job is counted once:

- If the App reserves the job first, the action finds its reservation and backs off.
- If the action reserves the job first, the App reserves only the minutes of its own estimate that
  the action's reservation doesn't cover. The GitHub settings page tracks a job the action covered
  completely as "reserved by action".
- Once the job completes, the App settles the action's reservation if the action hasn't, and
  counts any minutes the action's settlement left out.

If the action's key has a different app or environment, or the action reserves on a different
`meter`, the two reservations count toward different budgets and spend, so the job is counted by
both.

GitHub gives the action a different `github.branch` than it gives the App for two kinds of
workflow. Each job is still counted once, but minutes the action reserved have the action's label,
which a budget filtered or split by `github.branch` goes by:

- **Pull request reviews** (`pull_request_review` and `pull_request_review_comment`): the action
  sees the pull request's merge ref, such as `12/merge`, or the branch it was merged into once it is
  merged. If that branch isn't the repository's default branch, the job is counted by both.
- **Deployments created from a commit** (`deployment` and `deployment_status`): the action sees no
  branch.

## What each job carries

Each job's reservation ID is `github-actions:<job_id>`. Minutes the App counts beside another
reservation, or that no reservation covered, are recorded under an internal ID that Tidegate doesn't
show. Both include these labels for filtering, splitting budgets, and [Spend](spend.md) breakdowns:

| Label               | Description                                                  |
| ------------------- | ------------------------------------------------------------ |
| `github.repository` | Repository name, such as `attunehq/tidegate`.                |
| `github.workflow`   | Workflow file path, such as `.github/workflows/ci.yml`.      |
| `github.job`        | Job name as displayed in GitHub, including matrix values.    |
| `github.actor`      | GitHub username that triggered the run.                      |
| `github.event`      | Triggering event, such as `push` or `pull_request`.          |
| `github.branch`     | Branch name (head branch for pull requests, or the git ref). |

With the workflow action, you can add up to 10 custom labels via the `labels` input as `key=value`
lines (custom keys cannot start with `github.`).

## Budgets for CI

Create a [dollar budget](budgets.md) covering all GitHub meters to cap total CI spend regardless
of which runners your jobs use. Useful ways to slice it:

- **Per person, per day:** split by `github.actor` with a daily window so every developer, bot, or
  coding agent gets an individual daily cap and a runaway loop can't exhaust everyone else's CI.
- **Per repository, per month:** filter by `github.repository`.
- **Per workflow:** filter by `github.workflow` to isolate expensive pipelines like nightly builds.

## What it doesn't do

Like any client-side Tidegate check, the workflow action is advisory: if a job omits it, it isn't
counted. On pull requests from branches in the same repository, GitHub runs the PR's version of the
workflow file, meaning a PR could remove the step. The GitHub App doesn't depend on the workflow
file, but it only sees events GitHub delivers for installed repositories, and it can only stop a job
after GitHub has queued it. In either setup, keep GitHub's built-in Actions spending limit enabled
with "Stop usage" as a hard backstop, and use Tidegate for fine-grained limits GitHub doesn't
support: per person, per workflow, and per day.

Spend is calculated at GitHub's list prices. Because GitHub doesn't charge for the free minutes
included in your plan each month, Tidegate's totals will be higher than your GitHub invoice until
those included minutes are used up.
