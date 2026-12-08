import { useLocation, useNavigate, useSearch } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { AlertAddress } from "../components/alert-address.tsx";
import { PageHeader } from "../components/page.tsx";
import { SlackChannels } from "../components/slack-channels.tsx";
import { useMailOn } from "../lib/features.ts";
import { LINKED_KEY, useTenant } from "../lib/tenant.ts";

/**
 * Where the organization's budget alerts go, beside the members who get them by mail (each turns
 * their own on or off in Your account): its alert address, and the Slack channels they are posted
 * to; where this Tidegate sends no mail, the channels alone. Slack sends an admin back here once
 * they choose a channel, saying how it went (`slack=`), which the page says once and then takes
 * out of the address.
 */
export default function AlertsPage() {
  const tenant = useTenant();
  const mailOn = useMailOn();
  const navigate = useNavigate({ from: "/settings/alerts" });
  const linked = useSearch({ from: "/_signed/_shell/settings/alerts" }).slack;
  const [outcome, setOutcome] = useState(linked);
  // Slack's answer names the organization too, which the layout opens and takes out of the
  // address first (`app/layout.tsx`); then the outcome leaves it, so a reload doesn't say it again.
  const organizationLinked = useLocation({
    select: (location) => new URLSearchParams(location.searchStr).has(LINKED_KEY),
  });
  useEffect(() => {
    if (linked !== undefined && !organizationLinked) void navigate({ search: {}, replace: true });
  }, [linked, organizationLinked, navigate]);
  return (
    <>
      <PageHeader
        title="Alerts"
        help={
          mailOn === false ? (
            <p>
              Budget alerts for {tenant.name} post to the Slack channels below. Set per-budget alert
              thresholds on the Budgets page.
            </p>
          ) : (
            <p>
              Where {tenant.name}'s budget alerts are sent. Email alerts go to admins (or the
              confirmed alert address instead) plus any members who opt in under Your account. Slack
              alerts post to the channels below. Set per-budget thresholds on the Budgets page.
            </p>
          )
        }
      />
      <div className="flex flex-col gap-10">
        <AlertAddress />
        <SlackChannels onDismiss={() => setOutcome(undefined)} outcome={outcome} />
      </div>
    </>
  );
}
