import { useMutation, useQuery } from "@tanstack/react-query";
import { Effect, Result } from "effect";
import { useId, useState } from "react";
import { guidePage } from "../../src/guide.ts";
import type { ConnectedAgent, SignInProvider } from "../../src/model.ts";
import { Confirm } from "../components/confirm.tsx";
import {
  Card,
  Code,
  Empty,
  ErrorMessage,
  Loading,
  PageHeader,
  sectionTitle,
  td,
  th,
} from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { RowMenu } from "../components/ui/menu.tsx";
import { Switch } from "../components/ui/switch.tsx";
import { useCan } from "../lib/access.ts";
import { type AlertDefaults, onByDefault, preferenceWords } from "../lib/alert-preference.ts";
import { ApiError, run } from "../lib/api.ts";
import { useChange, useFormChange } from "../lib/change.ts";
import { client } from "../lib/client.ts";
import { cn } from "../lib/cn.ts";
import { useMailOn, useSignInProviders } from "../lib/features.ts";
import { moment } from "../lib/format.ts";
import { signIn } from "../lib/session.ts";
import { queryKeys, useSigned, useTenant } from "../lib/tenant.ts";

const TITLE: Record<SignInProvider, string> = { google: "Google", github: "GitHub" };

/**
 * The person's own account: who they are, the providers they sign in with, whether they get the
 * organization's budget alerts, which alerts' mails link to, and the agents they connected.
 * Linking a provider goes to the provider, which sends them back here once the server has
 * attached the account (`crates/server/src/sign_in.rs`), or shows why it couldn't. It needs a
 * sign-in from the last ten minutes: refused for an older one, the page offers to sign in again,
 * which comes back here.
 */
export default function AccountPage() {
  const { account } = useSigned();
  const providers = useSignInProviders();
  const link = useMutation({
    mutationFn: (provider: SignInProvider) => run(client.account.link({ params: { provider } })),
    onSuccess: (start) => globalThis.location.assign(start.url),
  });
  const { name, email } = account.person;
  return (
    <>
      <PageHeader title="Your account">{name === null ? email : `${name}, ${email}`}</PageHeader>
      <h2 className={sectionTitle}>Signing in</h2>
      <p className="mt-1 mb-3 text-soft">
        Accounts you can use to sign in. Linking a new one replaces the existing account for that
        provider.
      </p>
      {providers.isPending ? <Loading /> : null}
      {providers.isError ? <ErrorMessage error={providers.error} /> : null}
      {providers.data === undefined ? null : (
        <Card>
          <ul>
            {providers.data.providers.map((provider, index) => {
              const linked = account.person.providers.includes(provider);
              return (
                <li
                  className={`flex items-center justify-between gap-4 px-4 py-3 ${index === 0 ? "" : "border-t border-line"}`}
                  key={provider}
                >
                  <div>
                    <div className="font-medium">{TITLE[provider]}</div>
                    <div className="text-[13px] text-soft">{linked ? "Linked" : "Not linked"}</div>
                  </div>
                  <Button
                    disabled={link.isPending}
                    onClick={() => link.mutate(provider)}
                    size="sm"
                    variant={linked ? "quiet" : "secondary"}
                  >
                    {linked ? `Link another ${TITLE[provider]} account` : `Link ${TITLE[provider]}`}
                  </Button>
                </li>
              );
            })}
          </ul>
        </Card>
      )}
      {link.isError ? (
        <div className="mt-3">
          <ErrorMessage error={link.error} />
          {signInAgain(link.error) ? (
            <Button className="mt-2" onClick={signIn} size="sm" variant="secondary">
              Sign in again
            </Button>
          ) : null}
        </div>
      ) : null}
      <BudgetAlerts />
      <ConnectedAgents />
    </>
  );
}

/**
 * The agents the person connected, in every organization they are in, each of which they may
 * disconnect: its tokens stop working at once, and they can connect it again from the agent.
 */
function ConnectedAgents() {
  const agents = useQuery({
    queryKey: queryKeys.agents,
    queryFn: () => run(client.account.agents()),
  });
  const connect = (
    <a href={guidePage("agents")} rel="noreferrer" target="_blank">
      Connect an agent
    </a>
  );
  return (
    <>
      <h2 className={cn(sectionTitle, "mt-8")}>Connected agents</h2>
      <p className="mt-1 mb-3 text-soft">
        Agents act with your role in the organization you authorize and stay active for 30 days
        after their last use. {connect}
      </p>
      {agents.isPending ? (
        <Loading />
      ) : agents.isError ? (
        <ErrorMessage error={agents.error} />
      ) : agents.data.length === 0 ? (
        <Empty>No agents connected. {connect} to manage Tidegate from your coding tool.</Empty>
      ) : (
        <Card className="overflow-x-auto">
          <table className="w-full border-collapse text-left">
            <thead>
              <tr>
                <th className={th}>Agent</th>
                <th className={th}>Organization</th>
                <th className={th}>Connected</th>
                <th className={th}>Expires</th>
                <th className={th}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {agents.data.map((agent) => (
                <AgentRow agent={agent} key={agent.id} />
              ))}
            </tbody>
          </table>
        </Card>
      )}
    </>
  );
}

/**
 * The end of a grant's id, which tells apart two connections that read alike otherwise, such as
 * one agent connected from two machines in the same minute.
 */
function tag(agent: ConnectedAgent): string {
  return agent.id.slice(-6);
}

function AgentRow({ agent }: { readonly agent: ConnectedAgent }) {
  const [disconnecting, setDisconnecting] = useState(false);
  return (
    <tr>
      <td className={td}>
        <div className="font-medium">{agent.name}</div>
        <div className="text-[13px] text-soft">
          <Code>{tag(agent)}</Code>
        </div>
      </td>
      <td className={td}>{agent.organization.name}</td>
      <td className={cn(td, "text-soft")}>{moment(agent.createdAt)}</td>
      <td className={cn(td, "text-soft")}>{moment(agent.expiresAt)}</td>
      <td className={cn(td, "w-px py-1.5 text-right")}>
        <RowMenu
          actions={[
            { label: "Disconnect", onSelect: () => setDisconnecting(true), destructive: true },
          ]}
          label={`Actions for ${agent.name} ${tag(agent)} in ${agent.organization.name}`}
        />
        {disconnecting ? (
          <Disconnect agent={agent} onClose={() => setDisconnecting(false)} />
        ) : null}
      </td>
    </tr>
  );
}

function Disconnect({
  agent,
  onClose,
}: {
  readonly agent: ConnectedAgent;
  readonly onClose: () => void;
}) {
  const form = useFormChange(
    {
      // One already gone, expired while the question was open, is what was asked for: the
      // dialog closes and the list reads again without it.
      call: () =>
        client.account
          .disconnectAgent({ params: { id: agent.id } })
          .pipe(Effect.catchTag("AgentNotFound", () => Effect.void)),
      touches: [queryKeys.agents],
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Disconnect"
      description={`This agent will immediately lose access to ${agent.organization.name}. API keys it created aren't affected and will keep working until revoked. You can reconnect it anytime from the agent.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={
        <>
          Disconnect {agent.name} <Code>{tag(agent)}</Code>?
        </>
      }
    />
  );
}

/**
 * Whether the person gets the organization the pages show's budget alerts, and why: their own
 * choice, or their role's default, which a confirmed alert address turns off for admins. Only
 * someone in the organization as themselves has a setting there (the leave capability), so
 * anyone else sees nothing of it. Where this Tidegate sends no mail, no one does.
 */
function BudgetAlerts() {
  const tenant = useTenant();
  const { account } = useSigned();
  const canChoose = useCan("leave");
  const canAudit = useCan("audit");
  const mailOn = useMailOn();
  const params = { tenant: tenant.id };
  const preference = useQuery({
    queryKey: queryKeys.alertPreference(tenant.id),
    queryFn: () => run(client.tenant.alertPreference({ params })),
    enabled: canChoose,
  });
  const address = useQuery({
    queryKey: queryKeys.alertAddress(tenant.id),
    queryFn: () => run(client.tenant.alertAddress({ params })),
    enabled: canAudit,
  });
  const choose = useChange({
    call: (setting: boolean | null) =>
      client.tenant.setAlertPreference({ params, payload: { setting } }),
    touches: [queryKeys.alertPreference(tenant.id)],
  });
  const label = useId();
  const role = account.organizations.find((each) => each.id === tenant.id)?.role;
  // Where this Tidegate sends no mail, there is nothing to choose: alerts reach the organization's
  // Slack channels, if any, and the setting stands for when mail is on.
  if (!canChoose || role === undefined || mailOn === false) return null;
  // Whoever can't read the address (every member can) is told the default as if there were none.
  const confirmed = !canAudit
    ? null
    : address.data === undefined
      ? undefined
      : address.data.confirmed
        ? address.data.address
        : null;
  const failed = preference.error ?? address.error;
  return (
    <section aria-labelledby={label} className="mt-8">
      <h2 className={sectionTitle} id={label}>
        Budget alerts
      </h2>
      <p className="mt-1 mb-3 text-soft">Email alerts when spend approaches a budget limit.</p>
      {failed !== null ? (
        <ErrorMessage error={failed} />
      ) : preference.data === undefined || confirmed === undefined || mailOn === undefined ? (
        <Loading />
      ) : (
        <AlertSwitch
          defaults={{ role, organization: tenant.name, confirmedAddress: confirmed }}
          onChoose={(setting) => choose.mutate(setting)}
          pending={choose.isPending}
          setting={preference.data.setting}
        />
      )}
      {choose.isError ? (
        <div className="mt-3">
          <ErrorMessage error={choose.error} />
        </div>
      ) : null}
    </section>
  );
}

/**
 * The person's switch for the organization's alerts, with why it stands as it does, and, once
 * they have chosen, a way back to their role's default.
 */
function AlertSwitch({
  setting,
  defaults,
  pending,
  onChoose,
}: {
  readonly setting: boolean | null;
  readonly defaults: AlertDefaults;
  readonly pending: boolean;
  readonly onChoose: (setting: boolean | null) => void;
}) {
  const label = useId();
  const why = useId();
  const { on, why: because } = preferenceWords({ setting }, defaults);
  return (
    <Card>
      <div className="flex items-center justify-between gap-4 px-4 py-3">
        <div className="min-w-0">
          <div className="font-medium" id={label}>
            Email me budget alerts for {defaults.organization}
          </div>
          <div className="text-[13px] text-soft" id={why}>
            {because}
          </div>
        </div>
        <Switch
          aria-describedby={why}
          aria-labelledby={label}
          checked={on}
          disabled={pending}
          onCheckedChange={onChoose}
        />
      </div>
      {setting === null ? null : (
        <div className="flex items-center justify-between gap-4 border-t border-line px-4 py-2.5 text-[13px] text-soft">
          <span>
            Default for {defaults.role === "admin" ? "admins" : "members"}:{" "}
            {onByDefault(defaults) ? "on" : "off"}
          </span>
          <Button disabled={pending} onClick={() => onChoose(null)} size="sm" variant="quiet">
            Reset to default
          </Button>
        </div>
      )}
    </Card>
  );
}

/** Whether linking was refused for a sign-in older than ten minutes. */
function signInAgain(error: Error): boolean {
  return error instanceof ApiError && error.error._tag === "SignInAgain";
}
