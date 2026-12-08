import { useQuery } from "@tanstack/react-query";
import { Effect, Result } from "effect";
import { useState } from "react";
import {
  type ApiKey,
  type AppDefinition,
  DEFAULT_ENVIRONMENT,
  type EnvironmentId,
  KeyRequest,
  type KeyRole,
  type TenantId,
} from "../../src/model.ts";
import { guidePage } from "../../src/guide.ts";
import { Confirm } from "../components/confirm.tsx";
import { FormDialog, wideDialog } from "../components/form-dialog.tsx";
import {
  Card,
  Code,
  Empty,
  ErrorMessage,
  Loading,
  PageHeader,
  td,
  th,
} from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { Dialog, dialogDescription, DialogPopup, dialogTitle } from "../components/ui/dialog.tsx";
import { Field, Input } from "../components/ui/field.tsx";
import { RowMenu } from "../components/ui/menu.tsx";
import { Select } from "../components/ui/select.tsx";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { useCan } from "../lib/access.ts";
import { useFormChange } from "../lib/change.ts";
import { cn } from "../lib/cn.ts";
import { decodeForm, text } from "../lib/form.ts";
import { ago, moment } from "../lib/format.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

/** What each role lets a key do, as the server allows it (`crates/domain/src/access.rs`). */
const ROLES: Readonly<Record<KeyRole, string>> = {
  spender: "Reserves and settles spend, and reads meters, budgets, and spend.",
  manager: "Everything a spender can do, plus manage apps, meters, and budgets.",
};

export default function KeysPage() {
  const tenant = useTenant();
  const canManageKeys = useCan("keys");
  const keys = useQuery({
    queryKey: queryKeys.keys(tenant.id),
    queryFn: () => run(client.tenant.keys({ params: { tenant: tenant.id } })),
  });
  // The apps a new key can belong to.
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params: { tenant: tenant.id } })),
  });
  // The environments a new key is likely for: those the organization already has.
  const environments = useQuery({
    queryKey: queryKeys.environments(tenant.id),
    queryFn: () => run(client.tenant.environments({ params: { tenant: tenant.id } })),
  });
  return (
    <>
      <PageHeader
        action={
          canManageKeys && apps.data !== undefined && environments.data !== undefined ? (
            <NewKey apps={apps.data} environments={environments.data} />
          ) : undefined
        }
        title="Keys"
        help={
          <p>
            API keys authenticate your services with Tidegate. Keys can belong to an app and are
            always scoped to one environment (such as production or staging). Keys don't expire — to
            rotate one, create a replacement, deploy it, then revoke the old key.
          </p>
        }
      >
        {/* The address the guide's examples leave for each organization to fill in. */}
        Services call{" "}
        <Code>
          {globalThis.location.origin}/tenants/{tenant.id}
        </Code>{" "}
        with a key as a bearer token.
      </PageHeader>
      {keys.isPending ? (
        <Loading />
      ) : keys.isError ? (
        <ErrorMessage error={keys.error} />
      ) : keys.data.length === 0 ? (
        <Empty>
          No keys yet.{" "}
          {canManageKeys
            ? "Create one for each service that calls Tidegate."
            : "Ask an admin to create one."}
        </Empty>
      ) : (
        <Card className="overflow-x-auto">
          <table className="w-full border-collapse text-left">
            <thead>
              <tr>
                <th className={th}>Name</th>
                <th className={th}>App</th>
                <th className={th}>Environment</th>
                <th className={th}>Role</th>
                <th className={th}>Created</th>
                <th className={th}>Last used</th>
                {canManageKeys ? (
                  <th className={th}>
                    <span className="sr-only">Actions</span>
                  </th>
                ) : null}
              </tr>
            </thead>
            <tbody>
              {keys.data.map((key) => (
                // As of when the keys arrived, as their last use is.
                <KeyRow
                  canRevoke={canManageKeys}
                  apiKey={key}
                  at={keys.dataUpdatedAt}
                  key={key.id}
                />
              ))}
            </tbody>
          </table>
        </Card>
      )}
    </>
  );
}

function KeyRow({
  apiKey,
  canRevoke,
  at,
}: {
  readonly apiKey: ApiKey;
  readonly canRevoke: boolean;
  /** When "now" is, for how long ago the key was last used. */
  readonly at: number;
}) {
  const [revoking, setRevoking] = useState(false);
  return (
    <tr>
      <td className={td}>
        <div className="font-medium">{apiKey.name}</div>
        <div className="text-[13px] text-soft">
          <Code>{apiKey.id}</Code>
        </div>
      </td>
      <td className={td}>
        {apiKey.app === null ? <span className="text-faint">None</span> : <Code>{apiKey.app}</Code>}
      </td>
      <td className={td}>
        <Code>{apiKey.environment}</Code>
      </td>
      <td className={td}>
        <span className="rounded-sm border border-line bg-sunken px-1.5 py-0.5 text-[13px]">
          {apiKey.role}
        </span>
      </td>
      <td className={cn(td, "text-soft")}>{moment(apiKey.createdAt)}</td>
      <td className={cn(td, "text-soft")}>
        {apiKey.lastUsedAt === null ? (
          "Never"
        ) : (
          <span title={moment(apiKey.lastUsedAt)}>{ago(apiKey.lastUsedAt, at)}</span>
        )}
      </td>
      {canRevoke ? (
        <td className={cn(td, "w-px py-1.5 text-right")}>
          <RowMenu
            actions={[
              { label: "Revoke key", onSelect: () => setRevoking(true), destructive: true },
            ]}
            label={`Actions for ${apiKey.name}`}
          />
          {revoking ? <RevokeKey apiKey={apiKey} onClose={() => setRevoking(false)} /> : null}
        </td>
      ) : null}
    </tr>
  );
}

function RevokeKey({ apiKey, onClose }: { readonly apiKey: ApiKey; readonly onClose: () => void }) {
  const tenant = useTenant();
  const revoke = useFormChange(
    {
      call: () => client.tenant.revokeKey({ params: { tenant: tenant.id, id: apiKey.id } }),
      // Revoking a key may leave an environment nothing names.
      touches: [queryKeys.keys(tenant.id), queryKeys.environments(tenant.id)],
    },
    onClose,
  );
  return (
    <Confirm
      {...revoke}
      confirm="Revoke key"
      description="Services using this key will immediately be rejected. This can't be undone."
      onConfirm={() => revoke.submit(Result.succeed(undefined))}
      title={`Revoke ${apiKey.name}?`}
    />
  );
}

function NewKey({
  apps,
  environments,
}: {
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
}) {
  const tenant = useTenant();
  const [created, setCreated] = useState<Created | null>(null);
  const form = useFormChange({
    // Keeps the organization the key was made in, which its check calls, even if the pages
    // move to another before the dialog closes.
    call: (request: KeyRequest) =>
      client.tenant
        .createKey({ params: { tenant: tenant.id }, payload: request })
        .pipe(Effect.map((result) => ({ ...result, tenant: tenant.id }))),
    touches: [queryKeys.keys(tenant.id), queryKeys.environments(tenant.id)],
    onSuccess: ({ key, secret, tenant }) => setCreated({ name: key.name, secret, tenant }),
    // The result holds the secret: drop it as soon as the dialog that shows it closes.
    gcTime: 0,
  });
  return (
    <>
      <FormDialog
        {...form}
        description="You'll only see the secret once after creating the key."
        onSubmit={(data) =>
          form.submit(
            decodeForm(KeyRequest, {
              name: text(data, "name"),
              role: text(data, "role"),
              // The form asks for an app only where the organization has any.
              app: text(data, "app") === "" ? null : text(data, "app"),
              environment: text(data, "environment"),
            }),
          )
        }
        submit="Create key"
        title="New key"
        trigger="New key"
      >
        <Field description="The service or workload using this key." label="Name">
          <Input autoComplete="off" maxLength={64} name="name" placeholder="summarizer" required />
        </Field>
        {apps.length === 0 ? null : (
          <Field
            description="Scope reservations to this app. Can't be changed after creation."
            label="App"
          >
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
        <Field
          description="Where this service runs (e.g., production or staging). Can't be changed after creation."
          label="Environment"
        >
          <Input
            autoComplete="off"
            defaultValue={DEFAULT_ENVIRONMENT}
            list="key-environments"
            maxLength={64}
            name="environment"
            required
          />
          <datalist id="key-environments">
            {environments.map((environment) => (
              <option key={environment} value={environment}>
                {environment}
              </option>
            ))}
          </datalist>
        </Field>
        <Field description={<RoleHelp />} label="Role">
          <Select
            choices={[
              { value: "spender", label: "Spender" },
              { value: "manager", label: "Manager" },
            ]}
            defaultValue="spender"
            name="role"
          />
        </Field>
      </FormDialog>
      {created === null ? null : (
        <Secret
          {...created}
          onDone={() => {
            setCreated(null);
            // Resets the call, so nothing shows its result, which holds the secret.
            form.onOpenChange(false);
          }}
        />
      )}
    </>
  );
}

function RoleHelp() {
  return (
    <>
      <strong>Spender:</strong> {ROLES.spender} <strong>Manager:</strong> {ROLES.manager}
    </>
  );
}

/** Copies `text`, and says so on the button that did, for a moment. */
function useCopy(): [copied: boolean, copy: (text: string) => void] {
  const [copied, setCopied] = useState(false);
  return [
    copied,
    (text) => {
      navigator.clipboard.writeText(text).then(
        () => {
          setCopied(true);
          setTimeout(() => setCopied(false), 1500);
        },
        () => setCopied(false),
      );
    },
  ];
}

/**
 * A new key's secret, until the admin is done with it, and a call that checks it works. Only
 * Done closes it: a stray Escape or click outside would lose the secret for good. Once it closes,
 * nothing holds the secret.
 */
type Created = { readonly name: string; readonly secret: string; readonly tenant: TenantId };

function Secret({ name, secret, tenant, onDone }: Created & { readonly onDone: () => void }) {
  const [copiedSecret, copySecret] = useCopy();
  const [copiedCall, copyCall] = useCopy();
  // A read, which spends nothing, answering what the key may do. The secret stays out of it, so
  // the call can be pasted anywhere; it reads the secret from where the service would.
  const call = [
    `curl ${globalThis.location.origin}/tenants/${tenant}/access \\`,
    `  -H "Authorization: Bearer $TIDEGATE_KEY"`,
  ].join("\n");
  return (
    <Dialog.Root
      disablePointerDismissal
      onOpenChange={(open, details) => {
        if (open) return;
        if (details.reason !== "close-press") {
          details.cancel();
          return;
        }
        onDone();
      }}
      open
    >
      <DialogPopup className={wideDialog}>
        <Dialog.Title className={dialogTitle}>Secret for {name}</Dialog.Title>
        <Dialog.Description className={dialogDescription}>
          Copy this secret now and store it somewhere safe. You won't be able to see it again.
        </Dialog.Description>
        <div className="mt-4 flex items-center gap-2">
          <Input
            aria-label="Secret"
            className="min-w-0 flex-1 font-mono text-[13px]"
            onFocus={(event) => event.currentTarget.select()}
            readOnly
            value={secret}
          />
          <Button aria-label="Copy secret" onClick={() => copySecret(secret)}>
            {copiedSecret ? "Copied" : "Copy"}
          </Button>
        </div>
        <div className="mt-6 flex items-center justify-between gap-3">
          <p className="font-medium">Test your key</p>
          <Button aria-label="Copy command" onClick={() => copyCall(call)} size="sm">
            {copiedCall ? "Copied" : "Copy"}
          </Button>
        </div>
        <p className="mt-0.5 text-[13px] text-soft">
          With the secret in <code className="font-mono">TIDEGATE_KEY</code>, check what this key
          can access (doesn't spend any budget).{" "}
          <a href={guidePage("services")} rel="noreferrer" target="_blank">
            Calling Tidegate from a service
          </a>
        </p>
        <pre className="mt-2 overflow-x-auto rounded-lg border border-line bg-sunken px-3 py-2.5 font-mono text-[12.5px] leading-relaxed">
          {call}
        </pre>
        <div className="mt-5 flex justify-end">
          <Dialog.Close render={<Button variant="primary" />}>Done</Dialog.Close>
        </div>
      </DialogPopup>
    </Dialog.Root>
  );
}
