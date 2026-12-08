import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { Effect, Result } from "effect";
import { useId, useState } from "react";
import {
  type AppDefinition,
  type EnvironmentId,
  type MeterDefinition,
  MAX_TIER_STEPS,
  MeterId,
  type EffectivePrice,
  type Price,
  type Tiers,
} from "../../src/model.ts";
import { type PriceTerms, priceAt } from "../../src/prices.ts";
import { AgentSetup, SetupChoice } from "../components/agent-setup.tsx";
import { Confirm } from "../components/confirm.tsx";
import { DialogForm, FormDialog, wideDialog } from "../components/form-dialog.tsx";
import {
  Card,
  Code,
  Empty,
  ErrorMessage,
  Loading,
  PageHeader,
  sectionTitle,
} from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { Dialog, DialogPopup } from "../components/ui/dialog.tsx";
import { Field, fieldLabel, Input } from "../components/ui/field.tsx";
import { Help } from "../components/ui/help.tsx";
import { RowMenu } from "../components/ui/menu.tsx";
import { Select } from "../components/ui/select.tsx";
import { useCan } from "../lib/access.ts";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { useChange, useFormChange } from "../lib/change.ts";
import { NewBudget, type Setup } from "../components/new-budget.tsx";
import { namesTaken } from "../lib/budget-form.ts";
import { cn } from "../lib/cn.ts";
import { boundary, dollars, meterRemoval, price, quantity, since, tiers } from "../lib/format.ts";
import {
  type Gaps,
  gaps,
  meterAnchor,
  type MeterSummary,
  metersByVendor,
  type VendorMeters,
} from "../lib/meter-list.ts";
import { PRICE_UNITS, readMeter, readPrice } from "../lib/price-form.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

export default function MetersPage() {
  const tenant = useTenant();
  const canDefine = useCan("define");
  const params = { tenant: tenant.id };
  const meters = useQuery({
    queryKey: queryKeys.meters(tenant.id),
    queryFn: () => run(client.tenant.meters({ params })),
  });
  const prices = useQuery({
    queryKey: queryKeys.prices(tenant.id),
    queryFn: () => run(client.tenant.prices({ params })),
  });
  // To say how many budgets each meter has, and takes with it when removed.
  const budgets = useQuery({
    queryKey: queryKeys.budgets(tenant.id),
    queryFn: () => run(client.tenant.budgets({ params })),
  });
  // What a budget on a new meter can be for.
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params })),
  });
  const environments = useQuery({
    queryKey: queryKeys.environments(tenant.id),
    queryFn: () => run(client.tenant.environments({ params })),
  });
  return (
    <>
      <PageHeader
        action={
          canDefine ? (
            <NewMeter
              budgetDialog={{
                apps: apps.data ?? [],
                environments: environments.data ?? [],
                meters: meters.data ?? [],
                priceNow: (meter) =>
                  priceAt(
                    (prices.data ?? []).filter((each) => each.meter === meter),
                    prices.dataUpdatedAt,
                  ),
                taken: namesTaken(budgets.data ?? []),
              }}
            />
          ) : undefined
        }
        title="Meters"
        help={
          <p>
            What vendors bill for, grouped by vendor, along with current unit prices. Services
            reference a meter by its ID when reserving spend. Prices convert usage into dollars for
            dollar budgets; unit budgets aren't affected by price changes.
          </p>
        }
      />
      {meters.isPending || prices.isPending || budgets.isPending ? (
        <Loading />
      ) : meters.isError ? (
        <ErrorMessage error={meters.error} />
      ) : prices.isError ? (
        <ErrorMessage error={prices.error} />
      ) : budgets.isError ? (
        <ErrorMessage error={budgets.error} />
      ) : meters.data.length === 0 ? (
        <Empty>
          No meters yet.{" "}
          {canDefine
            ? "Add a meter to start tracking and budgeting spend."
            : "Ask an admin to add one."}
        </Empty>
      ) : (
        <MeterList
          canDefine={canDefine}
          // As of when the prices arrived, so a price saved since shows once they refresh.
          vendors={metersByVendor(meters.data, prices.data, budgets.data, prices.dataUpdatedAt)}
        />
      )}
    </>
  );
}

function MeterList({
  canDefine,
  vendors,
}: {
  readonly canDefine: boolean;
  readonly vendors: readonly VendorMeters[];
}) {
  return (
    <>
      <Attention gaps={gaps(vendors)} />
      <div className="flex flex-col gap-6">
        {vendors.map((vendor) => (
          <VendorSection canDefine={canDefine} key={vendor.vendor} vendor={vendor} />
        ))}
      </div>
    </>
  );
}

/**
 * The meters that need a look: with no budget, nothing limits their spend, which the Spend page
 * still shows; with no price now, their spend reads only in units. A warning, not more rows: each
 * gap leads with how many meters it holds and what that costs, and names them under that.
 */
function Attention({ gaps: { unpriced, unbudgeted } }: { readonly gaps: Gaps }) {
  if (unpriced.length === 0 && unbudgeted.length === 0) return null;
  return (
    <ul
      aria-label="Meters needing attention"
      className="mb-6 rounded-xl border border-near/35 bg-near-wash"
    >
      {unbudgeted.length === 0 ? null : (
        <Gap
          meters={unbudgeted}
          missing="no budget"
          why={unbudgeted.length === 1 ? "Nothing caps its spend." : "Nothing caps their spend."}
        />
      )}
      {unpriced.length === 0 ? null : (
        <Gap
          meters={unpriced}
          missing="no price"
          why={
            unpriced.length === 1
              ? "Spend is tracked in units only, not dollars."
              : "Spend is tracked in units only, not dollars."
          }
        />
      )}
    </ul>
  );
}

/** How many of a gap's meters show before the rest are asked for. */
const gapShown = 4;

function Gap({
  missing,
  why,
  meters,
}: {
  readonly missing: string;
  readonly why: string;
  readonly meters: readonly string[];
}) {
  // A new organization's default meters all start with neither, so a long list shows its first
  // few until asked for the rest. One more than that shows whole: a button would hide only one.
  const [all, setAll] = useState(false);
  const shown = all || meters.length <= gapShown + 1 ? meters : meters.slice(0, gapShown);
  const hidden = meters.length - shown.length;
  return (
    <li className="flex gap-3 border-near/25 px-4 py-3 not-first:border-t">
      <WarningIcon />
      <div className="min-w-0">
        <p className="text-near-text">
          <strong className="font-semibold">
            {meters.length === 1 ? "1 meter has" : `${quantity(meters.length)} meters have`}{" "}
            {missing}.
          </strong>{" "}
          {why}
        </p>
        <p className="mt-1 text-[13px] leading-relaxed text-soft">
          {shown.map((meter, index) => (
            <span key={meter}>
              {index === 0 ? null : ", "}
              <a className="[overflow-wrap:anywhere]" href={`#${meterAnchor(meter)}`}>
                <Code>{meter}</Code>
              </a>
            </span>
          ))}
          {hidden === 0 ? null : (
            <>
              {", and "}
              <button
                className="cursor-pointer text-ink underline decoration-faint underline-offset-[0.2em] hover:decoration-ink"
                onClick={() => setAll(true)}
                type="button"
              >
                {quantity(hidden)} more
              </button>
            </>
          )}
        </p>
      </div>
    </li>
  );
}

/** A triangle with an exclamation mark, in the warning's amber. */
function WarningIcon() {
  return (
    <svg
      aria-hidden
      className="mt-[3px] shrink-0 text-near"
      fill="none"
      height="16"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth="1.5"
      viewBox="0 0 16 16"
      width="16"
    >
      <path d="M7.13 2.5a1 1 0 0 1 1.74 0l5.5 9.5a1 1 0 0 1-.87 1.5H2.5a1 1 0 0 1-.87-1.5z" />
      <path d="M8 6.25v3" />
      <circle cx="8" cy="11.25" fill="currentColor" r="0.3" />
    </svg>
  );
}

function VendorSection({
  canDefine,
  vendor,
}: {
  readonly canDefine: boolean;
  readonly vendor: VendorMeters;
}) {
  // Vendor names may hold spaces, so the heading's id is React's rather than the name.
  const heading = useId();
  return (
    <section aria-labelledby={heading}>
      <h2 className={cn("mb-2.5", sectionTitle)} id={heading}>
        {vendor.vendor}
      </h2>
      <Card>
        {vendor.meters.map((summary) => (
          <MeterRow
            canDefine={canDefine}
            key={summary.meter.id}
            peers={vendor.meters.map((each) => each.meter.id)}
            summary={summary}
          />
        ))}
      </Card>
    </section>
  );
}

function MeterRow({
  canDefine,
  peers,
  summary,
}: {
  readonly canDefine: boolean;
  /** The meters of its vendor, itself among them, which its price's tiers most likely count. */
  readonly peers: readonly string[];
  readonly summary: MeterSummary;
}) {
  const { meter, schedule, current, next, budgets, archived } = summary;
  const heading = useId();
  const [dialog, setDialog] = useState<
    "price" | "remove" | { readonly unprice: EffectivePrice } | null
  >(null);
  const close = () => setDialog(null);
  return (
    <article
      aria-labelledby={heading}
      className="meter-row scroll-mt-4 border-line px-4 py-3 not-first:border-t"
      id={meterAnchor(meter.id)}
    >
      <div className="min-w-0 self-start [grid-area:name]">
        <h3 className="truncate font-mono text-[13px] font-medium" id={heading} title={meter.id}>
          {meter.id}
        </h3>
        <p
          className="mt-0.5 truncate text-[13px] text-soft"
          title="The metric name in the vendor's usage reports"
        >
          <Code>{meter.vendorMeter}</Code>
        </p>
      </div>
      <div className="min-w-0 [grid-area:price]">
        {current === null ? (
          <p className="text-soft">No price</p>
        ) : (
          <p>
            <span className="font-medium tabular-nums">{price(current)}</span>
            {current.startsAt === 0 ? null : (
              <span className="ml-2 text-[13px] text-soft">{since(current.startsAt)}</span>
            )}
            {current.listPrice ? (
              <span
                className="ml-2 text-[13px] text-soft"
                title="The vendor's public rate, kept current by Tidegate. Set a price to use your own."
              >
                list price
              </span>
            ) : null}
          </p>
        )}
        {current === null ? null : <TierLine price={current} />}
        {next === null ? null : (
          <>
            <p className="text-[13px] text-soft">
              then <span className="tabular-nums text-ink">{price(next)}</span>{" "}
              {since(next.startsAt)}
            </p>
            <TierLine price={next} />
          </>
        )}
        {/* The rest are history: the price now and the next say what a unit costs. */}
        {schedule.length > (current === null ? 0 : 1) + (next === null ? 0 : 1) ? (
          <PriceHistory current={current} schedule={schedule} />
        ) : null}
      </div>
      <div className="text-[13px] [grid-area:budgets] md:text-right">
        {budgets === 0 ? (
          <span className="text-soft">No budgets</span>
        ) : (
          <Link
            className="underline decoration-faint hover:decoration-ink"
            hash={meterAnchor(meter.id)}
            to="/budgets"
          >
            {budgets === 1 ? "1 budget" : `${quantity(budgets)} budgets`}
          </Link>
        )}
      </div>
      {canDefine ? (
        <div className="[grid-area:menu]">
          <RowMenu
            actions={[
              { label: "Set price", onSelect: () => setDialog("price") },
              // List prices are Tidegate's: setting a price replaces them, but they can't be removed.
              ...schedule
                .filter((each) => !each.listPrice)
                .map((each) => ({
                  label: `Remove price ${since(each.startsAt)}`,
                  onSelect: () => setDialog({ unprice: each }),
                  destructive: true,
                })),
              { label: "Remove meter", onSelect: () => setDialog("remove"), destructive: true },
            ]}
            label={`Actions for ${meter.id}`}
          />
          {dialog === "price" ? (
            <NewPrice latest={schedule[0] ?? null} meter={meter.id} onClose={close} peers={peers} />
          ) : null}
          {dialog === "remove" ? (
            <RemoveMeter
              budgets={budgets + archived}
              id={meter.id}
              onClose={close}
              prices={schedule.filter((each) => !each.listPrice).length}
            />
          ) : null}
          {dialog !== null && typeof dialog === "object" ? (
            <RemovePrice onClose={close} price={dialog.unprice} />
          ) : null}
        </div>
      ) : null}
    </article>
  );
}

/** Every price the meter has had or will have, the latest to start first, folded away. */
function PriceHistory({
  schedule,
  current,
}: {
  readonly schedule: readonly EffectivePrice[];
  readonly current: EffectivePrice | null;
}) {
  return (
    <details className="group mt-1">
      <summary className="cursor-pointer list-none text-[13px] text-soft select-none hover:text-ink [&::-webkit-details-marker]:hidden">
        <span aria-hidden className="mr-1 inline-block transition-transform group-open:rotate-90">
          ›
        </span>
        {schedule.length === 2 ? "Both prices" : `All ${quantity(schedule.length)} prices`}
      </summary>
      <ul aria-label="Prices" className="mt-1.5 flex flex-col gap-1 border-l-2 border-line pl-3">
        {schedule.map((each, index) => {
          // Each lasts until the one after it starts, which is the one listed before it.
          const after = schedule[index - 1];
          return (
            <li key={each.startsAt}>
              <span
                className={cn(
                  "tabular-nums",
                  each.startsAt === current?.startsAt ? "font-medium" : "text-soft",
                )}
              >
                {price(each)}
              </span>
              <span className="block text-[13px] text-soft">
                {since(each.startsAt)}
                {after === undefined ? null : `, until ${boundary(after.startsAt)}`}
              </span>
              <TierLine price={each} />
            </li>
          );
        })}
      </ul>
    </details>
  );
}

/** The higher rates a price's large requests pay, if it has tiers. */
function TierLine({ price: priced }: { readonly price: Pick<Price, "tiers"> }) {
  const line = tiers(priced);
  return line === null ? null : (
    <p className="text-[13px] text-soft [overflow-wrap:anywhere]">{line}</p>
  );
}

function NewPrice({
  meter,
  latest,
  peers,
  onClose,
}: {
  readonly meter: string;
  /**
   * The meter's latest price, whose tiers the form starts with, so a new rate doesn't drop them
   * unnoticed.
   */
  readonly latest: Pick<Price, "tiers"> | null;
  readonly peers: readonly string[];
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: (payload: Price) => client.tenant.setPrice({ params: { tenant: tenant.id }, payload }),
      touches: [queryKeys.prices(tenant.id), queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  return (
    <FormDialog
      {...form}
      description="Applies until the next scheduled price starts, including any spend already recorded in that period."
      onSubmit={(data) => form.submit(readPrice(data))}
      submit="Save price"
      title={
        <>
          Set price for <Code>{meter}</Code>
        </>
      }
    >
      <input name="meter" type="hidden" value={meter} />
      <div className="grid gap-4 sm:grid-cols-2">
        <Field description="Up to six decimal places." label="Dollars">
          <Input
            autoComplete="off"
            inputMode="decimal"
            name="dollars"
            placeholder="2.50"
            required
          />
        </Field>
        <Field
          description="Match how the vendor quotes it (e.g., 1,000,000 for per-million tokens)."
          label="Per units"
        >
          <Input defaultValue={1} min={1} name="units" required step={1} type="number" />
        </Field>
      </div>
      <Field
        description="Leave blank to apply from the beginning (before any later price)."
        label="Starts (UTC)"
      >
        <Input name="startsAt" type="datetime-local" />
      </Field>
      <TierFields peers={peers} start={latest?.tiers ?? null} />
    </FormDialog>
  );
}

/**
 * The New price form's tiers, folded away unless the price it follows has them: the meters whose
 * total in one request chooses the rate, and the steps, each for as many units as the price.
 */
function TierFields({
  peers,
  start,
}: {
  readonly peers: readonly string[];
  readonly start: Tiers | null;
}) {
  const [rows, setRows] = useState(Math.max(1, start?.steps.length ?? 0));
  const counted = new Set<string>(start?.over ?? []);
  // A meter the tiers count stays on offer, whatever its vendor.
  const meters = [...new Set([...peers, ...counted])].sort();
  const box = "size-4 shrink-0 accent-accent";
  return (
    <details className="group" open={start !== null}>
      <summary className="cursor-pointer list-none text-[13px] font-medium select-none [&::-webkit-details-marker]:hidden">
        <span aria-hidden className="mr-1 inline-block transition-transform group-open:rotate-90">
          ›
        </span>
        Higher rates for large requests
      </summary>
      <div className="mt-3 flex flex-col gap-4">
        <p className="text-[13px] text-soft">
          When a reservation's combined usage across the selected meters reaches a step threshold,
          every unit of this meter is billed at that step's rate (such as long-prompt pricing).
          Leave empty to use a single rate.
        </p>
        <fieldset className="flex min-w-0 flex-col gap-1">
          <legend className={cn("mb-1.5", fieldLabel)}>Meters counted</legend>
          {meters.map((id) => (
            <label className="flex items-center gap-2 text-[13px]" key={id}>
              <input
                aria-label={id}
                className={box}
                defaultChecked={counted.has(id)}
                name="over"
                type="checkbox"
                value={id}
              />
              <span className="min-w-0 truncate">
                <Code>{id}</Code>
              </span>
            </label>
          ))}
        </fieldset>
        <fieldset className="flex min-w-0 flex-col gap-2">
          <legend className={cn("mb-1.5", fieldLabel)}>
            Steps (same unit scale as base price)
          </legend>
          {Array.from({ length: rows }, (_, index) => {
            const step = start?.steps[index];
            return (
              <div className="grid gap-2 sm:grid-cols-2" key={index}>
                <Input
                  aria-label={`Step ${index + 1} minimum total`}
                  defaultValue={step?.from}
                  min={1}
                  name="stepFrom"
                  placeholder="From (e.g., 100001)"
                  step={1}
                  type="number"
                />
                <Input
                  aria-label={`Step ${index + 1} rate in dollars`}
                  autoComplete="off"
                  defaultValue={step === undefined ? undefined : dollars(step.microdollars)}
                  inputMode="decimal"
                  name="stepDollars"
                  placeholder="Dollars (e.g., 5.00)"
                />
              </div>
            );
          })}
          {rows < MAX_TIER_STEPS ? (
            <Button
              className="self-start"
              onClick={() => setRows(rows + 1)}
              size="sm"
              type="button"
            >
              Add step
            </Button>
          ) : null}
        </fieldset>
      </div>
    </details>
  );
}

function RemovePrice({
  price: removed,
  onClose,
}: {
  readonly price: EffectivePrice;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const { meter, startsAt } = removed;
  const form = useFormChange(
    {
      call: () => client.tenant.removePrice({ params: { tenant: tenant.id, meter, startsAt } }),
      touches: [queryKeys.prices(tenant.id), queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Remove price"
      description="The previous price (if any) will cover this period instead, updating spend calculations accordingly."
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={
        <>
          Remove price for <Code>{meter}</Code> ({since(startsAt)})?
        </>
      }
    />
  );
}

function RemoveMeter({
  id,
  budgets,
  prices,
  onClose,
}: {
  readonly id: string;
  readonly budgets: number;
  readonly prices: number;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const form = useFormChange(
    {
      call: () =>
        client.tenant.removeMeter({ params: { tenant: tenant.id, id: MeterId.make(id) } }),
      touches: [
        queryKeys.meters(tenant.id),
        queryKeys.prices(tenant.id),
        queryKeys.budgets(tenant.id),
      ],
    },
    onClose,
  );
  return (
    <Confirm
      {...form}
      confirm="Remove meter"
      description={`${meterRemoval(budgets, prices)}${budgets === 0 && prices === 0 ? "" : " "}This can't be undone.`}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={
        <>
          Remove meter <Code>{id}</Code>?
        </>
      }
    />
  );
}

/** Where the New meter dialog is: the choice, the agent's steps, the form, or a budget next. */
type MeterSetup = "choose" | "agent" | "manual" | { readonly defined: string };

/**
 * New meter: a choice between having an agent add meters and filling in the form, which asks for
 * the meter and its price now, unless it has none yet. Once both are saved, the dialog offers a
 * budget on the meter, set up with an agent or by hand, in New budget with the meter checked. A
 * meter saved without a price now, none or one that starts later, closes it instead, since New
 * budget counts dollars, which it can't count until it has one.
 */
function NewMeter({ budgetDialog }: { readonly budgetDialog: BudgetDialog }) {
  const tenant = useTenant();
  const [open, setOpen] = useState(false);
  const [setup, setSetup] = useState<MeterSetup>("choose");
  const [invalid, setInvalid] = useState<Error | null>(null);
  // The budget dialog this one hands on to, for the meter it defined.
  const [budgetFor, setBudgetFor] = useState<{ meter: string; setup: Setup } | null>(null);
  const change = useChange({
    // Defining is idempotent, so a retry after a refused price defines nothing twice.
    call: ({ meter, price }: { meter: MeterDefinition; price: Price | null }) =>
      client.tenant.defineMeter({ params: { tenant: tenant.id }, payload: meter }).pipe(
        Effect.andThen(() =>
          price === null
            ? Effect.void
            : client.tenant.setPrice({ params: { tenant: tenant.id }, payload: price }),
        ),
        Effect.as(meter.id),
      ),
    touches: [queryKeys.meters(tenant.id), queryKeys.prices(tenant.id)],
  });
  const onOpenChange = (next: boolean) => {
    setOpen(next);
    if (next) setSetup("choose");
    else {
      setInvalid(null);
      change.reset();
    }
  };
  const budget = (meter: string, next: Setup) => {
    onOpenChange(false);
    setBudgetFor({ meter, setup: next });
  };
  return (
    <>
      <Dialog.Root onOpenChange={onOpenChange} open={open}>
        <Dialog.Trigger render={<Button variant="primary" />}>New meter</Dialog.Trigger>
        <DialogPopup className={wideDialog}>
          {setup === "choose" ? (
            <SetupChoice
              agent="Name the vendor and what you use — your agent will add the meters and prices."
              manual="Enter the meter details and unit price."
              onAgent={() => setSetup("agent")}
              onManual={() => setSetup("manual")}
              title="New meter"
            />
          ) : setup === "agent" ? (
            <AgentSetup
              back={() => setSetup("choose")}
              placeholder="Our OpenAI usage: gpt-5 input and output tokens, at today's list prices. Then a monthly cap on all of it."
              task="add meters for what we use, with their prices, then propose budgets on them"
              title="Set up meters with your agent"
            />
          ) : setup === "manual" ? (
            <MeterForm
              back={() => setSetup("choose")}
              error={invalid ?? change.error}
              onSubmit={(data) => {
                const read = readMeter(data);
                if (Result.isFailure(read)) setInvalid(read.failure);
                else {
                  setInvalid(null);
                  // Once the meters have refreshed, so New budget can offer this one.
                  change.mutate(read.success, {
                    // A budget counts dollars, so only a meter priced now is offered one: not
                    // one saved without a price, or with one that starts later.
                    onSuccess: (defined) =>
                      read.success.price === null || read.success.price.startsAt > Date.now()
                        ? onOpenChange(false)
                        : setSetup({ defined }),
                  });
                }
              }}
              pending={change.isPending}
            />
          ) : (
            <SetupChoice
              agent="Describe the cap you want — your agent will propose a budget."
              cancel="Not now"
              description="Without a budget, nothing caps spend on this meter."
              manual="Set a limit and reset schedule with this meter preselected."
              onAgent={() => budget(setup.defined, "agent")}
              onManual={() => budget(setup.defined, "manual")}
              title={
                <>
                  <Code>{setup.defined}</Code> is ready. Add a budget?
                </>
              }
            />
          )}
        </DialogPopup>
      </Dialog.Root>
      {budgetFor === null ? null : (
        <NewBudget
          {...budgetDialog}
          initialMeters={[budgetFor.meter]}
          initialSetup={budgetFor.setup}
          key={budgetFor.meter}
          onOpenChange={(next) => {
            if (!next) setBudgetFor(null);
          }}
          open
        />
      )}
    </>
  );
}

/** What New budget needs to know, from the Meters page, for a budget on a new meter. */
interface BudgetDialog {
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
  readonly meters: readonly MeterDefinition[];
  readonly priceNow: (meter: string) => PriceTerms | null;
  readonly taken: ReadonlySet<string>;
}

/** The New meter form: the meter, and its price now, with when that starts under Advanced. */
function MeterForm({
  back,
  onSubmit,
  pending,
  error,
}: {
  readonly back: () => void;
  readonly onSubmit: (form: FormData) => void;
  readonly pending: boolean;
  readonly error: Error | null;
}) {
  const [unpriced, setUnpriced] = useState(false);
  const [per, setPer] = useState<string>("1000000");
  return (
    <DialogForm
      back={back}
      description="Meter details can't be changed after creation, though you can update prices anytime."
      error={error}
      onSubmit={onSubmit}
      pending={pending}
      submit={unpriced ? "Create meter" : "Create meter and price"}
      title="New meter"
    >
      <Field
        description="Identifier your services pass when reserving spend (letters, digits, and . _ : -)."
        label="ID"
      >
        <Input autoComplete="off" name="id" placeholder="openai-gpt5-input" required />
      </Field>
      <div className="grid gap-4 sm:grid-cols-2">
        <Field description="Provider that bills for this usage." label="Vendor">
          <Input autoComplete="off" name="vendor" placeholder="openai" required />
        </Field>
        <Field
          description="Metric name as it appears in the vendor's usage reports."
          label="Vendor meter"
        >
          <Input autoComplete="off" name="vendorMeter" placeholder="gpt-5 input_tokens" required />
        </Field>
      </div>
      <fieldset className="flex flex-col gap-1.5" disabled={unpriced}>
        <legend className="mb-1.5 flex items-center gap-1">
          <span className={fieldLabel}>Price</span>
          <Help>
            Current unit price as quoted by the vendor (e.g., $1.25 per 1M tokens), up to six
            decimal places. Required for dollar budgets.
          </Help>
        </legend>
        <div className="flex flex-wrap items-center gap-2">
          <div className="relative w-36">
            <span className="pointer-events-none absolute inset-y-0 left-3 grid place-items-center text-soft">
              $
            </span>
            <Input
              aria-label="Dollars"
              autoComplete="off"
              className="pl-6"
              inputMode="decimal"
              name="dollars"
              placeholder="1.25"
              required={!unpriced}
            />
          </div>
          <Select
            aria-label="Per"
            choices={[
              ...Object.entries(PRICE_UNITS).map(([value, label]) => ({ value, label })),
              { value: "custom", label: "per … units" },
            ]}
            className="w-auto min-w-36"
            disabled={unpriced}
            name="per"
            onValueChange={setPer}
            value={per}
          />
          {per === "custom" ? (
            <Input
              aria-label="Units"
              className="w-32"
              defaultValue={1}
              min={1}
              name="units"
              required={!unpriced}
              step={1}
              type="number"
            />
          ) : null}
        </div>
      </fieldset>
      <label className="-mt-1 flex items-center gap-2 text-[13px] text-soft">
        <input
          checked={unpriced}
          className="size-4 accent-accent"
          name="unpriced"
          onChange={(event) => setUnpriced(event.target.checked)}
          type="checkbox"
        />
        No price yet (e.g., for rate-limiting calls)
      </label>
      <details className="group rounded-xl border border-line [&[open]>summary]:border-b [&[open]>summary]:border-line">
        <summary className="flex cursor-pointer list-none items-center gap-1.5 px-3.5 py-2.5 text-[13px] font-medium select-none [&::-webkit-details-marker]:hidden">
          <svg
            aria-hidden
            className="transition-transform group-open:rotate-90"
            fill="none"
            height="10"
            stroke="currentColor"
            strokeWidth="1.6"
            viewBox="0 0 10 10"
            width="10"
          >
            <path d="M3.5 2 6.5 5 3.5 8" />
          </svg>
          Advanced
          <span className="font-normal text-soft">price start time</span>
        </summary>
        <div className="p-3.5">
          <Field
            description="Leave blank to apply from the beginning (before any later price)."
            label="Price starts (UTC)"
          >
            <Input disabled={unpriced} name="startsAt" type="datetime-local" />
          </Field>
        </div>
      </details>
    </DialogForm>
  );
}
