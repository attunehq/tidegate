import { useQuery } from "@tanstack/react-query";
import { Result } from "effect";
import { useId, useState } from "react";
import {
  type AppId,
  type BudgetId,
  type ChannelAlerts,
  ChannelPosts,
  type SlackChannel,
} from "../../src/model.ts";
import { allowsAlerts } from "../../src/alerts.ts";
import { useCan } from "../lib/access.ts";
import { run } from "../lib/api.ts";
import { useFormChange } from "../lib/change.ts";
import { client } from "../lib/client.ts";
import { cn } from "../lib/cn.ts";
import { useSlackOn } from "../lib/features.ts";
import { decodeForm, Invalid } from "../lib/form.ts";
import { channelGets, OUTCOMES, type Outcome, PROBLEMS } from "../lib/slack-channels.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";
import { Confirm } from "./confirm.tsx";
import { FormDialog } from "./form-dialog.tsx";
import { Card, Empty, ErrorMessage, Loading, sectionTitle } from "./page.tsx";
import { Help } from "./ui/help.tsx";
import { type MenuAction, RowMenu } from "./ui/menu.tsx";

// The Slack channels the organization's budget alerts and access changes are posted to, on the
// Alerts page. Admins (the members capability) add one by choosing it at Slack, change what it
// gets (which budgets' alerts, and whether access changes), and remove it; everyone else reads
// them.

const box = "size-4 shrink-0 accent-accent";

/** The Slack channels, and how adding one ended, if the page was opened from Slack's answer. */
export function SlackChannels({
  outcome,
  onDismiss,
}: {
  readonly outcome: Outcome | undefined;
  readonly onDismiss: () => void;
}) {
  const tenant = useTenant();
  const canRead = useCan("audit");
  const canManage = useCan("members");
  const slackOn = useSlackOn();
  const heading = useId();
  const channels = useQuery({
    queryKey: queryKeys.slackChannels(tenant.id),
    queryFn: () => run(client.tenant.slackChannels({ params: { tenant: tenant.id } })),
    enabled: canRead,
  });
  if (!canRead) return null;
  return (
    <section aria-labelledby={heading}>
      <div className="mb-2.5 flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-1.5">
          <h2 className={sectionTitle} id={heading}>
            Slack channels
          </h2>
          <Help>
            Post {tenant.name}'s budget alerts and access changes to Slack. Each channel can follow
            all budgets, specific budgets and apps, or none, and can get access changes too.
          </Help>
        </div>
        {canManage && slackOn === true ? <AddChannel /> : null}
      </div>
      {outcome === undefined ? null : (
        <output
          className={cn(
            "mb-3 flex items-start justify-between gap-3 rounded-lg border px-4 py-2.5 text-[13px]",
            outcome === "added"
              ? "border-line bg-panel text-ink"
              : "border-near-text/30 bg-near-wash text-near-text",
          )}
        >
          <span>{OUTCOMES[outcome]}</span>
          <button className="shrink-0 text-soft hover:text-ink" onClick={onDismiss} type="button">
            Dismiss
          </button>
        </output>
      )}
      {channels.isPending || slackOn === undefined ? (
        <Loading />
      ) : channels.isError ? (
        <ErrorMessage error={channels.error} />
      ) : channels.data.length === 0 ? (
        <Empty>
          {!slackOn
            ? "Slack alerts aren't enabled on this server."
            : canManage
              ? "No Slack channels connected yet."
              : "No Slack channels connected yet. Ask an admin to add one."}
        </Empty>
      ) : (
        <Card>
          <ul>
            {channels.data.map((channel) => (
              <ChannelRow
                canManage={canManage}
                channel={channel}
                key={`${channel.workspaceId}/${channel.channelId}`}
              />
            ))}
          </ul>
        </Card>
      )}
    </section>
  );
}

/** A budget's name by its id, once the budgets arrive, and its id until then or once it's gone. */
function useBudgetNames(): (budget: string) => string {
  const tenant = useTenant();
  const budgets = useQuery({
    queryKey: queryKeys.budgets(tenant.id),
    queryFn: () => run(client.tenant.budgets({ params: { tenant: tenant.id } })),
  });
  return (budget) =>
    budgets.data?.find((each) => each.definition.id === budget)?.definition.name ?? budget;
}

function ChannelRow({
  channel,
  canManage,
}: {
  readonly channel: SlackChannel;
  readonly canManage: boolean;
}) {
  const [dialog, setDialog] = useState<"change" | "remove" | null>(null);
  const close = () => setDialog(null);
  const nameOf = useBudgetNames();
  const actions: MenuAction[] = [
    { label: "Change alerts", onSelect: () => setDialog("change") },
    { label: "Remove", onSelect: () => setDialog("remove"), destructive: true },
  ];
  return (
    <li className="flex items-start justify-between gap-4 border-line px-4 py-3 not-first:border-t">
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-medium break-all">{channel.channel}</span>
          <span className="text-[13px] text-soft">in {channel.workspace}</span>
          {channel.problem === null ? null : (
            <span className="rounded-full bg-near-wash px-2 py-px text-xs font-medium text-near-text">
              Not posting
            </span>
          )}
        </div>
        <div className="text-[13px] text-soft">
          Budget alerts: {channelGets(channel.alerts, nameOf)}.
        </div>
        {channel.accessChanges ? (
          <div className="text-[13px] text-soft">Access changes: on.</div>
        ) : null}
        {channel.problem === null ? null : (
          <div className="mt-1 text-[13px] text-near-text">{PROBLEMS[channel.problem]}</div>
        )}
      </div>
      {canManage ? <RowMenu actions={actions} label={`Actions for ${channel.channel}`} /> : null}
      {dialog === "change" ? <ChangeAlerts channel={channel} onClose={close} /> : null}
      {dialog === "remove" ? <RemoveChannel channel={channel} onClose={close} /> : null}
    </li>
  );
}

/**
 * What the form chose, as the API takes it: every budget's alerts, the budgets and apps checked
 * (at least one), or none; and whether access changes. A channel gets one or both.
 */
function readPosts(form: FormData): Result.Result<ChannelPosts, Invalid> {
  const accessChanges = form.get("access") === "on";
  const scope = form.get("scope");
  if (scope === "All") return decodeForm(ChannelPosts, { alerts: { _tag: "All" }, accessChanges });
  if (scope === "None") {
    if (!accessChanges)
      return Result.fail(new Invalid("Choose budget alerts, access changes, or both."));
    return decodeForm(ChannelPosts, { alerts: { _tag: "None" }, accessChanges });
  }
  const budgets = form.getAll("budget");
  const apps = form.getAll("app");
  if (budgets.length === 0 && apps.length === 0)
    return Result.fail(new Invalid("Select at least one budget or app, or choose All budgets."));
  return decodeForm(ChannelPosts, { alerts: { _tag: "Chosen", budgets, apps }, accessChanges });
}

/** Adds a channel: chooses what it gets here, then sends the admin to Slack to choose it. */
function AddChannel() {
  const tenant = useTenant();
  const form = useFormChange({
    call: (payload: ChannelPosts) =>
      client.tenant.startSlackInstall({ params: { tenant: tenant.id }, payload }),
    touches: [],
    // Slack asks which channel, then sends the admin back to this page.
    onSuccess: ({ url }) => globalThis.location.assign(url),
  });
  return (
    <FormDialog
      {...form}
      description="Choose which alerts to send, then pick the channel in Slack."
      onSubmit={(data) => form.submit(readPosts(data))}
      submit="Continue to Slack"
      title="Add Slack channel"
      trigger="Add channel"
      wide
    >
      <AlertsPicker accessChanges={false} current={{ _tag: "All" }} />
    </FormDialog>
  );
}

function ChangeAlerts({
  channel,
  onClose,
}: {
  readonly channel: SlackChannel;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: (payload: ChannelPosts) =>
        client.tenant.setSlackChannelAlerts({
          params: { tenant: tenant.id, workspace: channel.workspaceId, channel: channel.channelId },
          payload,
        }),
      touches: [queryKeys.slackChannels(tenant.id)],
    },
    onClose,
  );
  return (
    <FormDialog
      {...form}
      description={`Choose which alerts post to ${channel.channel} in ${channel.workspace}.`}
      onSubmit={(data) => form.submit(readPosts(data))}
      submit="Save"
      title={`Alerts for ${channel.channel}`}
      wide
    >
      <AlertsPicker accessChanges={channel.accessChanges} current={channel.alerts} />
    </FormDialog>
  );
}

/** Every budget's alerts, the budgets and apps checked, or none; and whether access changes. */
function AlertsPicker({
  current,
  accessChanges,
}: {
  readonly current: ChannelAlerts;
  readonly accessChanges: boolean;
}) {
  const tenant = useTenant();
  const params = { tenant: tenant.id };
  const [scope, setScope] = useState(current._tag);
  const budgets = useQuery({
    queryKey: queryKeys.budgets(tenant.id),
    queryFn: () => run(client.tenant.budgets({ params })),
  });
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params })),
  });
  const chosen = current._tag === "Chosen" ? current : { budgets: [], apps: [] };
  return (
    <div className="flex flex-col gap-4">
      <fieldset className="flex flex-col gap-2">
        <legend className="mb-1 text-[13px] font-medium">Budget alerts</legend>
        <label className="flex items-start gap-2">
          <input
            checked={scope === "All"}
            className={cn(box, "mt-0.5")}
            name="scope"
            onChange={() => setScope("All")}
            type="radio"
            value="All"
          />
          <span className="font-medium">
            All budgets
            <span className="block text-[13px] font-normal text-soft">
              Includes any budgets added later.
            </span>
          </span>
        </label>
        <label className="flex items-start gap-2">
          <input
            checked={scope === "Chosen"}
            className={cn(box, "mt-0.5")}
            name="scope"
            onChange={() => setScope("Chosen")}
            type="radio"
            value="Chosen"
          />
          <span className="font-medium">
            Selected budgets and apps
            <span className="block text-[13px] font-normal text-soft">
              Selecting an app includes any future budgets for it.
            </span>
          </span>
        </label>
        <label className="flex items-start gap-2">
          <input
            checked={scope === "None"}
            className={cn(box, "mt-0.5")}
            name="scope"
            onChange={() => setScope("None")}
            type="radio"
            value="None"
          />
          <span className="font-medium">None</span>
        </label>
        {scope === "Chosen" ? (
          budgets.isPending || apps.isPending ? (
            <Loading />
          ) : budgets.isError ? (
            <ErrorMessage error={budgets.error} />
          ) : apps.isError ? (
            <ErrorMessage error={apps.error} />
          ) : (
            <div className="mt-1 grid gap-3 sm:grid-cols-2">
              <Choices
                chosen={chosen.budgets}
                empty="No budgets yet."
                // Those that can alert: not archived, and with windows of a day or longer.
                choices={budgets.data
                  .filter(
                    (budget) =>
                      budget.status !== "archived" && allowsAlerts(budget.definition.window.length),
                  )
                  .map(({ definition }) => ({ value: definition.id, label: definition.name }))}
                label="Budgets"
                name="budget"
              />
              <Choices
                chosen={chosen.apps}
                empty="No apps yet."
                choices={apps.data.map((app) => ({ value: app.id, label: app.id, code: true }))}
                label="Apps"
                name="app"
              />
            </div>
          )
        ) : null}
      </fieldset>
      <label className="flex items-start gap-2 border-t border-line pt-4">
        <input
          className={cn(box, "mt-0.5")}
          defaultChecked={accessChanges}
          name="access"
          type="checkbox"
        />
        <span className="font-medium">
          Access changes
          <span className="block text-[13px] font-normal text-soft">
            Post when people join, leave, or change roles, and when API keys are created or revoked.
          </span>
        </span>
      </label>
    </div>
  );
}

/** A box to check: its value, what it says, and whether that's an id, set as code. */
interface Choice {
  readonly value: BudgetId | AppId;
  readonly label: string;
  readonly code?: boolean;
}

function Choices({
  label,
  name,
  choices,
  chosen,
  empty,
}: {
  readonly label: string;
  readonly name: string;
  readonly choices: readonly Choice[];
  readonly chosen: readonly string[];
  readonly empty: string;
}) {
  return (
    <fieldset className="min-w-0 rounded-lg border border-line">
      <legend className="px-1 text-[13px] font-medium">{label}</legend>
      <div className="max-h-48 overflow-y-auto py-1">
        {choices.length === 0 ? (
          <p className="px-3 py-2 text-[13px] text-soft">{empty}</p>
        ) : (
          choices.map((choice) => (
            <label className="flex items-center gap-2 px-3 py-1 text-[13px]" key={choice.value}>
              <input
                className={box}
                defaultChecked={chosen.includes(choice.value)}
                name={name}
                type="checkbox"
                value={choice.value}
              />
              <span
                className={cn(
                  "min-w-0 truncate",
                  choice.code === true && "font-mono text-[0.93em]",
                )}
              >
                {choice.label}
              </span>
            </label>
          ))
        )}
      </div>
    </fieldset>
  );
}

function RemoveChannel({
  channel,
  onClose,
}: {
  readonly channel: SlackChannel;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: () =>
        client.tenant.removeSlackChannel({
          params: { tenant: tenant.id, workspace: channel.workspaceId, channel: channel.channelId },
        }),
      touches: [queryKeys.slackChannels(tenant.id)],
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Remove"
      description={`Tidegate will stop posting to ${channel.channel} in ${channel.workspace}. To remove the integration from Slack completely, remove it in Slack's channel settings.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={`Remove ${channel.channel}?`}
    />
  );
}
