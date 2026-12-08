import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import type { ReactNode } from "react";
import {
  type Actor,
  type Change,
  type GitHubSettings,
  type HistoryEntry,
  type Price,
  SUBJECT,
} from "../../src/model.ts";
import { Card, Code, Empty, ErrorMessage, Loading, PageHeader } from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import {
  alertList,
  cadence,
  clock,
  day,
  dollars,
  labels,
  price,
  tiers,
  quantity,
  since,
} from "../lib/format.ts";
import { actorNames, budgetNames } from "../lib/history.ts";
import { channelPosts } from "../lib/slack-channels.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

/** The history's first page: its newest changes. */
const NEWEST: number | null = null;

export default function HistoryPage() {
  const tenant = useTenant();
  const history = useInfiniteQuery({
    queryKey: queryKeys.history(tenant.id),
    queryFn: ({ pageParam }) =>
      run(
        client.tenant.history({
          params: { tenant: tenant.id },
          query: pageParam === null ? {} : { before: pageParam },
        }),
      ),
    initialPageParam: NEWEST,
    getNextPageParam: (page) => page.next,
  });
  const entries = history.data?.pages.flatMap((page) => page.entries) ?? [];
  const names = useActorNames(entries);
  const budgets = useQuery({
    queryKey: queryKeys.budgets(tenant.id),
    queryFn: () => run(client.tenant.budgets({ params: { tenant: tenant.id } })),
  });
  const budgetName = budgetNames(entries, budgets.data ?? []);
  return (
    <>
      <PageHeader
        title="History"
        help={
          <p>
            A read-only audit log of changes to apps, meters, prices, budgets, alerts, keys, and
            people, newest first. Times are in your local time zone.
          </p>
        }
      />
      {history.isPending || names.loading || budgets.isPending ? (
        <Loading />
      ) : entries.length === 0 ? (
        history.isError ? (
          <ErrorMessage error={history.error} />
        ) : (
          <Empty>No activity yet.</Empty>
        )
      ) : (
        <>
          <div className="flex flex-col gap-6">
            {byDay(entries).map((each) => (
              <section key={each.day}>
                <h2 className="mb-2 font-semibold">{each.day}</h2>
                <Card>
                  <ol>
                    {each.entries.map((entry) => (
                      <li
                        className="flex gap-x-4 border-line px-4 py-2 not-first:border-t"
                        key={entry.sequence}
                      >
                        <time
                          className="w-18 shrink-0 text-soft tabular-nums"
                          dateTime={new Date(entry.at).toISOString()}
                        >
                          {clock(entry.at)}
                        </time>
                        <p className="min-w-0 flex-1">
                          <span className="font-medium">{names.of(entry.actor)}</span>
                          {through(entry.actor)} {describe(entry.change, entry.actor, budgetName)}
                        </p>
                      </li>
                    ))}
                  </ol>
                </Card>
              </section>
            ))}
          </div>
          {/* An older page that failed keeps the pages already shown. */}
          {history.isError ? <ErrorMessage error={history.error} /> : null}
          {history.hasNextPage ? (
            <Button
              className="mt-5"
              disabled={history.isFetchingNextPage}
              onClick={() => void history.fetchNextPage()}
            >
              {history.isFetchingNextPage ? "Loading…" : "Load older"}
            </Button>
          ) : null}
        </>
      )}
    </>
  );
}

/** The changes under the day each was made, in the reader's own time zone, in the order given. */
function byDay(
  entries: readonly HistoryEntry[],
): { readonly day: string; readonly entries: readonly HistoryEntry[] }[] {
  const days: { readonly day: string; readonly entries: HistoryEntry[] }[] = [];
  for (const entry of entries) {
    const name = day(entry.at);
    const last = days.at(-1);
    if (last?.day === name) last.entries.push(entry);
    else days.push({ day: name, entries: [entry] });
  }
  return days;
}

/** Who made each change, once the organization's people and keys have loaded. */
function useActorNames(entries: readonly HistoryEntry[]): {
  readonly loading: boolean;
  readonly of: (actor: Actor) => string;
} {
  const tenant = useTenant();
  const members = useQuery({
    queryKey: queryKeys.members(tenant.id),
    queryFn: () => run(client.tenant.members({ params: { tenant: tenant.id } })),
  });
  const keys = useQuery({
    queryKey: queryKeys.keys(tenant.id),
    queryFn: () => run(client.tenant.keys({ params: { tenant: tenant.id } })),
  });
  return {
    loading: members.isPending,
    of: actorNames(entries, members.data ?? [], keys.data ?? []),
  };
}

/** The agent a person acted through, if they did: its client's name, as it registered. */
function through(actor: Actor): ReactNode {
  return actor._tag === "Person" && actor.through?._tag === "Agent" ? (
    <span className="text-soft">, through {actor.through.client},</span>
  ) : null;
}

/**
 * A deployment's summary, with its subject's email where it places `{subject}`, ending as a
 * sentence does.
 */
function summarized(summary: string, subject: string | null): ReactNode {
  const [before, after = ""] = summary.split(SUBJECT);
  const end = /[.!?]$/.test(summary) ? "" : ".";
  return subject === null ? (
    `${summary}${end}`
  ) : (
    <>
      {before}
      <span className="font-medium">{subject}</span>
      {after}
      {end}
    </>
  );
}

/** A role, as a sentence names it. */
const asRole = (role: "admin" | "member") => (role === "admin" ? "an admin" : "a member");

/** The app a key or a budget is for, if it is for one. */
function forApp(app: string | null): ReactNode {
  return app === null ? null : (
    <>
      {" "}
      for app <Code>{app}</Code>
    </>
  );
}

/** The environment a key spends in, or a budget counts, if it counts only one. */
function inEnvironment(environment: string | null): ReactNode {
  return environment === null ? null : (
    <>
      {" "}
      in <Code>{environment}</Code>
    </>
  );
}

/** What a change of a GitHub connection's settings changed, in words. */
function gitHubSettingsChanges(before: GitHubSettings, after: GitHubSettings): string {
  const changes: string[] = [];
  if (before.estimateMinutes !== after.estimateMinutes)
    changes.push(
      `default estimate changed from ${before.estimateMinutes} to ${after.estimateMinutes} minutes`,
    );
  if (before.countFreeMinutes !== after.countFreeMinutes)
    changes.push(
      after.countFreeMinutes
        ? "enabled counting standard runners on public repos"
        : "disabled counting standard runners on public repos",
    );
  const labels = new Set([...Object.keys(before.runnerMeters), ...Object.keys(after.runnerMeters)]);
  for (const label of [...labels].sort()) {
    const was = before.runnerMeters[label];
    const is = after.runnerMeters[label];
    if (was === is) continue;
    changes.push(
      is === undefined
        ? `unmapped runner ${label} (was ${was})`
        : was === undefined
          ? `mapped runner ${label} to ${is}`
          : `remapped runner ${label} from ${was} to ${is}`,
    );
  }
  return changes.length === 0 ? "nothing" : changes.join("; ");
}

/** A budget, by its name. */
const Budget = ({ name }: { readonly name: string }) => <span className="font-medium">{name}</span>;

/**
 * A change, in words after who made it. A budget the change carries only the id of is said by the
 * name `budgetName` finds for it.
 */
function describe(change: Change, actor: Actor, budgetName: (budget: string) => string): ReactNode {
  switch (change._tag) {
    case "AppDefined":
      return (
        <>
          created app <Code>{change.app.id}</Code>.
        </>
      );
    case "AppRemoved":
      return (
        <>
          removed app <Code>{change.app.id}</Code>.
        </>
      );
    case "MeterDefined":
      return (
        <>
          created meter <Code>{change.meter.id}</Code> ({change.meter.vendor}:{" "}
          <Code>{change.meter.vendorMeter}</Code>).
        </>
      );
    case "MeterRemoved":
      return (
        <>
          removed meter <Code>{change.meter.id}</Code> ({change.meter.vendor}:{" "}
          <Code>{change.meter.vendorMeter}</Code>).
        </>
      );
    case "PriceSet":
      return (
        <>
          set price for <Code>{change.price.meter}</Code> to {price(change.price)}
          {tiersOf(change.price)} ({since(change.price.startsAt)}).
        </>
      );
    case "PriceRemoved":
      return (
        <>
          removed price for <Code>{change.price.meter}</Code> ({price(change.price)}
          {tiersOf(change.price)}, {since(change.price.startsAt)}).
        </>
      );
    case "BudgetDefined": {
      const { budget } = change;
      const filters = labels(budget.labels);
      return (
        <>
          created budget <Budget name={budget.name} /> on <Code>{budget.meters.join(", ")}</Code>
          {forApp(budget.app)}
          {inEnvironment(budget.environment)} with a{" "}
          {budget.unit === "microdollars" ? dollars(budget.limit) : quantity(budget.limit)} limit
          {filters.length === 0 ? null : (
            <>
              {" "}
              for <Code>{filters.join(", ")}</Code>
            </>
          )}
          {budget.splitBy.length === 0 ? null : (
            <>
              {" "}
              split by <Code>{budget.splitBy.join(", ")}</Code>
            </>
          )}
          . {cadence(budget.window)}.
        </>
      );
    }
    case "LimitChanged": {
      const amount = change.unit === "microdollars" ? dollars : quantity;
      return (
        <>
          changed limit on <Budget name={budgetName(change.budget)} /> from {amount(change.before)}{" "}
          to {amount(change.after)}.
        </>
      );
    }
    case "BudgetRenamed":
      return (
        <>
          renamed budget <Budget name={change.before} /> to <Budget name={change.after} />.
        </>
      );
    case "BudgetRemoved":
      return (
        <>
          removed budget <Budget name={change.budget.name} />.
        </>
      );
    case "BudgetStatusChanged": {
      const verb =
        change.after === "frozen"
          ? "froze"
          : change.after === "archived"
            ? "archived"
            : change.before === "frozen"
              ? "unfroze"
              : "restored";
      return (
        <>
          {verb} budget <Budget name={budgetName(change.budget)} />.
        </>
      );
    }
    case "BudgetAlertsChanged":
      // Alerts turned off or on read as such; otherwise, what they were and what they are.
      return change.after.length === 0 ? (
        <>
          turned off alerts on <Budget name={budgetName(change.budget)} /> (was{" "}
          {alertList(change.before)}).
        </>
      ) : change.before.length === 0 ? (
        <>
          turned on alerts on <Budget name={budgetName(change.budget)} />: {alertList(change.after)}
          .
        </>
      ) : (
        <>
          changed alerts on <Budget name={budgetName(change.budget)} /> from{" "}
          {alertList(change.before)} to {alertList(change.after)}.
        </>
      );
    case "AlertAddressSet":
      return (
        <>
          set the alert address to <span className="font-medium">{change.address}</span> and sent a
          confirmation link.
        </>
      );
    case "AlertAddressRemoved":
      return (
        <>
          removed the alert address <span className="font-medium">{change.address}</span>.
        </>
      );
    case "SlackChannelAdded":
      return (
        <>
          added Slack channel <span className="font-medium">{change.channel}</span> in{" "}
          {change.workspace} for {channelPosts(change.alerts, change.accessChanges, budgetName)}.
        </>
      );
    case "SlackChannelAlertsChanged":
      return (
        <>
          updated alerts for Slack channel <span className="font-medium">{change.channel}</span> in{" "}
          {change.workspace} from{" "}
          {channelPosts(change.before, change.accessChangesBefore, budgetName)} to{" "}
          {channelPosts(change.after, change.accessChangesAfter, budgetName)}.
        </>
      );
    case "SlackChannelRemoved":
      return (
        <>
          removed Slack channel <span className="font-medium">{change.channel}</span> in{" "}
          {change.workspace}.
        </>
      );
    case "GitHubConnected":
      return (
        <>
          connected GitHub account{" "}
          <span className="font-medium">{change.installation.account.login}</span>.
        </>
      );
    case "GitHubSettingsChanged":
      return (
        <>
          updated GitHub metering settings for{" "}
          <span className="font-medium">{change.installation.account.login}</span>:{" "}
          {gitHubSettingsChanges(change.before, change.after)}.
        </>
      );
    case "GitHubDisconnected":
      return (
        <>
          disconnected GitHub account{" "}
          <span className="font-medium">{change.installation.account.login}</span> and revoked its
          key.
        </>
      );
    case "KeyCreated":
      return (
        <>
          created {change.key.role} key <span className="font-medium">{change.key.name}</span>
          {forApp(change.key.app)}
          {inEnvironment(change.key.environment)}.
        </>
      );
    case "KeyRevoked":
      return (
        <>
          revoked {change.key.role} key <span className="font-medium">{change.key.name}</span>
          {forApp(change.key.app)}
          {inEnvironment(change.key.environment)}.
        </>
      );
    case "MemberAdded":
      // Someone who added themselves joined.
      return actor._tag === "Person" && actor.user === change.member.person ? (
        <>joined the organization as {asRole(change.member.role)}.</>
      ) : (
        <>
          added <span className="font-medium">{change.member.email}</span> as{" "}
          {asRole(change.member.role)}.
        </>
      );
    case "MemberRoleChanged":
      return (
        <>
          changed <span className="font-medium">{change.email}</span>'s role from {change.before} to{" "}
          {change.after}.
        </>
      );
    case "MemberRemoved":
      // Someone who removed themselves left.
      return actor._tag === "Person" && actor.user === change.member.person ? (
        <>left the organization.</>
      ) : (
        <>
          removed <span className="font-medium">{change.member.email}</span> (was{" "}
          {asRole(change.member.role)}).
        </>
      );
    case "Deployment":
      return summarized(change.summary, change.subject);
  }
}

/** A price's tiers, after its ordinary rate in a sentence, or nothing for a price without. */
function tiersOf(priced: Price): string {
  const line = tiers(priced);
  return line === null ? "" : `, ${line}`;
}
