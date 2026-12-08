import { useQuery } from "@tanstack/react-query";
import { Result } from "effect";
import { useState } from "react";
import {
  type AppDefinition,
  ConnectGitHub,
  DEFAULT_ENVIRONMENT,
  type EnvironmentId,
  type GitHubConnection,
  GitHubSettings,
} from "../../src/model.ts";
import { guidePage } from "../../src/guide.ts";
import { Confirm } from "../components/confirm.tsx";
import { FormDialog } from "../components/form-dialog.tsx";
import { Card, Code, Empty, ErrorMessage, Loading, PageHeader } from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { control, Field, Input } from "../components/ui/field.tsx";
import { Select } from "../components/ui/select.tsx";
import { run } from "../lib/api.ts";
import { useCan } from "../lib/access.ts";
import { useFormChange } from "../lib/change.ts";
import { client } from "../lib/client.ts";
import { cn } from "../lib/cn.ts";
import { useGitHubApp } from "../lib/features.ts";
import { decodeForm, Invalid, number, text } from "../lib/form.ts";
import { moment } from "../lib/format.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

/**
 * The installation GitHub's redirect after installing the App names (its Setup URL is this page),
 * read once, as the page opens.
 */
function installationInAddress(): string | null {
  return new URLSearchParams(globalThis.location.search).get("installation_id");
}

/** Drops the installation from the address, once its dialog is done with it. */
function forgetInstallationInAddress() {
  const url = new URL(globalThis.location.href);
  url.searchParams.delete("installation_id");
  url.searchParams.delete("setup_action");
  globalThis.history.replaceState(globalThis.history.state, "", url);
}

export default function GitHubPage() {
  const tenant = useTenant();
  const canConnect = useCan("keys");
  const slug = useGitHubApp();
  const connections = useQuery({
    queryKey: queryKeys.github(tenant.id),
    queryFn: () => run(client.tenant.githubConnections({ params: { tenant: tenant.id } })),
  });
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params: { tenant: tenant.id } })),
  });
  const environments = useQuery({
    queryKey: queryKeys.environments(tenant.id),
    queryFn: () => run(client.tenant.environments({ params: { tenant: tenant.id } })),
  });
  return (
    <>
      <PageHeader
        action={
          canConnect &&
          typeof slug === "string" &&
          apps.data !== undefined &&
          environments.data !== undefined ? (
            <Connect apps={apps.data} environments={environments.data} />
          ) : undefined
        }
        help={
          <p>
            Tidegate's GitHub App meters every GitHub Actions job from outside the workflow: it
            reserves estimated minutes when a job starts, cancels runs that exceed a budget, and
            settles actual minutes once the job finishes.
          </p>
        }
        title="GitHub"
      >
        Meter and cap GitHub Actions minutes.{" "}
        <a href={guidePage("github-actions")} rel="noreferrer" target="_blank">
          How it works
        </a>
      </PageHeader>
      {slug === undefined ? (
        <Loading />
      ) : slug === null ? (
        <Empty>
          No GitHub App is configured on this server. See the deploy guide to set one up.
        </Empty>
      ) : (
        <>
          <p className="mb-4 text-soft">
            <a
              href={`https://github.com/apps/${slug}/installations/new`}
              rel="noreferrer"
              target="_blank"
            >
              Install the app on GitHub
            </a>
            , then connect it here. Requires an admin whose linked GitHub account owns the GitHub
            organization.
          </p>
          {connections.isPending ? (
            <Loading />
          ) : connections.isError ? (
            <ErrorMessage error={connections.error} />
          ) : connections.data.connections.length === 0 ? (
            <Empty>No GitHub installations connected yet.</Empty>
          ) : (
            <div className="flex flex-col gap-4">
              {connections.data.connections.map((connection) => (
                <ConnectionCard connection={connection} key={connection.installation} />
              ))}
            </div>
          )}
        </>
      )}
    </>
  );
}

function Connect({
  apps,
  environments,
}: {
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
}) {
  const tenant = useTenant();
  // GitHub's redirect after an install names the installation; the dialog opens with it.
  const [named] = useState(installationInAddress);
  const form = useFormChange(
    {
      call: (request: ConnectGitHub) =>
        client.tenant.connectGitHub({ params: { tenant: tenant.id }, payload: request }),
      // Connecting makes a key.
      touches: [queryKeys.github(tenant.id), queryKeys.keys(tenant.id)],
    },
    named === null ? undefined : forgetInstallationInAddress,
  );
  return (
    <FormDialog
      {...form}
      description="Tidegate will create a dedicated API key for this installation using the app and environment below."
      onSubmit={(data) =>
        form.submit(
          decodeForm(ConnectGitHub, {
            installation: number(data, "installation"),
            app: text(data, "app") === "" ? null : text(data, "app"),
            environment: text(data, "environment"),
          }),
        )
      }
      submit="Connect"
      title="Connect GitHub installation"
      trigger="Connect"
    >
      <Field
        description="Found in the redirect URL after installing the app, or on its GitHub installation settings page."
        label="Installation ID"
      >
        <Input
          autoComplete="off"
          defaultValue={named ?? ""}
          inputMode="numeric"
          name="installation"
          required
        />
      </Field>
      {apps.length === 0 ? null : (
        <Field description="Scope metered jobs to this app." label="App">
          <Select
            choices={[
              { value: "", label: "None (organization-wide)" },
              ...apps.map((app) => ({ value: app.id, label: app.id })),
            ]}
            defaultValue=""
            name="app"
          />
        </Field>
      )}
      <Field description="Environment to record metered jobs under." label="Environment">
        <Input
          autoComplete="off"
          defaultValue={DEFAULT_ENVIRONMENT}
          list="github-environments"
          maxLength={64}
          name="environment"
          required
        />
        <datalist id="github-environments">
          {environments.map((environment) => (
            <option key={environment} value={environment}>
              {environment}
            </option>
          ))}
        </datalist>
      </Field>
    </FormDialog>
  );
}

function ConnectionCard({ connection }: { readonly connection: GitHubConnection }) {
  const canDefine = useCan("define");
  const canDisconnect = useCan("keys");
  const [disconnecting, setDisconnecting] = useState(false);
  const { account, week, settings } = connection;
  const meters = Object.entries(settings.runnerMeters);
  return (
    <Card className="p-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="font-display text-base font-semibold">
            <a href={`https://github.com/${account.login}`} rel="noreferrer" target="_blank">
              {account.login}
            </a>
          </h2>
          <p className="text-[13px] text-soft">
            {account.kind === "organization" ? "Organization" : "Personal account"} · connected{" "}
            {moment(connection.connectedAt)} · key <Code>{connection.key}</Code>
            {connection.app === null ? null : (
              <>
                {" "}
                · app <Code>{connection.app}</Code>
              </>
            )}{" "}
            · <Code>{connection.environment}</Code>
          </p>
        </div>
        <div className="flex gap-2">
          {canDefine ? <ChangeSettings connection={connection} /> : null}
          {canDisconnect ? (
            <Button onClick={() => setDisconnecting(true)} size="sm">
              Disconnect
            </Button>
          ) : null}
        </div>
      </div>
      {connection.uninstalledAt === null ? null : (
        <p className="mt-3 rounded-lg border border-line bg-sunken px-3 py-2 text-[13px]">
          The app was uninstalled from {account.login} on {moment(connection.uninstalledAt)}, so
          jobs are no longer being metered. Reinstall it on GitHub or disconnect here.
        </p>
      )}
      <p className="mt-3 text-[13px]">
        <span className="font-medium">Last 7 days:</span> {week.granted} reserved, {week.denied}{" "}
        denied &amp; canceled, {week.covered} reserved by action, {week.skipped} skipped
        {week.failed === 0 ? null : (
          <span className="text-limit">, {week.failed} failed (see operating guide)</span>
        )}
        .
      </p>
      <dl className="mt-3 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-[13px]">
        <dt className="text-soft">Default estimate</dt>
        <dd>{settings.estimateMinutes} minutes for new jobs; recent runs are used once seen.</dd>
        <dt className="text-soft">Public repos</dt>
        <dd>
          {settings.countFreeMinutes
            ? "Counting standard runners (even though GitHub doesn't bill them)."
            : "Skipping standard runners (free on GitHub)."}
        </dd>
        <dt className="text-soft">Runner meters</dt>
        <dd>
          {meters.length === 0
            ? "Standard GitHub runners only."
            : meters.map(([label, meter], index) => (
                <span key={label}>
                  {index === 0 ? null : ", "}
                  <Code>{label}</Code> → <Code>{meter}</Code>
                </span>
              ))}
        </dd>
      </dl>
      {connection.unpriced.length === 0 ? null : (
        <div className="mt-3 text-[13px]">
          <p className="font-medium">Unmapped runners</p>
          <p className="text-soft">
            These runners aren't metered until mapped to a meter in Settings (e.g., larger runners
            or <Code>self-hosted</Code>).
          </p>
          <ul className="mt-1 list-disc pl-5">
            {connection.unpriced.map(({ label, jobs }) => (
              <li key={label}>
                <Code>{label}</Code>: {jobs} {jobs === 1 ? "job" : "jobs"}
              </li>
            ))}
          </ul>
        </div>
      )}
      {disconnecting ? (
        <Disconnect connection={connection} onClose={() => setDisconnecting(false)} />
      ) : null}
    </Card>
  );
}

/** The runner meters as the form writes them: a label and its meter on each line. */
function writeMeters(meters: Readonly<Record<string, string>>): string {
  return Object.entries(meters)
    .map(([label, meter]) => `${label} ${meter}`)
    .join("\n");
}

/** The runner meters a form's lines name, or why a line isn't a label and a meter. */
function readMeters(lines: string): Result.Result<Record<string, string>, Invalid> {
  const meters: Record<string, string> = {};
  for (const line of lines.split("\n")) {
    const words = line.trim().split(/\s+/).filter(Boolean);
    if (words.length === 0) continue;
    const [label, meter] = words;
    if (words.length !== 2 || label === undefined || meter === undefined) {
      return Result.fail(
        new Invalid(`Enter one runner per line as "<label> <meter>", not "${line.trim()}".`),
      );
    }
    meters[label] = meter;
  }
  return Result.succeed(meters);
}

function ChangeSettings({ connection }: { readonly connection: GitHubConnection }) {
  const tenant = useTenant();
  const form = useFormChange({
    call: (settings: GitHubSettings) =>
      client.tenant.setGitHubSettings({
        params: { tenant: tenant.id, installation: connection.installation },
        payload: settings,
      }),
    touches: [queryKeys.github(tenant.id)],
  });
  const { settings } = connection;
  return (
    <FormDialog
      {...form}
      description={`Metering settings for ${connection.account.login}.`}
      onSubmit={(data) =>
        form.submit(
          Result.flatMap(readMeters(text(data, "runnerMeters")), (runnerMeters) =>
            decodeForm(GitHubSettings, {
              estimateMinutes: number(data, "estimateMinutes"),
              countFreeMinutes: text(data, "countFreeMinutes") === "yes",
              runnerMeters,
            }),
          ),
        )
      }
      submit="Save"
      title="Metering settings"
      trigger="Settings"
      wide
    >
      <Field
        description="Minutes reserved for a job Tidegate hasn't seen before. After that, Tidegate uses the second-longest of its last 10 runs."
        label="Default estimate (minutes)"
      >
        <Input
          defaultValue={settings.estimateMinutes}
          inputMode="numeric"
          max={4320}
          min={1}
          name="estimateMinutes"
          required
          type="number"
        />
      </Field>
      <Field
        description="GitHub doesn't bill standard runners on public repos. Enable this if you still want to track or cap them."
        label="Public repositories"
      >
        <Select
          choices={[
            { value: "no", label: "Skip standard runners" },
            { value: "yes", label: "Count standard runners" },
          ]}
          defaultValue={settings.countFreeMinutes ? "yes" : "no"}
          name="countFreeMinutes"
        />
      </Field>
      <Field
        description="Map custom or larger runner labels (like self-hosted) to an existing meter. One per line: <label> <meter>."
        label="Runner meters"
      >
        <textarea
          className={cn(control, "min-h-24 font-mono text-[13px]")}
          defaultValue={writeMeters(settings.runnerMeters)}
          name="runnerMeters"
          placeholder="ubuntu-8core github.actions-linux-8-core.minutes"
          spellCheck={false}
        />
      </Field>
    </FormDialog>
  );
}

function Disconnect({
  connection,
  onClose,
}: {
  readonly connection: GitHubConnection;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const disconnect = useFormChange(
    {
      call: () =>
        client.tenant.disconnectGitHub({
          params: { tenant: tenant.id, installation: connection.installation },
        }),
      touches: [queryKeys.github(tenant.id), queryKeys.keys(tenant.id)],
    },
    onClose,
  );
  return (
    <Confirm
      {...disconnect}
      confirm="Disconnect"
      description="Its API key will be revoked and future jobs won't be metered or capped. Past spend stays in your records."
      onConfirm={() => disconnect.submit(Result.succeed(undefined))}
      title={`Disconnect ${connection.account.login}?`}
    />
  );
}
