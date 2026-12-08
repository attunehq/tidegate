import { useMutation } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { ErrorMessage } from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { ApiError, run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { Frame } from "./layout.tsx";

/**
 * Where the link Tidegate mails an organization's new alert address lands
 * (`confirmation_link` in `crates/domain/src/rules/alerts.rs`): whoever reads the address
 * confirms it here, signed in or not, member or not, since the link's token is the proof. It
 * confirms only when they press the button, never as it loads: mail scanners open links, and
 * one opening this must not confirm an address nobody read.
 */
export default function ConfirmAlertAddressPage() {
  const token = useSearch({ from: "/confirm-alert-address" }).token ?? "";
  const confirm = useMutation({
    mutationFn: () => run(client.confirmAlertAddress({ payload: { token } })),
  });
  const notFound =
    token === "" ||
    (confirm.error instanceof ApiError && confirm.error.error._tag === "ConfirmationNotFound");
  if (confirm.isSuccess) {
    const { organization, address } = confirm.data;
    return (
      <Frame>
        <h1 className="font-display text-2xl font-semibold tracking-[-0.02em]">Confirmed</h1>
        <p className="mt-2">
          <span className="font-medium">{address}</span> will now receive {organization}'s budget
          alerts.
        </p>
        <p className="mt-2 text-soft">
          To stop receiving alerts, an admin of {organization} can remove this address in Settings →
          Alerts.
        </p>
      </Frame>
    );
  }
  if (notFound) {
    return (
      <Frame>
        <h1 className="font-display text-2xl font-semibold tracking-[-0.02em]">
          Link invalid or expired
        </h1>
        <p className="mt-2 text-soft">
          Confirmation links expire after 7 days and can only be used once. Ask an organization
          admin to resend it from Settings → Alerts.
        </p>
      </Frame>
    );
  }
  return (
    <Frame>
      <h1 className="font-display text-2xl font-semibold tracking-[-0.02em]">
        Confirm alert address
      </h1>
      <p className="mt-2 text-soft">
        An organization on Tidegate wants to send budget alerts to this email address. Confirm to
        start receiving them.
      </p>
      <div className="mt-8 flex max-w-xs flex-col gap-3">
        <Button
          className="h-11"
          disabled={confirm.isPending}
          onClick={() => confirm.mutate()}
          variant="primary"
        >
          {confirm.isPending ? "Confirming…" : "Confirm"}
        </Button>
        {confirm.isError ? <ErrorMessage error={confirm.error} /> : null}
      </div>
      <p className="mt-6 text-[13px] text-soft">
        Not expecting this? You can safely ignore this page.
      </p>
    </Frame>
  );
}
