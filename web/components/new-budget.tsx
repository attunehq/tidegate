// The New budget dialog, which the Budgets page opens, and the Meters page after a new meter's
// last step, and the limit field it shares with changing a budget's limit. It is apart from the
// Budgets page so the Meters page's code doesn't carry that page's.

import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Result } from "effect";
import { type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from "react";
import type {
  AppDefinition,
  BudgetState,
  BudgetUnit,
  EnvironmentId,
  MeterDefinition,
  NewBudgetFields,
} from "../../src/model.ts";
import type { PriceTerms } from "../../src/prices.ts";
import { mostSpent, spentQuery } from "../lib/already-spent.ts";
import { run } from "../lib/api.ts";
import { useFormChange } from "../lib/change.ts";
import { client } from "../lib/client.ts";
import {
  anchorText,
  type BudgetDraft,
  CUSTOM_UNITS,
  type CustomUnit,
  draftOf,
  newDraft,
  readBudget,
  suggestName,
  type WindowChoice,
  windowWord,
  readAnchor,
  type Zone,
} from "../lib/budget-form.ts";
import { cn } from "../lib/cn.ts";
import { boundary, cents, dollars, price, quantity } from "../lib/format.ts";
import { text } from "../lib/form.ts";
import { fuzzyFilter } from "../lib/fuzzy.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";
import { isPreset, PRESETS, WINDOW_PRESETS } from "../lib/windows.ts";
import { AgentSetup, SetupChoice } from "./agent-setup.tsx";
import { DialogForm, wideDialog } from "./form-dialog.tsx";
import { Code } from "./page.tsx";
import { Button } from "./ui/button.tsx";
import { Dialog, DialogPopup } from "./ui/dialog.tsx";
import { Field, fieldLabel, Input } from "./ui/field.tsx";
import { Help } from "./ui/help.tsx";
import { Select } from "./ui/select.tsx";

/** A meter's price now, or null if it has none. */
export type PriceNow = (meter: string) => PriceTerms | null;

/**
 * A limit in the budget's unit: dollars, which every budget New budget defines counts, or, for one
 * an agent defined in a meter's units, those units.
 */
export function LimitField({
  unit,
  defaultValue,
}: {
  readonly unit: BudgetUnit;
  readonly defaultValue?: number | undefined;
}) {
  return (
    <Field
      description={
        unit === "units"
          ? "Maximum units allowed per window."
          : "Maximum spend per window, priced at the time of each reservation."
      }
      label="Limit"
    >
      {unit === "units" ? (
        <Input
          defaultValue={defaultValue}
          key="units"
          min={0}
          name="limit"
          required
          step={1}
          type="number"
        />
      ) : (
        <div className="relative">
          <span
            aria-hidden
            className="pointer-events-none absolute inset-y-0 left-3 grid place-items-center text-sm text-soft"
          >
            $
          </span>
          <Input
            autoComplete="off"
            className="pl-6"
            defaultValue={defaultValue === undefined ? undefined : dollars(defaultValue).slice(1)}
            inputMode="decimal"
            key="dollars"
            name="limit"
            placeholder="50.00"
            required
          />
        </div>
      )}
    </Field>
  );
}

const pair = "grid gap-4 sm:grid-cols-2";

/** Whether a budget in dollars can count the meter: it is still defined, and has a price now. */
function eligible(meters: readonly MeterDefinition[], priceNow: PriceNow, id: string): boolean {
  return priceNow(id) !== null && meters.some((each) => each.id === id);
}

/** The most chosen meters the picker names below its list before it counts the rest. */
const NAMED = 8;

/**
 * The meters a new budget counts, by vendor, with a search over their ids, vendors, and the
 * vendors' names for them, since an organization can have many. Each vendor has a box that checks
 * or clears all of its meters the search shows. Each meter says its price now; one with none
 * can't be checked, since a budget counts dollars. The chosen ones are sent as hidden `meters`
 * fields rather than by their boxes, so a meter the search hides stays chosen, and are named
 * below the list, each with a button to take it out. One that loses its price, or is removed,
 * while the form is open is no longer sent, and the list says so.
 */
function MeterPicker({
  meters,
  checked,
  onChange,
  priceNow,
}: {
  readonly meters: readonly MeterDefinition[];
  readonly checked: ReadonlySet<string>;
  readonly onChange: (checked: ReadonlySet<string>) => void;
  readonly priceNow: PriceNow;
}) {
  const [query, setQuery] = useState("");
  const search = useRef<HTMLInputElement>(null);
  const searching = query.trim() !== "";
  // Searching, the best match leads, and its vendor with it; otherwise vendors go by name.
  const shown = fuzzyFilter(meters, query, (each) => [each.id, each.vendor, each.vendorMeter]);
  const vendors = searching
    ? [...new Set(shown.map((each) => each.vendor))]
    : [...new Set(meters.map((each) => each.vendor))].sort();
  const toggle = (ids: readonly string[], on: boolean) => {
    const next = new Set(checked);
    for (const id of ids) {
      if (on) next.add(id);
      else next.delete(id);
    }
    onChange(next);
  };
  // Checked, and still countable: the meters and prices refresh while the form is open.
  const chosen = [...checked].filter((id) => eligible(meters, priceNow, id));
  const dropped = [...checked].filter((id) => !eligible(meters, priceNow, id));
  const box = "size-4 shrink-0 accent-accent disabled:cursor-not-allowed";
  // Escape clears a search, wherever among the meters focus is, before it closes the dialog.
  const clearOnEscape = (event: KeyboardEvent) => {
    if (event.key === "Escape" && query !== "") {
      event.preventDefault();
      event.stopPropagation();
      setQuery("");
      search.current?.focus();
    }
  };
  return (
    // A fieldset is as wide as its content by default, which a long id would widen past the
    // dialog.
    <fieldset className="flex min-w-0 flex-col gap-1.5">
      <legend className="mb-1.5 flex items-center gap-1">
        <span className={fieldLabel}>Meters</span>
        <Help>
          Counts spend in dollars across all selected meters. Only priced meters can be selected.
          Meters added later aren't included automatically.
        </Help>
      </legend>
      {chosen.map((id) => (
        <input key={id} name="meters" type="hidden" value={id} />
      ))}
      <div className="overflow-hidden rounded-xl border border-line focus-within:border-accent focus-within:ring-3 focus-within:ring-accent/15">
        <label className="flex items-center gap-2 border-b border-line px-3">
          <svg
            aria-hidden
            className="shrink-0 text-faint"
            fill="none"
            height="14"
            stroke="currentColor"
            strokeLinecap="round"
            strokeWidth="1.6"
            viewBox="0 0 14 14"
            width="14"
          >
            <circle cx="6" cy="6" r="4.25" />
            <path d="m9.25 9.25 3 3" />
          </svg>
          <input
            aria-label="Search meters"
            autoComplete="off"
            ref={search}
            className="h-9 w-full bg-transparent text-sm text-ink outline-none placeholder:text-faint [&::-webkit-search-cancel-button]:hidden"
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              // Enter searches, rather than defining the budget half chosen.
              if (event.key === "Enter") event.preventDefault();
              clearOnEscape(event);
            }}
            placeholder={`Search ${quantity(meters.length)} meter${meters.length === 1 ? "" : "s"} by name or vendor`}
            type="search"
            value={query}
          />
        </label>
        {/* A fixed height, so the dialog doesn't move under the search box as matches come and go. */}
        <div className="h-64 overflow-y-auto">
          {vendors.length === 0 ? (
            <p className="px-3 py-4 text-center text-[13px] text-soft">
              {meters.length === 0 ? "No meters yet." : "No matching meters."}
            </p>
          ) : null}
          {vendors.map((vendor) => {
            const own = shown.filter((each) => each.vendor === vendor).map((each) => each.id);
            const open = own.filter((id) => priceNow(id) !== null);
            const count = open.filter((id) => checked.has(id)).length;
            return (
              <div className="border-line not-first:border-t" key={vendor}>
                <label className="flex items-center gap-2 bg-sunken px-3 py-1.5 text-[13px] font-medium">
                  <input
                    aria-label={`All ${searching ? "matching " : ""}${vendor} meters`}
                    checked={open.length > 0 && count === open.length}
                    className={box}
                    disabled={open.length === 0}
                    onChange={(event) => toggle(open, event.target.checked)}
                    onKeyDown={clearOnEscape}
                    ref={(input) => {
                      if (input !== null) input.indeterminate = count > 0 && count < open.length;
                    }}
                    type="checkbox"
                  />
                  <span className="min-w-0 truncate">{vendor}</span>
                  <span className="shrink-0 font-normal text-soft">
                    {count === 0 ? "" : `${quantity(count)} of ${quantity(open.length)}`}
                  </span>
                </label>
                <ul>
                  {own.map((id) => {
                    const current = priceNow(id);
                    return (
                      <li key={id}>
                        <label
                          className={cn(
                            "flex items-center gap-2 px-3 py-1 pl-8 text-[13px]",
                            current === null && "cursor-not-allowed text-faint",
                          )}
                        >
                          <input
                            aria-label={id}
                            checked={checked.has(id)}
                            className={box}
                            disabled={current === null}
                            onChange={(event) => toggle([id], event.target.checked)}
                            onKeyDown={clearOnEscape}
                            type="checkbox"
                          />
                          <span className="min-w-0 truncate">
                            <Code>{id}</Code>
                          </span>
                          <span className="ml-auto shrink-0 pl-2 text-soft tabular-nums">
                            {current === null ? "No price" : price(current)}
                          </span>
                        </label>
                      </li>
                    );
                  })}
                </ul>
              </div>
            );
          })}
        </div>
        {dropped.length === 0 ? null : (
          <output className="block border-t border-line px-3 py-2 text-[13px] break-words text-soft">
            {dropped.join(", ")} no longer {dropped.length === 1 ? "has" : "have"} a price and won't
            be included.
          </output>
        )}
        {chosen.length === 0 ? null : (
          <div className="flex flex-wrap items-center gap-1.5 border-t border-line bg-sunken px-3 py-2 text-[13px]">
            <span className="text-soft">{quantity(chosen.length)} selected:</span>
            {chosen.slice(0, NAMED).map((id) => (
              <span
                className="inline-flex max-w-full min-w-0 items-center gap-1 rounded-full border border-line bg-surface py-px pr-1 pl-2"
                key={id}
              >
                <span className="min-w-0 truncate" title={id}>
                  <Code>{id}</Code>
                </span>
                <button
                  aria-label={`Remove ${id}`}
                  className="grid size-4 shrink-0 cursor-pointer place-items-center rounded-full text-faint hover:bg-panel hover:text-ink"
                  onClick={() => toggle([id], false)}
                  onKeyDown={clearOnEscape}
                  type="button"
                >
                  <svg
                    aria-hidden
                    fill="none"
                    height="8"
                    stroke="currentColor"
                    strokeLinecap="round"
                    strokeWidth="1.6"
                    viewBox="0 0 8 8"
                    width="8"
                  >
                    <path d="m1.5 1.5 5 5m0-5-5 5" />
                  </svg>
                </button>
              </span>
            ))}
            {chosen.length > NAMED ? (
              <span className="text-soft">and {quantity(chosen.length - NAMED)} more</span>
            ) : null}
            <button
              className="ml-auto cursor-pointer text-soft underline-offset-2 hover:text-ink hover:underline"
              onClick={() => onChange(new Set())}
              onKeyDown={clearOnEscape}
              type="button"
            >
              Clear
            </button>
          </div>
        )}
      </div>
    </fieldset>
  );
}

/** How a new budget's dialog goes: a choice, then the agent's steps or the form. */
export type Setup = "choose" | "agent" | "manual";

/**
 * New budget: a choice between having an agent set budgets up and filling in the form. The form
 * asks for what most budgets need, the meters, limit, when it resets, and app, and keeps the rest
 * under Advanced: an environment, labels, a split, and a limit shared among a split's values. It
 * suggests a name from what's chosen until one is typed; Tidegate chooses the id. Opened from the page's button, or, with
 * `open`, by whatever shows it: a new meter's last step, with `initialMeters` checked, or a budget's
 * Duplicate as new, with the form filled from `from`, which stays as it is.
 */
export function NewBudget({
  apps,
  environments,
  meters,
  priceNow,
  taken,
  open,
  onOpenChange,
  initialMeters = [],
  initialSetup = "choose",
  from,
}: {
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
  readonly meters: readonly MeterDefinition[];
  readonly priceNow: PriceNow;
  /** The names budgets have, as `nameKey`s (`namesTaken`), which a suggested name steers clear of. */
  readonly taken: ReadonlySet<string>;
  readonly open?: boolean;
  readonly onOpenChange?: (open: boolean) => void;
  readonly initialMeters?: readonly string[];
  /** Where it opens: at the choice, or, where that was asked already, at one of the two. */
  readonly initialSetup?: Setup;
  /** The budget whose definition fills the form, to define a new one like it. */
  readonly from?: BudgetState;
}) {
  const tenant = useTenant();
  const [setup, setSetup] = useState<Setup>(initialSetup);
  // Each opening starts a fresh form, rather than the last one's choices.
  const [opened, setOpened] = useState(0);
  const form = useFormChange(
    {
      call: (definition: NewBudgetFields) =>
        client.tenant.defineBudget({ params: { tenant: tenant.id }, payload: definition }),
      touches: [queryKeys.budgets(tenant.id), queryKeys.environments(tenant.id)],
    },
    // Shown from elsewhere, it says when it closes, budget defined or not.
    onOpenChange === undefined ? undefined : () => onOpenChange(false),
  );
  const isOpen = open ?? form.open;
  const change = (next: boolean) => {
    if (next) {
      setSetup("choose");
      setOpened((count) => count + 1);
      onOpenChange?.(true);
    }
    form.onOpenChange(next);
  };
  return (
    <Dialog.Root onOpenChange={change} open={isOpen}>
      {open === undefined ? (
        <Dialog.Trigger render={<Button variant="primary" />}>New budget</Dialog.Trigger>
      ) : null}
      <DialogPopup className={wideDialog}>
        {setup === "choose" ? (
          <SetupChoice
            agent="Describe what you want to cap — your agent will read your meters and prices and propose budgets."
            manual="Pick meters, set a limit, and choose a reset schedule."
            onAgent={() => setSetup("agent")}
            onManual={() => setSetup("manual")}
            title="New budget"
          />
        ) : setup === "agent" ? (
          <AgentSetup
            back={() => setSetup("choose")}
            context={
              initialMeters.length === 0
                ? undefined
                : `It's for the meter${initialMeters.length === 1 ? "" : "s"} ${initialMeters.join(", ")}.`
            }
            placeholder="Cap OpenAI at $500 a month, and each user at $5 a day."
            task="set up budgets"
            title="Set up budgets with your agent"
          />
        ) : (
          <BudgetForm
            apps={apps}
            back={from === undefined ? () => setSetup("choose") : undefined}
            description={
              from === undefined ? undefined : (
                <>
                  Copied from <span className="font-medium">{from.definition.name}</span>. Edit any
                  fields before creating — the original budget won't be changed.
                </>
              )
            }
            environments={environments}
            error={form.error}
            initial={from === undefined ? undefined : draftOf(from, meters, taken)}
            initialMeters={initialMeters}
            key={opened}
            meters={meters}
            onSubmit={(data) => form.submit(readBudget(data, { priceNow, now: Date.now() }))}
            pending={form.pending}
            priceNow={priceNow}
            taken={taken}
          />
        )}
      </DialogPopup>
    </Dialog.Root>
  );
}

const advanced =
  "group rounded-xl border border-line [&[open]>summary]:border-b [&[open]>summary]:border-line";

/** The New budget form's fields, in the dialog `NewBudget` opens. */
function BudgetForm({
  apps,
  environments,
  meters,
  priceNow,
  taken,
  initialMeters,
  initial,
  description = "Meters, scope, and reset schedule are fixed after creation — only the limit and alerts can be edited later.",
  back,
  onSubmit,
  pending,
  error,
}: {
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
  readonly meters: readonly MeterDefinition[];
  readonly priceNow: PriceNow;
  readonly taken: ReadonlySet<string>;
  readonly initialMeters: readonly string[];
  /** What the form starts with, where it isn't empty. */
  readonly initial: BudgetDraft | undefined;
  readonly description?: ReactNode;
  readonly back: (() => void) | undefined;
  readonly onSubmit: (form: FormData) => void;
  readonly pending: boolean;
  readonly error: Error | null;
}) {
  // What the form starts with, as of when it opened.
  const [draft] = useState<BudgetDraft>(() => initial ?? newDraft(initialMeters, Date.now()));
  // A meter with no price can't be counted in dollars, so it starts unchecked, as it stays.
  const [checked, setChecked] = useState<ReadonlySet<string>>(
    new Set(draft.meters.filter((meter) => priceNow(meter) !== null)),
  );
  const [window, setWindow] = useState<WindowChoice>(draft.window);
  const [count, setCount] = useState(String(draft.count));
  const [per, setPer] = useState<CustomUnit>(draft.per);
  // Kept here, not in the field, so trying a preset and coming back to Custom keeps it.
  const [start, setStart] = useState<Start>(() => ({
    zone: "utc",
    text: draft.anchor === null ? "" : anchorText(draft.anchor, "utc"),
    at: draft.anchor ?? undefined,
  }));
  const [app, setApp] = useState(draft.app);
  const [environment, setEnvironment] = useState(draft.environment);
  const { ref: fields, value: defined, onInput } = useDefined(priceNow);
  // The name the person typed, or null while the form suggests one. Once they type, it stays
  // theirs, even emptied, so the suggestion never comes back under their typing.
  const [typed, setTyped] = useState<string | null>(draft.name);
  const suggested = suggestName(
    {
      meters: meters.filter((each) => checked.has(each.id) && priceNow(each.id) !== null),
      app: app === "" ? null : app,
      window: windowWord(window, Number(count), per),
    },
    taken,
  );
  // A count that isn't whole, from a budget duplicated with a window shorter than an hour.
  const whole = Number.isInteger(draft.count);
  const environmentChoices = [
    ...new Set([...environments, ...(draft.environment === "" ? [] : [draft.environment])]),
  ];
  return (
    <DialogForm
      back={back}
      description={description}
      error={error}
      onSubmit={onSubmit}
      pending={pending}
      submit="Create budget"
      title="New budget"
    >
      <div className="contents" onInput={onInput} ref={fields}>
        <MeterPicker checked={checked} meters={meters} onChange={setChecked} priceNow={priceNow} />
        <div className={pair}>
          <LimitField
            defaultValue={draft.unit === "microdollars" ? draft.limit : undefined}
            unit="microdollars"
          />
          <Field
            description="Monthly resets on the 1st, weekly on Monday, and daily at 00:00 UTC. New budgets include spend already in the current window."
            label="Resets"
          >
            <Select
              choices={[
                ...PRESETS.map((value) => ({ value, label: WINDOW_PRESETS[value].label })),
                { value: "custom", label: "Custom" },
              ]}
              name="window"
              onValueChange={(value) => setWindow(isPreset(value) ? value : "custom")}
              value={window}
            />
          </Field>
        </div>
        {window === "custom" ? (
          <>
            <fieldset className="flex flex-col gap-1">
              <legend className={cn("mb-1.5", fieldLabel)}>Window length</legend>
              <div className="flex gap-2">
                <Input
                  aria-label="How many"
                  className="w-20 shrink-0"
                  min={whole ? 1 : 0}
                  name="count"
                  onChange={(event) => setCount(event.target.value)}
                  required
                  step={whole ? 1 : "any"}
                  type="number"
                  value={count}
                />
                <Select
                  aria-label="Unit"
                  choices={CUSTOM_UNITS.map((value) => ({ value, label: value }))}
                  name="unit"
                  onValueChange={(value) =>
                    setPer(CUSTOM_UNITS.find((each) => each === value) ?? "days")
                  }
                  value={per}
                />
              </div>
            </fieldset>
            <WindowStart onChange={setStart} start={start} />
          </>
        ) : null}
        <AlreadySpent defined={defined} />
        <div className={pair}>
          <Field description="Must be unique among active budgets." label="Name">
            <Input
              autoComplete="off"
              maxLength={128}
              name="name"
              onChange={(event) => setTyped(event.target.value)}
              required
              value={typed ?? suggested}
            />
          </Field>
          {apps.length === 0 && draft.app === "" ? null : (
            <Field description="Limit spend to one app, or count all reservations." label="App">
              <Select
                choices={[
                  { value: "", label: "All apps (including unassigned keys)" },
                  ...apps.map((each) => ({ value: each.id, label: each.id })),
                ]}
                name="app"
                onValueChange={setApp}
                value={app}
              />
            </Field>
          )}
        </div>
        {/* Closed, its fields are still in the form, so what was set in them is sent. */}
        <details
          className={advanced}
          open={draft.environment !== "" || draft.labels !== "" || draft.splitBy !== ""}
        >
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
            <span className="font-normal text-soft">
              {environmentChoices.length < 2 ? "" : "environment, "}labels, split
            </span>
          </summary>
          <div className="flex flex-col gap-4 p-3.5">
            {environmentChoices.length < 2 && draft.environment === "" ? null : (
              <Field
                description="Limit spend to one environment, or count all environments."
                label="Environment"
              >
                <Select
                  choices={[
                    { value: "", label: "All environments" },
                    ...environmentChoices.map((each) => ({ value: each, label: each })),
                  ]}
                  name="environment"
                  onValueChange={setEnvironment}
                  value={environment}
                />
              </Field>
            )}
            <div className={pair}>
              {draft.exactLabels === null ? (
                <Field
                  description="Match reservations with these key=value labels, comma-separated. Escape commas with \, and backslashes with \\."
                  label="Labels"
                >
                  <Input
                    autoComplete="off"
                    defaultValue={draft.labels}
                    name="labels"
                    placeholder="kind=bulk"
                  />
                </Field>
              ) : (
                <Field
                  description="Preserved as-is because one or more values contain surrounding spaces or line breaks."
                  label="Labels"
                >
                  <Input
                    readOnly
                    value={Object.entries(draft.exactLabels)
                      .map(([key, value]) => `${key}=${JSON.stringify(value)}`)
                      .join(", ")}
                  />
                  <input
                    name="exactLabels"
                    type="hidden"
                    value={JSON.stringify(draft.exactLabels)}
                  />
                </Field>
              )}
              <Field
                description="Apply the full limit separately to each value of these label keys."
                label="Split by"
              >
                <Input
                  autoComplete="off"
                  defaultValue={draft.splitBy}
                  name="splitBy"
                  placeholder="user"
                />
              </Field>
            </div>
            <div className={pair}>
              <Field
                description="With a split, divides the limit above by this number (e.g., $500 across 10 gives $50 each). Additional values don't reduce each share."
                label="Divide evenly among"
              >
                <Input min={1} name="among" step={1} type="number" />
              </Field>
            </div>
          </div>
        </details>
      </div>
    </DialogForm>
  );
}

/** The budget the form defines, read whole from its fields, and whether it names a limit yet. */
interface Defined {
  readonly budget: NewBudgetFields;
  readonly limitGiven: boolean;
  /** What it would count now, or null for a budget that starts with nothing (`spentQuery`). */
  readonly asked: ReturnType<typeof spentQuery>;
}

/** The longest a timer waits: about 24 days, past which it fires at once. */
const LONGEST_WAIT = 2 ** 31 - 1;

/**
 * The budget the form defines, read from its fields a moment after each change, and again when
 * its current window ends, the way it would be sent, or null while they don't define one. The
 * fields go in an element with `ref` and `onInput`. An empty limit or a name still being typed
 * doesn't stop it, so what's already spent shows before either is done.
 */
function useDefined(priceNow: PriceNow) {
  const ref = useRef<HTMLDivElement>(null);
  const [, setEdits] = useState(0);
  const [value, setValue] = useState<Defined | null>(null);
  // After every render: the choices that are state change through one, the typed fields through
  // `onInput`, which counts an edit.
  useEffect(() => {
    const timer = setTimeout(() => {
      const form = ref.current?.closest("form");
      if (form === null || form === undefined) return;
      const fields = new FormData(form);
      const limitGiven = text(fields, "limit") !== "";
      if (!limitGiven) fields.set("limit", "1000000");
      fields.set("name", "budget");
      const at = Date.now();
      const read = readBudget(fields, { priceNow, now: at });
      const next = Result.isSuccess(read)
        ? { budget: read.success, limitGiven, asked: spentQuery(read.success, at) }
        : null;
      // Unchanged, in the same window, it stays as it was, so it isn't asked for again.
      setValue((last) => (JSON.stringify(last) === JSON.stringify(next) ? last : next));
    }, 300);
    return () => clearTimeout(timer);
  });
  // Once the window ends, the budget would count the next one.
  const end = value?.asked?.window.end;
  useEffect(() => {
    if (end === undefined) return;
    const timer = setTimeout(
      () => setEdits((edits) => edits + 1),
      Math.min(Math.max(0, end - Date.now()), LONGEST_WAIT),
    );
    return () => clearTimeout(timer);
  }, [end]);
  return { ref, value, onInput: () => setEdits((edits) => edits + 1) };
}

/**
 * What the budget would hold the moment it's defined: one with an anchor counts the spend already
 * in its current window, which can leave it little of its limit, or put it over, refusing what it
 * counts at once. Said before it's defined, so that's never a surprise.
 */
function AlreadySpent({ defined }: { readonly defined: Defined | null }) {
  const tenant = useTenant();
  const asked = defined?.asked ?? null;
  const report = useQuery({
    // The query as text: a label key such as `__proto__` drops out of a key hashed as an object.
    queryKey: [...queryKeys.spend(tenant.id), "already", JSON.stringify(asked?.query ?? null)],
    // With the budget it answers for, which the line is drawn from: while the next is read, the
    // one on screen still describes its own.
    queryFn: () =>
      defined === null || asked === null
        ? Promise.resolve(null)
        : run(client.tenant.spend({ params: { tenant: tenant.id }, payload: asked.query })).then(
            (spend) => ({ defined, asked, spent: mostSpent(spend, defined.budget) }),
          ),
    enabled: asked !== null,
    placeholderData: keepPreviousData,
  });
  if (asked === null) return null;
  const line = (children: ReactNode, over = false) => (
    <p
      aria-live="polite"
      className={cn(
        "-mt-1 text-[13px] transition-opacity",
        over ? "text-limit" : "text-soft",
        report.isPlaceholderData && "opacity-60",
      )}
    >
      {children}
    </p>
  );
  if (report.isError) return line("Couldn't load current window spend.");
  if (report.data === undefined || report.data === null) return null;
  const { budget, limitGiven } = report.data.defined;
  const { window } = report.data.asked;
  const { spent } = report.data;
  const since = boundary(window.start);
  const until = boundary(window.end);
  // In dollars, about: the report can round under what the budget holds (`lib/already-spent.ts`).
  const amount = (value: number) =>
    budget.unit === "units" ? (
      <>
        {quantity(value)} <Code>{budget.meters[0]}</Code>
      </>
    ) : (
      `~${cents(value)}`
    );
  const split = budget.splitBy.length > 0;
  const who = budget.splitBy.map((key, index) => (
    <span key={key}>
      {index === 0 ? null : " and "}
      <Code>{key}</Code>
    </span>
  ));
  const over = limitGiven && spent >= budget.limit;
  const refuses = split ? (
    <>
      calls for that {who} will be denied until {until}.
    </>
  ) : (
    <>matching calls will be denied until {until}.</>
  );
  if (spent === 0) {
    return over
      ? line(<>Nothing spent yet, but with a $0 limit, {refuses}</>, true)
      : line(`Nothing spent in this window yet (since ${since}).`);
  }
  return line(
    <>
      Already spent since {since}: {split ? "up to " : null}
      {amount(spent)}
      {split ? <> for one {who}</> : null}.{" "}
      {!limitGiven ? null : over ? (
        <>Already at the limit — {refuses}</>
      ) : split ? (
        <>Each starts with at least {amount(budget.limit - spent)} remaining.</>
      ) : (
        <>Starts with {amount(budget.limit - spent)} remaining.</>
      )}
    </>,
    over,
  );
}

/**
 * Where a custom window starts, as the field shows it, in UTC or the browser's time zone, and the
 * moment it names: undefined while it's empty, NaN while it names none, such as a local time the
 * clocks skip.
 */
interface Start {
  readonly zone: Zone;
  readonly text: string;
  readonly at: number | undefined;
}

/**
 * Where a custom window starts, as a date and time in UTC or the browser's time zone. The moment
 * is what it holds: switching zones shows that moment in the other, never reading the text again,
 * since a local time the clocks go back over names two moments. It is sent as `anchor`, in UTC,
 * whichever zone is shown, and the other zone's reading is shown beneath it.
 */
function WindowStart({
  start,
  onChange,
}: {
  readonly start: Start;
  readonly onChange: (start: Start) => void;
}) {
  const { zone, text, at } = start;
  // The moment named, if the text names one.
  const moment = at === undefined || Number.isNaN(at) ? undefined : at;
  const localZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const reading = (shown: Zone) =>
    moment === undefined ? "" : anchorText(moment, shown).replace("T", " ");
  return (
    <Field
      description={`Anchor time for repeating windows. New budgets include spend already in the current window. Leave blank to start on the first reservation. Local time uses ${localZone}.`}
      label="Start time"
    >
      <div className="flex gap-2">
        <Input
          className="min-w-0 flex-1"
          onChange={(event) =>
            onChange({ zone, text: event.target.value, at: readAnchor(event.target.value, zone) })
          }
          // To the second or millisecond, where the moment has them.
          step={text.length > 16 ? "any" : undefined}
          type="datetime-local"
          value={text}
        />
        <ZoneChoice
          onChange={(next) =>
            // A moment shows in the other zone; text that names none is read again in it, as the
            // form will read it.
            onChange(
              moment === undefined
                ? { zone: next, text, at: readAnchor(text, next) }
                : { zone: next, text: anchorText(moment, next), at },
            )
          }
          zone={zone}
        />
      </div>
      {/* What's sent: the moment in UTC, or the text that names none, for the form to refuse. */}
      <input
        name="anchor"
        type="hidden"
        value={moment === undefined ? text : anchorText(moment, "utc")}
      />
      <input name="zone" type="hidden" value={moment === undefined ? zone : "utc"} />
      <p aria-live="polite" className="text-[13px] text-soft tabular-nums">
        {at === undefined
          ? "Starts on the first reservation."
          : moment === undefined
            ? zone === "local"
              ? `That time doesn't exist in ${localZone} due to daylight saving time. Pick another.`
              : "Pick a date and time."
            : zone === "utc"
              ? `${reading("local")} in ${localZone}.`
              : `${reading("utc")} UTC.`}
      </p>
    </Field>
  );
}

/** Two choices as halves of one control (`UnitChoice`, `ZoneChoice`), and each half. */
const segments = "grid h-9 grid-cols-2 rounded-lg border border-line-strong/80 bg-sunken p-0.5";
const segment =
  "grid cursor-pointer place-items-center rounded-md px-2.5 text-sm text-soft transition-colors has-[:checked]:bg-surface has-[:checked]:font-medium has-[:checked]:text-ink has-[:checked]:shadow-[0_1px_2px_rgb(13_27_30/0.12)] has-[:disabled]:cursor-not-allowed has-[:disabled]:text-faint has-[:focus-visible]:ring-2 has-[:focus-visible]:ring-accent";

/** UTC or the browser's own time zone, for reading a date and time, sent as `zone`. */
function ZoneChoice({
  zone,
  onChange,
}: {
  readonly zone: Zone;
  readonly onChange: (zone: Zone) => void;
}) {
  const options = [
    { value: "utc", label: "UTC" },
    { value: "local", label: "Local" },
  ] as const;
  return (
    <div aria-label="Time zone" className={cn(segments, "shrink-0")} role="radiogroup">
      {options.map((option) => (
        <label className={segment} key={option.value}>
          <input
            checked={zone === option.value}
            className="sr-only"
            name="shownZone"
            onChange={() => onChange(option.value)}
            type="radio"
            value={option.value}
          />
          {option.label}
        </label>
      ))}
    </div>
  );
}
