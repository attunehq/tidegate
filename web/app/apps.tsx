import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Result } from "effect";
import { useState } from "react";
import { AppDefinition, type AppId } from "../../src/model.ts";
import { Confirm } from "../components/confirm.tsx";
import { FormDialog } from "../components/form-dialog.tsx";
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
import { Field, Input } from "../components/ui/field.tsx";
import { RowMenu } from "../components/ui/menu.tsx";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { useCan } from "../lib/access.ts";
import { useFormChange } from "../lib/change.ts";
import { cn } from "../lib/cn.ts";
import { decodeForm, text } from "../lib/form.ts";
import { appRemoval, quantity } from "../lib/format.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

export default function AppsPage() {
  const tenant = useTenant();
  const canDefine = useCan("define");
  const params = { tenant: tenant.id };
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params })),
  });
  // To count each app's keys and budgets.
  const keys = useQuery({
    queryKey: queryKeys.keys(tenant.id),
    queryFn: () => run(client.tenant.keys({ params })),
  });
  const budgets = useQuery({
    queryKey: queryKeys.budgets(tenant.id),
    queryFn: () => run(client.tenant.budgets({ params })),
  });
  return (
    <>
      <PageHeader
        action={canDefine ? <NewApp /> : undefined}
        title="Apps"
        help={
          <p>
            Services and products tracked separately. Keys and budgets can be scoped to an app or
            apply organization-wide. Click an app to view its spend.
          </p>
        }
      />
      {apps.isPending || keys.isPending || budgets.isPending ? (
        <Loading />
      ) : apps.isError ? (
        <ErrorMessage error={apps.error} />
      ) : keys.isError ? (
        <ErrorMessage error={keys.error} />
      ) : budgets.isError ? (
        <ErrorMessage error={budgets.error} />
      ) : apps.data.length === 0 ? (
        <Empty>
          No apps yet — keys and budgets apply organization-wide.{" "}
          {canDefine
            ? "Add an app to track and cap a service separately."
            : "Ask an admin to add one."}
        </Empty>
      ) : (
        <Card className="overflow-x-auto">
          <table className="w-full border-collapse text-left">
            <thead>
              <tr>
                <th className={th}>App</th>
                <th className={cn(th, "text-right")}>Keys</th>
                <th className={cn(th, "text-right")}>Budgets</th>
                {canDefine ? (
                  <th className={th}>
                    <span className="sr-only">Actions</span>
                  </th>
                ) : null}
              </tr>
            </thead>
            <tbody>
              {apps.data.map((app) => {
                const own = budgets.data.filter((each) => each.definition.app === app.id).length;
                return (
                  <tr key={app.id}>
                    <td className={cn(td, "font-medium whitespace-nowrap")}>
                      {/* The id as `Code` sets it, as the link's own text. */}
                      <Link
                        className="font-mono text-[0.93em]"
                        search={{ filter: { apps: [app.id] }, group: "meter" }}
                        to="/spend"
                      >
                        {app.id}
                      </Link>
                    </td>
                    <td className={cn(td, "text-right tabular-nums")}>
                      {quantity(keys.data.filter((each) => each.app === app.id).length)}
                    </td>
                    <td className={cn(td, "text-right tabular-nums")}>{quantity(own)}</td>
                    {canDefine ? (
                      <td className={cn(td, "w-px py-1.5 text-right")}>
                        <AppActions budgets={own} id={app.id} />
                      </td>
                    ) : null}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </Card>
      )}
    </>
  );
}

/** An app's actions, in its row's menu, as every page's rows have them. */
function AppActions({ id, budgets }: { readonly id: AppId; readonly budgets: number }) {
  const [removing, setRemoving] = useState(false);
  return (
    <>
      <RowMenu
        actions={[{ label: "Remove app", onSelect: () => setRemoving(true), destructive: true }]}
        label={`Actions for ${id}`}
      />
      {removing ? <RemoveApp budgets={budgets} id={id} onClose={() => setRemoving(false)} /> : null}
    </>
  );
}

function RemoveApp({
  id,
  budgets,
  onClose,
}: {
  readonly id: AppId;
  readonly budgets: number;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: () => client.tenant.removeApp({ params: { tenant: tenant.id, id } }),
      touches: [queryKeys.apps(tenant.id), queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Remove app"
      description={`${appRemoval(budgets)}${budgets === 0 ? "" : " "}This can't be undone.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={
        <>
          Remove app <Code>{id}</Code>?
        </>
      }
    />
  );
}

function NewApp() {
  const tenant = useTenant();
  const form = useFormChange({
    call: (app: AppDefinition) =>
      client.tenant.defineApp({ params: { tenant: tenant.id }, payload: app }),
    touches: [queryKeys.apps(tenant.id)],
  });
  return (
    <FormDialog
      {...form}
      description="Scope API keys and budgets to a specific service or product."
      onSubmit={(data) => form.submit(decodeForm(AppDefinition, { id: text(data, "id") }))}
      submit="Create app"
      title="New app"
      trigger="New app"
    >
      <Field description="Letters, digits, and . _ : -" label="ID">
        <Input autoComplete="off" name="id" placeholder="summarizer" required />
      </Field>
    </FormDialog>
  );
}
