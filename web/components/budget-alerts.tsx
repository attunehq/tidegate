import { useState } from "react";
import { allowsAlerts } from "../../src/alerts.ts";
import { guidePage } from "../../src/guide.ts";
import { type AlertKind, type AlertSet, type BudgetState, MAX_ALERTS } from "../../src/model.ts";
import { readAlerts } from "../lib/alert-form.ts";
import { client } from "../lib/client.ts";
import { useFormChange } from "../lib/change.ts";
import { useMailOn, useSlackOn } from "../lib/features.ts";
import { alert } from "../lib/format.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";
import { FormDialog } from "./form-dialog.tsx";
import { Button } from "./ui/button.tsx";
import { fieldLabel, Input } from "./ui/field.tsx";
import { Select } from "./ui/select.tsx";

// A budget's alerts on the Budgets page: what they are, in its panel, and the dialog that changes
// them, from its row's menu or its panel.

/** Where the guide explains alerts, and why a budget shorter than a day can't have them. */
const ALERTS_GUIDE = guidePage("alerts");

const KINDS: readonly { readonly value: AlertKind; readonly label: string }[] = [
  { value: "spent", label: "Spent" },
  { value: "pace", label: "On pace for" },
];

/**
 * Where alerts go when this Tidegate sends no mail: only to Slack, where it posts there, or
 * nowhere; undefined when it sends mail, or until it says.
 */
function useMailOffReach(): "slack" | "nowhere" | undefined {
  const mailOn = useMailOn();
  const slackOn = useSlackOn();
  if (mailOn !== false || slackOn === undefined) return undefined;
  return slackOn ? "slack" : "nowhere";
}

/**
 * A budget's alerts, for its panel: each one, or none; for a budget whose windows are shorter than
 * a day, that it can't have any, and why, in the guide; and where this Tidegate sends no mail,
 * where they go instead, if anywhere.
 */
export function BudgetAlerts({ budget }: { readonly budget: BudgetState }) {
  const reach = useMailOffReach();
  if (!allowsAlerts(budget.definition.window.length)) {
    return (
      <span className="text-soft">
        Unavailable for windows under a day.{" "}
        <a href={ALERTS_GUIDE} rel="noreferrer" target="_blank">
          Why?
        </a>
      </span>
    );
  }
  return (
    <span className="flex flex-col gap-1">
      {budget.alerts.length === 0 ? (
        <span className="text-soft">Off</span>
      ) : (
        <span className="flex flex-wrap gap-x-1.5">
          {budget.alerts.map((each, index) => (
            <span className="whitespace-nowrap" key={`${each.kind} ${each.percent}`}>
              {/* The first reads as a sentence's start; the rest follow it. */}
              {index === 0 ? capitalized(alert(each)) : alert(each)}
              {index === budget.alerts.length - 1 ? null : (
                <span aria-hidden className="ml-1.5 text-faint">
                  ·
                </span>
              )}
            </span>
          ))}
        </span>
      )}
      {reach === "slack" ? (
        <span className="text-soft">
          Email is off on this server, so alerts only post to Slack.
        </span>
      ) : reach === "nowhere" ? (
        <span className="text-soft">
          Neither email nor Slack is configured, so alerts won't be delivered.
        </span>
      ) : null}
    </span>
  );
}

function capitalized(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** One row of the form, keyed so removing a row keeps what was typed in the others. */
interface Row {
  readonly id: number;
  readonly kind: AlertKind;
  readonly percent: number | undefined;
}

/**
 * Changes a budget's alerts: a row for each, of a kind and a percent, which the person adds,
 * changes, and removes, up to `MAX_ALERTS`, and saves together. The set replaces the budget's
 * alerts whole; saving none turns them off.
 */
export function ChangeAlerts({
  budget,
  onClose,
}: {
  readonly budget: BudgetState;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const reach = useMailOffReach();
  const { id, name } = budget.definition;
  const [rows, setRows] = useState<readonly Row[]>(() =>
    budget.alerts.map((each, index) => ({ id: index, ...each })),
  );
  const [next, setNext] = useState(budget.alerts.length);
  const form = useFormChange(
    {
      call: (alerts: AlertSet) =>
        client.tenant.setBudgetAlerts({ params: { tenant: tenant.id, id }, payload: { alerts } }),
      touches: [queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  const add = () => {
    setRows([...rows, { id: next, kind: "spent", percent: undefined }]);
    setNext(next + 1);
  };
  return (
    <FormDialog
      {...form}
      description={
        <>
          Each alert fires once per window when spend reaches its threshold or is on pace to.{" "}
          {reach === "slack"
            ? "Email is off on this server, so alerts only post to Slack."
            : reach === "nowhere"
              ? "Neither email nor Slack is configured, so alerts won't be delivered."
              : null}
        </>
      }
      onSubmit={(data) => form.submit(readAlerts(data))}
      submit="Save alerts"
      title={<>Alerts for {name}</>}
    >
      <fieldset className="flex flex-col gap-2">
        <legend className={`${fieldLabel} mb-1.5`}>Alerts</legend>
        {rows.length === 0 ? (
          <p className="rounded-lg bg-sunken px-3 py-2 text-[13px] text-soft">
            No alerts configured.
          </p>
        ) : (
          rows.map((row, index) => (
            <div className="flex items-center gap-2" key={row.id}>
              <Select
                aria-label={`Alert ${index + 1}: kind`}
                choices={KINDS}
                className="w-36 shrink-0"
                defaultValue={row.kind}
                name="kind"
              />
              <Input
                aria-label={`Alert ${index + 1}: percent of the limit`}
                className="w-24"
                defaultValue={row.percent}
                inputMode="numeric"
                max={1000}
                min={1}
                name="percent"
                placeholder="100"
                required
                step={1}
                type="number"
              />
              <span className="text-soft">% of the limit</span>
              <Button
                aria-label={`Remove alert ${index + 1}`}
                className="ml-auto size-8 px-0"
                onClick={() => setRows(rows.filter((each) => each.id !== row.id))}
                size="sm"
                variant="quiet"
              >
                <svg
                  aria-hidden
                  fill="none"
                  height="12"
                  stroke="currentColor"
                  strokeWidth="1.6"
                  viewBox="0 0 14 14"
                  width="12"
                >
                  <path d="M3 3l8 8M11 3l-8 8" />
                </svg>
              </Button>
            </div>
          ))
        )}
        <div className="flex items-center gap-3">
          <Button disabled={rows.length >= MAX_ALERTS} onClick={add} size="sm">
            Add alert
          </Button>
          {rows.length >= MAX_ALERTS ? (
            <span className="text-[13px] text-soft">Up to {MAX_ALERTS} alerts per budget.</span>
          ) : null}
        </div>
      </fieldset>
    </FormDialog>
  );
}
