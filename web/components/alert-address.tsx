import { useQuery } from "@tanstack/react-query";
import { Result, Schema } from "effect";
import { useId, useState } from "react";
import { type AlertAddress as Address, Email } from "../../src/model.ts";
import { useCan } from "../lib/access.ts";
import { run } from "../lib/api.ts";
import { useChange, useFormChange } from "../lib/change.ts";
import { client } from "../lib/client.ts";
import { useMailOn } from "../lib/features.ts";
import { decodeForm, text } from "../lib/form.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";
import { Confirm } from "./confirm.tsx";
import { FormDialog } from "./form-dialog.tsx";
import { Card, ErrorMessage, Loading, sectionTitle } from "./page.tsx";
import { Button } from "./ui/button.tsx";
import { Field, Input } from "./ui/field.tsx";
import { Help } from "./ui/help.tsx";

// The organization's alert address, on the Alerts page: where its budget alerts go, such as a
// team's list, once someone there confirms it. Admins (the members capability) set, change, and
// remove it; everyone else reads it.

/** What a change to the address touches: it, and each admin's default for their own alerts. */
const touches = (tenant: Parameters<typeof queryKeys.alertAddress>[0]) => [
  queryKeys.alertAddress(tenant),
  queryKeys.alertPreference(tenant),
];

export function AlertAddress() {
  const tenant = useTenant();
  const canRead = useCan("audit");
  const canManage = useCan("members");
  const mailOn = useMailOn();
  const heading = useId();
  const address = useQuery({
    queryKey: queryKeys.alertAddress(tenant.id),
    queryFn: () => run(client.tenant.alertAddress({ params: { tenant: tenant.id } })),
    enabled: canRead,
  });
  if (!canRead) return null;
  // Where this Tidegate sends no mail, an organization with no address has nothing here to see or
  // do; one it set while mail was on still shows, so an admin can remove it.
  if (mailOn === false && address.data?.address === null) return null;
  return (
    <section aria-labelledby={heading}>
      <div className="mb-2.5 flex items-center gap-1.5">
        <h2 className={sectionTitle} id={heading}>
          Alert address
        </h2>
        <Help>
          Send {tenant.name}'s budget alerts to a shared address like a team mailing list. Once
          confirmed, it replaces admins as the default email recipient. Members can still override
          their own alert preferences in Account settings.
        </Help>
      </div>
      {address.isPending || mailOn === undefined ? (
        <Loading />
      ) : address.isError ? (
        <ErrorMessage error={address.error} />
      ) : (
        <AddressCard address={address.data} canManage={canManage} mailOn={mailOn} />
      )}
    </section>
  );
}

function AddressCard({
  address,
  canManage,
  mailOn,
}: {
  readonly address: Address;
  readonly canManage: boolean;
  readonly mailOn: boolean;
}) {
  const tenant = useTenant();
  const [dialog, setDialog] = useState<"set" | "remove" | null>(null);
  const close = () => setDialog(null);
  const resend = useChange({
    call: (to: string) =>
      client.tenant.setAlertAddress({ params: { tenant: tenant.id }, payload: { address: to } }),
    touches: touches(tenant.id),
  });
  const set = address.address;
  return (
    <Card>
      <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-3 px-4 py-3">
        <div className="min-w-0">
          {set === null ? (
            <>
              <div className="font-medium">Not set</div>
              <div className="text-[13px] text-soft">
                Alerts go to admins and any members who opted in.
              </div>
            </>
          ) : (
            <>
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-medium break-all">{set}</span>
                <span
                  className={
                    address.confirmed
                      ? "rounded-full bg-panel px-2 py-px text-xs font-medium text-accent"
                      : "rounded-full bg-near-wash px-2 py-px text-xs font-medium text-near-text"
                  }
                >
                  {address.confirmed ? "Confirmed" : "Pending confirmation"}
                </span>
              </div>
              <div className="text-[13px] text-soft">
                {!mailOn
                  ? "Email is off on this server, so no alerts will be sent here."
                  : address.confirmed
                    ? "Receives budget alerts instead of admins by default."
                    : `Confirmation link sent to ${set} (expires in 7 days). Alerts won't be sent until it's confirmed.`}
              </div>
            </>
          )}
        </div>
        {canManage ? (
          <div className="flex flex-wrap gap-2">
            {set !== null && !address.confirmed && mailOn ? (
              <Button disabled={resend.isPending} onClick={() => resend.mutate(set)} size="sm">
                {resend.isPending ? "Sending…" : "Resend link"}
              </Button>
            ) : null}
            {mailOn ? (
              <Button
                onClick={() => setDialog("set")}
                size="sm"
                variant={set === null ? "primary" : "secondary"}
              >
                {set === null ? "Set address" : "Change address"}
              </Button>
            ) : null}
            {set === null ? null : (
              <Button
                className="text-limit"
                onClick={() => setDialog("remove")}
                size="sm"
                variant="quiet"
              >
                Remove
              </Button>
            )}
          </div>
        ) : null}
      </div>
      {resend.isSuccess && set !== null && !address.confirmed ? (
        <output className="block border-t border-line px-4 py-2.5 text-[13px] text-soft">
          Confirmation link resent to {set} (rate-limited to once per minute).
        </output>
      ) : null}
      {resend.isError ? (
        <div className="border-t border-line px-4 py-2.5">
          <ErrorMessage error={resend.error} />
        </div>
      ) : null}
      {dialog === "set" ? <SetAddress current={set} onClose={close} /> : null}
      {dialog === "remove" && set !== null ? <RemoveAddress address={set} onClose={close} /> : null}
    </Card>
  );
}

const AddressRequest = Schema.Struct({ address: Email });

function SetAddress({
  current,
  onClose,
}: {
  readonly current: string | null;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: (payload: typeof AddressRequest.Type) =>
        client.tenant.setAlertAddress({ params: { tenant: tenant.id }, payload }),
      touches: touches(tenant.id),
    },
    onClose,
  );
  return (
    <FormDialog
      {...form}
      description={`We'll send a confirmation link (valid for 7 days). Once confirmed, ${tenant.name}'s budget alerts go here instead of to admins by default.`}
      onSubmit={(data) =>
        form.submit(decodeForm(AddressRequest, { address: text(data, "address").toLowerCase() }))
      }
      submit={current === null ? "Set address" : "Change address"}
      title={current === null ? "Set alert address" : "Change alert address"}
    >
      <Field label="Email">
        <Input
          autoComplete="off"
          defaultValue={current ?? undefined}
          name="address"
          placeholder="spend-alerts@example.com"
          required
          type="email"
        />
      </Field>
    </FormDialog>
  );
}

function RemoveAddress({
  address,
  onClose,
}: {
  readonly address: string;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: () => client.tenant.removeAlertAddress({ params: { tenant: tenant.id } }),
      touches: touches(tenant.id),
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Remove"
      description={`Stop sending budget alerts to ${address}. Alerts will go back to admins by default.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title="Remove alert address?"
    />
  );
}
