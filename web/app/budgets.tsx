import { useQuery } from "@tanstack/react-query";
import { Link, useLocation, useNavigate, useRouter, useSearch } from "@tanstack/react-router";
import { Result, Schema } from "effect";
import { type CSSProperties, type ReactNode, useEffect, useId, useState } from "react";
import {
  type AppDefinition,
  type BudgetDefinition,
  BudgetName,
  type BudgetState,
  type BudgetStatus,
  type EnvironmentId,
  MAX_SPLITS,
  type MeterDefinition,
  type MeterId,
  Quantity,
  SpendQuery,
  type SpendRow as ReportRow,
} from "../../src/model.ts";
import { allowsAlerts } from "../../src/alerts.ts";
import { priceAt } from "../../src/prices.ts";
import { BudgetAlerts, ChangeAlerts } from "../components/budget-alerts.tsx";
import { Confirm } from "../components/confirm.tsx";
import { FormDialog } from "../components/form-dialog.tsx";
import { LimitField, NewBudget, type PriceNow } from "../components/new-budget.tsx";
import { Gauge, LEVEL_TEXT, Spend } from "../components/spend.tsx";
import {
  Card,
  Chip,
  Code,
  Empty,
  ErrorMessage,
  Loading,
  PageHeader,
  sectionTitle,
} from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";
import { Dialog, DialogPopup, dialogTitle } from "../components/ui/dialog.tsx";
import { Field, Input } from "../components/ui/field.tsx";
import { useCloseHelp } from "../components/ui/help.tsx";
import { type MenuAction, RowMenu } from "../components/ui/menu.tsx";
import { useCan } from "../lib/access.ts";
import { run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { useFormChange } from "../lib/change.ts";
import { isBudgetName, namesTaken, readLimit } from "../lib/budget-form.ts";
import {
  aligned,
  type BudgetNode,
  byVendor,
  type MeterBudgets,
  meterAnchors,
  type SectionSpend,
  sectionMeters,
  sectionSpend,
  type VendorBudgets,
} from "../lib/budget-tree.ts";
import { cn } from "../lib/cn.ts";
import { decodeForm, Invalid, text } from "../lib/form.ts";
import { meterAnchor } from "../lib/meter-list.ts";
import { presetSpan } from "../lib/spend-report.ts";
import {
  boundary,
  cadence,
  cents,
  compact,
  crowded,
  labels,
  paceWords,
  price,
  quantity,
  resets,
  runsOut,
} from "../lib/format.ts";
import {
  budgetPace,
  type Concern,
  type ConcernKind,
  CONCERNS,
  concern,
  concerning,
  fullest,
  level,
  mayBeMore,
  percent,
} from "../lib/spend.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

export default function BudgetsPage() {
  const tenant = useTenant();
  const canDefine = useCan("define");
  const params = { tenant: tenant.id };
  const budgets = useQuery({
    queryKey: queryKeys.budgets(tenant.id),
    queryFn: () => run(client.tenant.budgets({ params })),
    // Services spend between visits, so each visit reads where budgets stand, however recently
    // another page read them.
    refetchOnMount: "always",
  });
  const meters = useQuery({
    queryKey: queryKeys.meters(tenant.id),
    queryFn: () => run(client.tenant.meters({ params })),
  });
  const prices = useQuery({
    queryKey: queryKeys.prices(tenant.id),
    queryFn: () => run(client.tenant.prices({ params })),
  });
  // The apps and environments a new budget can be for.
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params })),
  });
  const environments = useQuery({
    queryKey: queryKeys.environments(tenant.id),
    queryFn: () => run(client.tenant.environments({ params })),
  });
  // What each vendor's section spent this month, which its heading adds up. Whole local days, so
  // the query holds still until midnight. The list doesn't wait for it.
  const [now] = useState(() => Date.now());
  const month = presetSpan("month", now);
  const spendQuery = SpendQuery.make({
    boundaries: [month.from, month.to],
    filter: {},
    groupBy: [],
  });
  const spend = useQuery({
    queryKey: [...queryKeys.spend(tenant.id), spendQuery],
    queryFn: () => run(client.tenant.spend({ params, payload: spendQuery })),
    refetchOnMount: "always",
  });
  const [explained, setExplained] = useState(false);
  const panel = usePanel();
  // A link from another page, such as a meter's budgets from the Meters page, names a row that
  // is drawn only once the data arrives, after the router has looked for it.
  const hash = useTarget();
  const ready =
    budgets.isSuccess &&
    meters.isSuccess &&
    prices.isSuccess &&
    apps.isSuccess &&
    environments.isSuccess;
  useEffect(() => {
    if (ready && hash !== "") document.getElementById(hash)?.scrollIntoView();
  }, [ready, hash]);
  // As of when the prices arrived, so a price saved since shows once they refresh.
  const priceNow: PriceNow = (meter) =>
    priceAt(
      (prices.data ?? []).filter((each) => each.meter === meter),
      prices.dataUpdatedAt,
    );
  const taken = namesTaken(budgets.data ?? []);
  return (
    <>
      <PageHeader
        action={
          canDefine &&
          meters.data !== undefined &&
          apps.data !== undefined &&
          environments.data !== undefined ? (
            <NewBudget
              apps={apps.data}
              environments={environments.data}
              meters={meters.data}
              priceNow={priceNow}
              taken={taken}
            />
          ) : undefined
        }
        title="Budgets"
        help={
          <p>
            Spending caps over repeating windows. Every reservation must fit all matching budgets or
            it's denied and nothing is charged. Click a budget to inspect its scope, windows, and
            alerts. <ExplainBudgets onOpen={() => setExplained(true)} />
          </p>
        }
      />
      <HowBudgetsWork onOpenChange={setExplained} open={explained} />
      {budgets.isPending ||
      meters.isPending ||
      prices.isPending ||
      apps.isPending ||
      environments.isPending ? (
        <Loading />
      ) : budgets.isError ? (
        <ErrorMessage error={budgets.error} />
      ) : meters.isError ? (
        <ErrorMessage error={meters.error} />
      ) : prices.isError ? (
        <ErrorMessage error={prices.error} />
      ) : apps.isError ? (
        <ErrorMessage error={apps.error} />
      ) : environments.isError ? (
        <ErrorMessage error={environments.error} />
      ) : budgets.data.length === 0 ? (
        <Empty>
          No budgets yet.{" "}
          {canDefine ? "Create a meter first, then add a budget." : "Ask an admin to create one."}
        </Empty>
      ) : (
        <BudgetList
          canDefine={canDefine}
          apps={apps.data}
          at={budgets.dataUpdatedAt}
          budgets={budgets.data}
          environments={environments.data}
          meters={meters.data}
          panel={panel}
          priceNow={priceNow}
          spend={spend.data?.rows}
          taken={taken}
        />
      )}
    </>
  );
}

// Whether the entry in the browser's history was pushed by opening a budget's panel, so closing
// it goes back to the entry before, rather than adding one.
declare module "@tanstack/react-router" {
  interface HistoryState {
    budgetPanel?: boolean;
  }
}

/**
 * The budget whose panel is open, kept in the address (`router.tsx`), so a link opens the same
 * view. Opening a panel adds an entry to the browser's history, so Back closes it; moving to
 * another budget from within the panel replaces the entry, so Back closes the panel rather than
 * stepping through each. Each keeps where the page is scrolled to, and the `#budget-…` or
 * `#meter-…` link it was reached by, without scrolling to it again.
 */
function usePanel() {
  const search = useSearch({ from: "/_signed/_shell/budgets" });
  const navigate = useNavigate({ from: "/budgets" });
  const router = useRouter();
  const pushed = useLocation({ select: (location) => location.state.budgetPanel === true });
  const stay = { hash: true, resetScroll: false, hashScrollIntoView: false } as const;
  return {
    selected: search.budget ?? null,
    open: (budget: string) =>
      void navigate({
        search: (previous) => ({ ...previous, budget }),
        state: { budgetPanel: true },
        ...stay,
      }),
    move: (budget: string) =>
      void navigate({
        search: (previous) => ({ ...previous, budget }),
        replace: true,
        state: true,
        ...stay,
      }),
    close: () => {
      if (pushed) router.history.back();
      else
        void navigate({
          search: (previous) => ({ ...previous, budget: undefined }),
          replace: true,
          ...stay,
        });
    },
  };
}

type Panel = ReturnType<typeof usePanel>;

/**
 * The page's help's way into how budgets work, which closes the help as the dialog opens: the
 * help sits above dialogs, and the dialog lives outside it, so it outlasts the help closing.
 */
function ExplainBudgets({ onOpen }: { readonly onOpen: () => void }) {
  const closeHelp = useCloseHelp();
  return (
    <button
      className="cursor-pointer font-medium text-accent underline decoration-accent/40 underline-offset-[0.2em] hover:decoration-accent"
      onClick={() => {
        closeHelp();
        onOpen();
      }}
      type="button"
    >
      How budgets work
    </button>
  );
}

function HowBudgetsWork({
  open,
  onOpenChange,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  return (
    <Dialog.Root onOpenChange={onOpenChange} open={open}>
      <DialogPopup>
        <Dialog.Title className={dialogTitle}>How budgets work</Dialog.Title>
        <div className="mt-3 flex flex-col gap-3 text-soft">
          <p>
            Budgets cap spend over repeating windows — either in dollars across one or more meters,
            or in raw units on a single meter. Before making a paid API call, a service reserves its
            estimated cost. If the reservation exceeds any matching budget, it's denied and nothing
            is charged.
          </p>
          <p>
            Nested budgets narrow the scope of a parent budget — for example, capping a single app,
            environment, or label. Splitting a budget by a label key like <Chip>user</Chip> gives
            each value its own separate limit.
          </p>
          <p>
            Dollar budgets price each reservation using the meter's active price at that time, so
            one budget can cap an entire vendor across models. Unit budgets track raw units, so
            price changes don't shift the limit; when a price is set, dollar equivalents are shown
            alongside units.
          </p>
          <p>
            Gauges turn yellow at 80% used and amber at or over 100% (which can happen when a call
            settles above its estimate). Once a budget hits its limit, matching reservations are
            denied until the window resets. Striped bars project spend at the current pace: muted if
            it stays under the limit, amber with an end marker if it's on pace to run out early.
          </p>
        </div>
        <div className="mt-5 flex justify-end">
          <Dialog.Close render={<Button />}>Close</Dialog.Close>
        </div>
      </DialogPopup>
    </Dialog.Root>
  );
}

/**
 * Where a budget's row is on the page, for a link to it, such as an alert's mail's
 * (`budget_link` in `crates/domain/src/rules/alerts.rs`), which names it the same way.
 */
function anchor(budget: string): string {
  return `budget-${budget}`;
}

/** The row the address's fragment names, if any, which the page scrolls to and marks. */
function useTarget(): string {
  return useLocation({ select: (location) => location.hash });
}

interface Context {
  /** Whether the person may define budgets, change their limits, and freeze and archive them. */
  readonly canDefine: boolean;
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
  /** When "now" is, for how long each window has left. */
  readonly at: number;
  readonly meters: readonly MeterDefinition[];
  readonly priceNow: PriceNow;
  /** Every budget's id, archived ones too, which a duplicate's suggested id steers clear of. */
  readonly taken: ReadonlySet<string>;
}

/** A budget where the list draws it: the budget it sits within, how deep, and its vendor. */
interface Entry {
  readonly node: BudgetNode;
  readonly parent: BudgetState | undefined;
  readonly depth: number;
  /** The vendor whose meters it counts, or null for several vendors'. */
  readonly vendor: string | null;
  readonly group: MeterBudgets;
}

/** Every budget in the order the trees draw them, each with what it sits within. */
function entriesOf(vendors: readonly VendorBudgets[]): Entry[] {
  const entries: Entry[] = [];
  const visit = (
    node: BudgetNode,
    parent: BudgetState | undefined,
    depth: number,
    vendor: string | null,
    group: MeterBudgets,
  ) => {
    entries.push({ node, parent, depth, vendor, group });
    for (const child of node.children) visit(child, node.budget, depth + 1, vendor, group);
  };
  for (const { vendor, groups } of vendors) {
    for (const group of groups) {
      for (const root of group.roots) visit(root, undefined, 0, vendor, group);
    }
  }
  return entries;
}

type SpendRow = BudgetState["spend"][number];

/** A dot in the color of how much a concern concerns its reader. */
const DOT: Readonly<Record<ConcernKind, string>> = {
  over: "bg-fix",
  "runs-out": "bg-fix",
  // Hollow: refused like spend at its limit, but not by spend.
  frozen: "ring-[1.5px] ring-fix ring-inset",
  look: "bg-look",
};

/** Text in the color of how much a concern concerns its reader. */
const CONCERN_TEXT: Readonly<Record<ConcernKind, string>> = {
  over: "text-fix-text",
  "runs-out": "text-fix-text",
  frozen: "text-fix-text",
  look: "text-look-text",
};

function BudgetList({
  budgets,
  panel,
  spend,
  ...context
}: Context & {
  readonly budgets: readonly BudgetState[];
  readonly panel: Panel;
  /** This month's spend, a row for each meter, once it arrives. */
  readonly spend: readonly ReportRow[] | undefined;
}) {
  const { selected } = panel;
  // Archived budgets count nothing, so they stand apart from the list, folded, unless a link
  // names one of them.
  const target = useTarget();
  const [showArchived, setShowArchived] = useState(() =>
    budgets.some(
      (budget) =>
        budget.status === "archived" &&
        (anchor(budget.definition.id) === target || budget.definition.id === selected),
    ),
  );
  const inEffect = budgets.filter((budget) => budget.status !== "archived");
  const vendors = byVendor(context.meters, inEffect);
  const anchors = meterAnchors(vendors);
  const entries = entriesOf(vendors);
  const archived = entriesOf(
    byVendor(
      context.meters,
      budgets.filter((budget) => budget.status === "archived"),
    ),
  );
  const spent = spend === undefined ? undefined : sectionSpend(vendors, context.meters, spend);
  const expanded = useExpanded(vendors, entries, anchors, target, selected);
  const flagged = concerning(inEffect, context.at).map((each) => ({
    ...each,
    vendor: entries.find((entry) => entry.node.budget === each.budget)?.vendor ?? null,
  }));
  const open = [...entries, ...archived].find(
    (entry) => entry.node.budget.definition.id === selected,
  );
  const rows = (list: readonly Entry[], flat: boolean) => (
    <ul>
      {list.map((entry) => (
        <li key={entry.node.budget.definition.id}>
          {flat
            ? null
            : // Where a link to each of these meters' budgets lands, from the Meters page.
              entry.depth === 0 && entry.group.roots[0] === entry.node
              ? (anchors.get(entry.group) ?? []).map((id) => (
                  <span
                    className="block scroll-mt-20 md:scroll-mt-6"
                    id={meterAnchor(id)}
                    key={id}
                  />
                ))
              : null}
          <BudgetRow {...context} entry={entry} flat={flat} onOpen={panel.open} />
        </li>
      ))}
    </ul>
  );
  return (
    <>
      {flagged.length === 0 ? null : (
        <NeedsAttention at={context.at} flagged={flagged} onOpen={panel.open} />
      )}
      <Card className="spend-rows">
        <ListHeader inset />
        {[...Map.groupBy(entries, (entry) => entry.vendor)].map(([vendor, list]) => {
          const section = vendors.find((each) => each.vendor === vendor);
          return (
            <VendorSection
              concerns={list.flatMap((entry) => {
                const item = concern(entry.node.budget, context.at);
                return item === null ? [] : [item.kind];
              })}
              expanded={expanded.has(vendor)}
              key={vendor ?? ""}
              meters={section === undefined ? [] : sectionMeters(section, context.meters)}
              onToggle={() => expanded.toggle(vendor)}
              spend={spent?.get(vendor)}
              total={list.length}
              vendor={vendor}
            >
              {rows(list, false)}
            </VendorSection>
          );
        })}
      </Card>
      {archived.length === 0 ? null : (
        <section aria-label="Archived budgets" className="mt-8">
          <button
            aria-expanded={showArchived}
            className="flex cursor-pointer items-center gap-1.5 text-[13px] text-soft hover:text-ink"
            onClick={() => setShowArchived(!showArchived)}
            type="button"
          >
            <svg
              aria-hidden
              className={cn("transition-transform", showArchived && "rotate-90")}
              fill="none"
              height="10"
              stroke="currentColor"
              strokeWidth="1.6"
              viewBox="0 0 10 10"
              width="10"
            >
              <path d="M3.5 2 6.5 5 3.5 8" />
            </svg>
            {archived.length === 1
              ? "1 archived budget"
              : `${quantity(archived.length)} archived budgets`}
          </button>
          {showArchived ? (
            <Card className="spend-rows mt-2.5">
              <ListHeader />
              {rows(archived, true)}
            </Card>
          ) : null}
        </section>
      )}
      <BudgetPanel {...context} entry={open} onClose={panel.close} onSelect={panel.move} />
    </>
  );
}

/**
 * Which vendors' sections are open. Each starts folded, so the page opens on one line for each
 * vendor, unless it is the only one. A section opens to show the budget or meter a link names,
 * the budget whose panel is open, and a budget new to the page, such as one just defined,
 * duplicated, or restored.
 */
function useExpanded(
  vendors: readonly VendorBudgets[],
  entries: readonly Entry[],
  anchors: ReadonlyMap<MeterBudgets, readonly string[]>,
  target: string,
  selected: string | null,
) {
  const ofBudget = (id: string): (string | null)[] =>
    entries.filter((entry) => entry.node.budget.definition.id === id).map((entry) => entry.vendor);
  // The section of the row a link's fragment names: a budget's, or where a meter's budgets start.
  const ofRow = (row: string): (string | null)[] => {
    const budget = entries.find((entry) => anchor(entry.node.budget.definition.id) === row);
    if (budget !== undefined) return [budget.vendor];
    return vendors
      .filter(({ groups }) =>
        groups.some((group) => (anchors.get(group) ?? []).some((id) => meterAnchor(id) === row)),
      )
      .map((section) => section.vendor);
  };
  const ids = entries.map((entry) => entry.node.budget.definition.id);
  const [open, setOpen] = useState<ReadonlySet<string | null>>(
    () =>
      new Set([
        ...(vendors.length === 1 ? vendors.map((each) => each.vendor) : []),
        ...ofRow(target),
        ...(selected === null ? [] : ofBudget(selected)),
      ]),
  );
  // Adjusted as the page draws, rather than after, so the page's scroll to a link's row finds it.
  // The budgets in effect as last drawn, so one archived, then restored, is new again.
  const [seen, setSeen] = useState({ target, ids: new Set(ids) });
  const added = ids.filter((id) => !seen.ids.has(id));
  if (target !== seen.target || added.length > 0 || ids.length !== seen.ids.size) {
    setSeen({ target, ids: new Set(ids) });
    const reveal = [...(target === seen.target ? [] : ofRow(target)), ...added.flatMap(ofBudget)];
    if (reveal.some((vendor) => !open.has(vendor))) setOpen(new Set([...open, ...reveal]));
  }
  return {
    has: (vendor: string | null) => open.has(vendor),
    toggle: (vendor: string | null) => {
      const next = new Set(open);
      if (!next.delete(vendor)) next.add(vendor);
      setOpen(next);
    },
  };
}

/** The concerning budgets the page lists before it folds the rest. */
const NEEDS_SHOWN = 6;

/**
 * Why a budget is concerning, in a few words: at or past its limit and when that lifts, when its
 * pace reaches its limit, frozen, or how much of its limit it has spent and when it resets. For a
 * budget that splits, which value, and how many others share its concern, or at least how many.
 */
function reason(budget: BudgetState, item: Concern, at: number): string {
  const { definition, window } = budget;
  const reset = window === null ? null : resets(window, at);
  const split =
    "row" in item && definition.splitBy.length > 0
      ? `${Object.values(item.row.split).join(", ")}${
          item.splits > 1
            ? ` and ${quantity(item.splits - 1)}${mayBeMore(budget, item.splits) ? "+" : ""} more`
            : ""
        }: `
      : "";
  switch (item.kind) {
    case "over":
      return `${split}${item.row.quantity > definition.limit ? "Over" : "At"} limit${
        reset === null ? "" : `, ${reset}`
      }`;
    case "runs-out":
      return `${split}On pace to hit limit ${runsOut(item.at, at)}`;
    case "frozen":
      return "Frozen — denying all requests";
    case "look":
      return `${split}${percent(item.row.quantity, definition.limit) ?? 0}% used${
        reset === null ? "" : `, ${reset}`
      }`;
  }
}

/**
 * The budgets to fix or worth a look, the most urgent first (`concerning`), each with why and
 * where its spend stands, each opening its panel, at the top of the page. Nothing shows while
 * every budget is fine.
 */
function NeedsAttention({
  flagged,
  at,
  onOpen,
}: {
  readonly flagged: readonly {
    readonly budget: BudgetState;
    readonly concern: Concern;
    readonly vendor: string | null;
  }[];
  readonly at: number;
  readonly onOpen: (budget: string) => void;
}) {
  const [all, setAll] = useState(false);
  const shown = all ? flagged : flagged.slice(0, NEEDS_SHOWN);
  const rest = flagged.length - NEEDS_SHOWN;
  return (
    <section aria-label="Needs attention" className="mb-6">
      <Card>
        <h2 className="bg-sunken px-4 py-2 text-xs font-medium text-faint">Needs attention</h2>
        <ul>
          {shown.map(({ budget, concern: item, vendor }) => {
            const { id, limit, name } = budget.definition;
            const spent = "row" in item ? item.row.quantity : (fullest(budget)?.quantity ?? 0);
            const share = percent(spent, limit);
            const ahead = budgetPace(budget, spent, at);
            return (
              <li className="border-t border-line" key={id}>
                <button
                  className="grid w-full cursor-pointer grid-cols-[0.5rem_minmax(0,1fr)_minmax(0,1.1fr)_minmax(4rem,8rem)_3rem] items-center gap-3 px-4 py-2.5 text-left transition-colors hover:bg-sunken/70"
                  onClick={() => onOpen(id)}
                  type="button"
                >
                  <span aria-hidden className={cn("size-2 rounded-full", DOT[item.kind])} />
                  <span className="min-w-0 truncate text-sm">
                    <span className="font-medium">{name}</span>
                    <span className="text-[13px] text-soft"> · {vendor ?? "Across vendors"}</span>
                  </span>
                  <span className={cn("min-w-0 truncate text-[13px]", CONCERN_TEXT[item.kind])}>
                    {reason(budget, item, at)}
                  </span>
                  {item.kind === "frozen" ? (
                    <span />
                  ) : (
                    <Gauge limit={limit} now={at} pace={ahead} slim spent={spent} />
                  )}
                  <span
                    className={cn(
                      "text-right text-sm tabular-nums",
                      item.kind === "frozen" ? "text-soft" : CONCERN_TEXT[item.kind],
                    )}
                  >
                    {share === null ? null : `${share}%`}
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
        {rest > 0 ? (
          <p className="border-t border-line px-4 py-2 text-[13px]">
            <button
              className="cursor-pointer text-soft underline decoration-faint underline-offset-[0.2em] hover:text-ink"
              onClick={() => setAll(!all)}
              type="button"
            >
              {all ? "Show fewer" : `Show ${quantity(rest)} more`}
            </button>
          </p>
        ) : null}
      </Card>
    </section>
  );
}

/** What a vendor's heading counts of its budgets' concerns, each kind once there are any. */
const SECTION_CONCERNS: Readonly<Record<ConcernKind, (count: number) => string>> = {
  over: (count) => `${quantity(count)} at or over limit`,
  "runs-out": (count) => `${quantity(count)} on pace to hit limit`,
  frozen: (count) => `${quantity(count)} frozen`,
  look: (count) => `${quantity(count)} over 80%`,
};

/**
 * A vendor's budgets, under a row of the list with its name: how many there are, how many of them
 * are concerning and why, and what the organization spent with it this month, with a way to that
 * spend on the Spend page, by meter for a vendor, and by vendor for budgets across several. Its
 * heading opens and folds its budgets.
 */
function VendorSection({
  vendor,
  meters,
  total,
  concerns,
  spend,
  expanded,
  onToggle,
  children,
}: {
  readonly vendor: string | null;
  /** The meters whose spend it adds up (`sectionMeters`). */
  readonly meters: readonly MeterId[];
  /** How many budgets it has. */
  readonly total: number;
  /** The concern of each of its budgets that has one. */
  readonly concerns: readonly ConcernKind[];
  /** What it spent this month, once that arrives. */
  readonly spend: SectionSpend | undefined;
  /** Whether its budgets show. */
  readonly expanded: boolean;
  readonly onToggle: () => void;
  readonly children: ReactNode;
}) {
  // Vendor names may hold spaces, so the ids are React's rather than the name.
  const heading = useId();
  const body = useId();
  const name = vendor ?? "Across vendors";
  const counted = CONCERNS.flatMap((kind) => {
    const count = concerns.filter((each) => each === kind).length;
    return count === 0 ? [] : [{ kind, count }];
  });
  // Each part ends in the dot before the next, so a wrapped line never starts with one.
  const dot = (last: boolean) =>
    last ? null : (
      <span aria-hidden className="text-faint">
        ·
      </span>
    );
  return (
    <section aria-labelledby={heading} className="border-t border-line">
      <div
        className={cn(
          "relative flex items-center gap-3 px-4 py-3 transition-colors hover:bg-sunken",
          // Open, it heads its budgets' rows, set apart from them.
          expanded && "bg-sunken/60",
        )}
      >
        <svg
          aria-hidden
          className={cn("shrink-0 text-soft transition-transform", expanded && "rotate-90")}
          fill="none"
          height="12"
          stroke="currentColor"
          strokeWidth="1.6"
          viewBox="0 0 10 10"
          width="12"
        >
          <path d="M3.5 2 6.5 5 3.5 8" />
        </svg>
        <div className="min-w-0 flex-1">
          <h2 className={cn(sectionTitle, "truncate")} id={heading}>
            <button
              aria-controls={body}
              aria-expanded={expanded}
              className="cursor-pointer text-left outline-none after:absolute after:inset-0 after:content-[''] focus-visible:after:ring-2 focus-visible:after:ring-accent focus-visible:after:ring-inset"
              onClick={onToggle}
              type="button"
            >
              {name}
            </button>
          </h2>
          <p className="mt-0.5 flex flex-wrap items-center gap-x-1.5 text-[13px] text-soft">
            <span className="flex items-center gap-1.5 whitespace-nowrap">
              <span>{total === 1 ? "1 budget" : `${quantity(total)} budgets`}</span>
              {dot(counted.length === 0)}
            </span>
            {counted.map(({ kind, count }, index) => (
              <span className="flex items-center gap-1.5 whitespace-nowrap" key={kind}>
                <span aria-hidden className={cn("size-2 rounded-full", DOT[kind])} />
                <span className={CONCERN_TEXT[kind]}>{SECTION_CONCERNS[kind](count)}</span>
                {dot(index === counted.length - 1)}
              </span>
            ))}
          </p>
        </div>
        <div className="shrink-0 text-right">
          {spend === undefined ? null : (
            <p className="text-sm whitespace-nowrap">
              <span className="font-semibold tabular-nums">{cents(spend.microdollars)}</span>
              <span className="text-soft"> this month</span>
              {spend.unpriced ? (
                <span className="block text-xs text-faint">plus unpriced usage</span>
              ) : null}
            </p>
          )}
          <Link
            className="relative z-10 text-xs text-soft no-underline hover:text-ink"
            search={
              vendor === null
                ? {
                    // A filter names at most 100 meters; past that, everyone's spend.
                    ...(meters.length > 100 ? {} : { filter: { meters: [...meters] } }),
                    group: "vendor",
                    range: "month",
                  }
                : { filter: { vendors: [vendor] }, group: "meter", range: "month" }
            }
            to="/spend"
          >
            See spend →
          </Link>
        </div>
      </div>
      {expanded ? (
        <div className="border-t border-line [&_:is(.spend-row,.split-more)]:pl-10" id={body}>
          {children}
        </div>
      ) : null}
    </section>
  );
}

/**
 * The columns' names, over a list wide enough to draw them as columns, drawn in to the vendors'
 * names where the list is under them.
 */
function ListHeader({ inset = false }: { readonly inset?: boolean }) {
  return (
    <div
      aria-hidden
      className={cn(
        "spend-row spend-header bg-sunken px-4 py-2 text-xs font-medium text-faint",
        inset && "pl-10",
      )}
    >
      <span className="[grid-area:name]">Budget</span>
      <span className="[grid-area:gauge]">This window</span>
      <span className="text-right [grid-area:percent]">Used</span>
      <span className="text-right [grid-area:amount]">Spent</span>
    </div>
  );
}

/**
 * A name drawn in from the row's edge by its depth in the tree. Only the name moves: the gauges
 * stay in one column, so a budget's reads against the ones above and below it.
 */
function indent(depth: number): CSSProperties {
  return { marginLeft: `${depth * 1.375}rem` };
}

const nested = "border-l-2 border-line pl-3";

/**
 * What a budget counts, in a few words: beyond the budget it sits within, where the list draws it
 * there, or all of it.
 */
function scope(
  definition: BudgetDefinition,
  parent: BudgetDefinition | undefined,
  group: MeterBudgets,
): string[] {
  const parts: string[] = [];
  if (parent === undefined) {
    const [meter] = group.meters;
    parts.push(
      group.meters.length === 1 && meter !== undefined
        ? meter.id
        : `${quantity(group.meters.length)} meters`,
    );
  }
  if (definition.app !== null && definition.app !== parent?.app)
    parts.push(`${definition.app} app`);
  if (definition.environment !== null && definition.environment !== parent?.environment) {
    parts.push(`in ${definition.environment}`);
  }
  const above = parent === undefined ? [] : labels(parent.labels);
  for (const label of labels(definition.labels)) if (!above.includes(label)) parts.push(label);
  for (const key of definition.splitBy) {
    if (!parent?.splitBy.includes(key)) parts.push(`per ${key}`);
  }
  return parts;
}

function BudgetRow({
  entry,
  flat,
  onOpen,
  ...context
}: Context & {
  readonly entry: Entry;
  /** Drawn apart from the budget it sits within, which it names instead. */
  readonly flat: boolean;
  readonly onOpen: (budget: string) => void;
}) {
  const { node, group } = entry;
  const parent = flat ? undefined : entry.parent;
  const depth = flat ? 0 : entry.depth;
  const { budget } = node;
  const { definition, window } = budget;
  const heading = useId();
  const [expanded, setExpanded] = useState(false);
  const actions = useBudgetActions(budget, context);
  // Its windows go without saying where they are the budget above's.
  const sameWindows = parent !== undefined && aligned(parent, budget);
  const reset = window === null ? null : resets(window, context.at);
  const parts = [
    ...scope(definition, parent?.definition, group),
    ...(flat && entry.parent !== undefined ? [`within ${entry.parent.definition.name}`] : []),
    ...(sameWindows ? [] : [cadence(definition.window) + (reset === null ? "" : `, ${reset}`)]),
  ];
  const split = definition.splitBy.length > 0;
  const targeted = useTarget() === anchor(definition.id);
  const item = concern(budget, context.at);
  // Its line: what it counts and its windows, then when its pace reaches its limit, which only
  // its stripes otherwise show, and what crowds it, yellow since it's worth a look.
  const notes: { readonly key: string; readonly note: string; readonly tone?: string }[] = [
    ...parts.map((part) => ({ key: part, note: part })),
    ...(item?.kind === "runs-out"
      ? [{ key: "pace", note: reason(budget, item, context.at), tone: CONCERN_TEXT[item.kind] }]
      : []),
    ...(node.crowding.length === 0
      ? []
      : [{ key: "crowding", note: "sub-budgets exceed cap", tone: "text-look-text" }]),
  ];
  return (
    <article
      aria-current={targeted ? "location" : undefined}
      aria-labelledby={heading}
      className={cn(
        "relative scroll-mt-20 md:scroll-mt-6 border-line transition-colors not-first:border-t hover:bg-sunken/70 [li:not(:first-child)>&]:border-t",
        // The budget a link named, such as an alert's mail's, marked as chosen.
        targeted &&
          "bg-panel before:absolute before:inset-y-0 before:left-0 before:w-0.5 before:bg-accent hover:bg-panel",
        // What an archived budget holds no longer limits anything, so its numbers recede.
        budget.status === "archived" && "[&_.spend-row>:not(:first-child)]:opacity-50",
      )}
      id={anchor(definition.id)}
    >
      <div className="spend-row px-4 py-3">
        <div className={cn("min-w-0 [grid-area:name]", depth > 0 && nested)} style={indent(depth)}>
          <div className="flex min-w-0 items-center gap-2">
            <h3 className="truncate text-sm font-medium" id={heading}>
              <button
                className="cursor-pointer text-left outline-none after:absolute after:inset-0 after:content-[''] focus-visible:after:rounded-lg focus-visible:after:ring-2 focus-visible:after:ring-accent"
                onClick={() => onOpen(definition.id)}
                type="button"
              >
                {definition.name}
              </button>
            </h3>
            <StatusBadge status={budget.status} />
          </div>
          <p className="mt-0.5 flex flex-wrap items-center gap-x-1.5 text-[13px] text-soft">
            {/* Each part ends in the dot before the next, so a wrapped line never starts with one. */}
            {notes.map(({ key, note, tone }, index) => (
              <span className={cn("whitespace-nowrap", tone)} key={key}>
                {note}
                {index === notes.length - 1 ? null : (
                  <span aria-hidden className="ml-1.5 text-faint">
                    ·
                  </span>
                )}
              </span>
            ))}
          </p>
        </div>
        {split ? (
          <SplitStanding
            at={context.at}
            budget={budget}
            expanded={expanded}
            onToggle={() => setExpanded(!expanded)}
          />
        ) : (
          <Standing at={context.at} budget={budget} />
        )}
        {context.canDefine ? (
          <div className="relative z-10 [grid-area:menu]">
            <RowMenu actions={actions.menu} label={`Actions for ${definition.name}`} />
          </div>
        ) : null}
      </div>
      {split && expanded ? (
        <div className="relative z-10 pb-2">
          <Splits at={context.at} budget={budget} depth={depth + 1} />
        </div>
      ) : null}
      {actions.dialogs}
    </article>
  );
}

/**
 * The actions on a budget, for its row's menu or its panel, and the dialogs they open. Duplicate
 * as new opens New budget at its form, filled from the budget's definition, archived or not.
 */
function useBudgetActions(budget: BudgetState, context: Context) {
  const [dialog, setDialog] = useState<
    "limit" | "alerts" | "rename" | "duplicate" | BudgetStatus | null
  >(null);
  const close = () => setDialog(null);
  const duplicate: MenuAction = {
    label: "Duplicate",
    onSelect: () => setDialog("duplicate"),
  };
  const rename: MenuAction = { label: "Rename", onSelect: () => setDialog("rename") };
  const menu: MenuAction[] =
    budget.status === "archived"
      ? [{ label: "Restore budget", onSelect: () => setDialog("active") }, rename, duplicate]
      : [
          { label: "Change limit", onSelect: () => setDialog("limit") },
          // A budget whose windows are shorter than a day can't have alerts; its panel says why.
          ...(allowsAlerts(budget.definition.window.length)
            ? [{ label: "Change alerts", onSelect: () => setDialog("alerts") }]
            : []),
          rename,
          duplicate,
          budget.status === "frozen"
            ? { label: "Unfreeze budget", onSelect: () => setDialog("active") }
            : { label: "Freeze budget", onSelect: () => setDialog("frozen") },
          { label: "Archive budget", onSelect: () => setDialog("archived"), destructive: true },
        ];
  const dialogs =
    dialog === null ? null : dialog === "limit" ? (
      <ChangeLimit budget={budget} onClose={close} />
    ) : dialog === "alerts" ? (
      <ChangeAlerts budget={budget} onClose={close} />
    ) : dialog === "rename" ? (
      <Rename budget={budget} onClose={close} />
    ) : dialog === "duplicate" ? (
      <NewBudget
        apps={context.apps}
        environments={context.environments}
        from={budget}
        initialSetup="manual"
        meters={context.meters}
        onOpenChange={(open) => {
          if (!open) close();
        }}
        open
        priceNow={context.priceNow}
        taken={context.taken}
      />
    ) : (
      <ChangeStatus budget={budget} onClose={close} to={dialog} />
    );
  return { menu, dialogs };
}

/**
 * What a row of the budget's spend cost, and its limit would at today's price. Dollars show once
 * the meter has a price now, or had one for some of this window's spend, and always for a budget
 * in micro-dollars.
 */
function costOf(budget: BudgetState): (row: SpendRow | undefined) => {
  readonly spent: number;
  readonly limit: number | null;
} | null {
  const priced =
    budget.definition.unit === "microdollars" ||
    budget.limitMicrodollars !== null ||
    budget.total.unpriced < budget.total.quantity;
  return (row) =>
    priced ? { spent: row?.microdollars ?? 0, limit: budget.limitMicrodollars } : null;
}

/** Where a budget without splits stands, in its row: its spend against its limit, and its pace. */
function Standing({ budget, at }: { readonly budget: BudgetState; readonly at: number }) {
  const { limit, unit } = budget.definition;
  const [row] = budget.spend;
  const spent = row?.quantity ?? 0;
  return (
    <Spend
      cost={costOf(budget)(row)}
      inDollars={unit === "microdollars"}
      limit={limit}
      now={at}
      pace={budgetPace(budget, spent, at)}
      spent={spent}
    />
  );
}

/** The limit each value of a split has, in the budget's own terms. */
function limitEach(budget: BudgetState): string {
  const { limit, unit } = budget.definition;
  if (unit === "microdollars") return cents(limit);
  return budget.limitMicrodollars === null ? compact(limit) : cents(budget.limitMicrodollars);
}

/**
 * Where a budget that splits stands, in its row: the fullest value's gauge, pace, and share, the
 * limit each value has, and how many values there are, and how many of them are concerning, which
 * open into each one's row.
 */
function SplitStanding({
  budget,
  at,
  expanded,
  onToggle,
}: {
  readonly budget: BudgetState;
  readonly at: number;
  readonly expanded: boolean;
  readonly onToggle: () => void;
}) {
  const { limit, splitBy } = budget.definition;
  const top = fullest(budget);
  const spent = top?.quantity ?? 0;
  const ahead = budgetPace(budget, spent, at);
  const flagged = budget.spend.filter(
    (row) => level(row.quantity, limit, budgetPace(budget, row.quantity, at)) !== "fine",
  ).length;
  const share = top === undefined ? null : percent(spent, limit);
  const values = budget.splits;
  const key = splitBy.join(", ");
  return (
    <>
      <Gauge className="[grid-area:gauge]" limit={limit} now={at} pace={ahead} spent={spent} />
      <div
        className={cn(
          "text-right tabular-nums [grid-area:percent]",
          LEVEL_TEXT[level(spent, limit, ahead)],
        )}
      >
        {share === null ? null : `${share}%`}
      </div>
      <div className="text-right whitespace-nowrap [grid-area:amount]">
        <span className="font-semibold tabular-nums">{limitEach(budget)}</span>
        <span className="text-soft"> each</span>
        {values === 0 ? (
          <span className="block text-xs text-faint">No spend yet</span>
        ) : (
          <button
            aria-expanded={expanded}
            className="relative z-10 ml-auto flex cursor-pointer items-center gap-1 text-xs text-soft underline decoration-faint underline-offset-[0.2em] hover:text-ink"
            onClick={onToggle}
            type="button"
          >
            {values === 1 ? `1 ${key}` : `${quantity(values)} ${key}s`}
            {flagged === 0
              ? null
              : `, ${quantity(flagged)}${mayBeMore(budget, flagged) ? "+" : ""} flagged`}
            <svg
              aria-hidden
              className={cn("transition-transform", expanded && "rotate-180")}
              fill="none"
              height="10"
              stroke="currentColor"
              strokeWidth="1.6"
              viewBox="0 0 10 10"
              width="10"
            >
              <path d="M2 3.5 5 6.5 8 3.5" />
            </svg>
          </button>
        )}
      </div>
    </>
  );
}

/** The splits shown before the rest are summed up. */
const SPLITS_SHOWN = 8;

/**
 * Each value's spend against the limit, for a budget that splits: the most spent first. The list of
 * budgets may hold only the top values of one that has many. Showing them all then reads the budget
 * alone, whose answer holds the most one can (`MAX_SPLITS`), and says how many there are past it.
 * That answer is of one window, and is used only while the list leaves values out, since a query
 * keeps its last answer while it is turned off.
 */
function Splits({
  budget,
  depth,
  at,
}: {
  readonly budget: BudgetState;
  readonly depth: number;
  readonly at: number;
}) {
  const tenant = useTenant();
  const [all, setAll] = useState(false);
  const { id, limit } = budget.definition;
  const partial = all && budget.spend.length < Math.min(budget.splits, MAX_SPLITS);
  const alone = useQuery({
    enabled: partial,
    queryKey: [...queryKeys.budgets(tenant.id), id, budget.window?.start],
    queryFn: () => run(client.tenant.budget({ params: { tenant: tenant.id, id } })),
    refetchOnMount: "always",
  });
  const state = (partial ? alone.data : undefined) ?? budget;
  const cost = costOf(state);
  const splits = state.spend.toSorted((a, b) => b.quantity - a.quantity);
  const left = state.splits - splits.length;
  // A list of many budgets that split may hold fewer of each than are shown at first.
  const top = Math.min(SPLITS_SHOWN, budget.spend.length);
  return (
    <>
      <ul>
        {(all ? splits : splits.slice(0, top)).map((row) => {
          const name = Object.values(row.split).join(", ");
          return (
            <li className="spend-row split-row px-4 py-1" key={name}>
              <div
                className={cn("min-w-0 truncate text-[13px] text-soft [grid-area:name]", nested)}
                style={indent(depth)}
                title={labels(row.split).join(", ")}
              >
                {name}
              </div>
              <Spend
                cost={cost(row)}
                inDollars={budget.definition.unit === "microdollars"}
                limit={limit}
                now={at}
                pace={budgetPace(budget, row.quantity, at)}
                slim
                spent={row.quantity}
              />
            </li>
          );
        })}
      </ul>
      {budget.splits <= top ? null : (
        <div className="split-more px-4 py-1 text-[13px] text-soft">
          <div className={nested} style={indent(depth)}>
            {!all ? null : partial && alone.isFetching ? (
              <p>Loading…</p>
            ) : partial && alone.isError ? (
              <ErrorMessage error={alone.error} />
            ) : left > 0 ? (
              <p>
                {quantity(left)} more with less spend {left === 1 ? "isn't" : "aren't"} shown.
              </p>
            ) : null}
            <button
              className="cursor-pointer text-ink underline decoration-faint underline-offset-[0.2em]"
              onClick={() => setAll(!all)}
              type="button"
            >
              {all
                ? `Show the top ${top}`
                : budget.splits > MAX_SPLITS
                  ? `Show the top ${quantity(MAX_SPLITS)} of ${quantity(budget.splits)}`
                  : `Show all ${quantity(budget.splits)}`}
            </button>
          </div>
        </div>
      )}
    </>
  );
}

/** How much of the window's spend the dollars leave out, where the meter had no price then. */
function Unpriced({ budget }: { readonly budget: BudgetState }) {
  const { unpriced } = budget.total;
  if (costOf(budget)(undefined) === null || unpriced === 0) return null;
  return (
    <p className="rounded-lg bg-sunken px-3 py-2 text-[13px] text-soft">
      {quantity(unpriced)} units in this window were reserved without a price and aren't included in
      the dollar total.
    </p>
  );
}

/**
 * Everything about one budget, in a panel from the page's edge: where it stands, its windows, what
 * it counts, the budgets around it, and its actions. Picking another budget in it moves the panel
 * to that one.
 */
function BudgetPanel({
  entry,
  onClose,
  onSelect,
  ...context
}: Context & {
  readonly entry: Entry | undefined;
  readonly onClose: () => void;
  readonly onSelect: (budget: string) => void;
}) {
  return (
    <Dialog.Root
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      open={entry !== undefined}
    >
      <Dialog.Portal>
        <Dialog.Backdrop className="fixed inset-0 z-30 bg-[#0b1417]/25 transition-opacity data-[ending-style]:opacity-0 data-[starting-style]:opacity-0" />
        <Dialog.Popup className="fixed inset-y-0 right-0 z-30 flex w-[min(30rem,100%)] flex-col overflow-y-auto border-l border-line bg-surface text-ink shadow-[0_0_64px_-24px_rgb(11_20_23/0.45)] transition-transform duration-200 outline-none data-[ending-style]:translate-x-full data-[starting-style]:translate-x-full">
          {entry === undefined ? null : (
            <PanelBody {...context} entry={entry} onSelect={onSelect} />
          )}
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

const fact = "grid grid-cols-[7rem_minmax(0,1fr)] gap-3 border-t border-line py-2.5 text-[13px]";
const factName = "text-soft";

function PanelBody({
  entry,
  onSelect,
  ...context
}: Context & {
  readonly entry: Entry;
  readonly onSelect: (budget: string) => void;
}) {
  const { node, parent } = entry;
  const { budget } = node;
  const { definition, window } = budget;
  const actions = useBudgetActions(budget, context);
  const split = definition.splitBy.length > 0;
  const [row] = budget.spend;
  const cost = costOf(budget);
  const [meter] = definition.meters;
  const current =
    definition.unit === "units" && meter !== undefined ? context.priceNow(meter) : null;
  const reset = window === null ? null : resets(window, context.at);
  const children = node.children.map((child) => child.budget.definition);
  const link = (other: BudgetDefinition) => (
    <button
      className="cursor-pointer text-left font-medium text-ink underline decoration-faint underline-offset-[0.2em] hover:decoration-ink"
      key={other.id}
      onClick={() => onSelect(other.id)}
      type="button"
    >
      {other.name}
    </button>
  );
  const top = fullest(budget);
  const item = concern(budget, context.at);
  const spent = row?.quantity ?? 0;
  const ahead = budgetPace(budget, spent, context.at);
  return (
    <>
      <div className="sticky top-0 z-10 flex items-start justify-between gap-3 border-b border-line bg-surface/95 px-6 pt-5 pb-4 backdrop-blur">
        <div className="min-w-0">
          <Dialog.Title className="truncate font-display text-xl font-semibold tracking-[-0.02em]">
            {definition.name}
          </Dialog.Title>
          {budget.status !== "active" || item !== null || entry.vendor !== null ? (
            <p className="mt-1 flex items-center gap-1.5 text-xs text-soft">
              {budget.status !== "active" ? (
                <StatusBadge status={budget.status} />
              ) : item !== null ? (
                <>
                  <span
                    aria-hidden
                    className={cn("size-2 shrink-0 rounded-full", DOT[item.kind])}
                  />
                  <span className={CONCERN_TEXT[item.kind]}>
                    {reason(budget, item, context.at)}
                  </span>
                </>
              ) : null}
              {entry.vendor === null
                ? null
                : budget.status !== "active" || item !== null
                  ? ` · ${entry.vendor}`
                  : entry.vendor}
            </p>
          ) : null}
        </div>
        <Dialog.Close
          aria-label="Close"
          className="-mr-2 grid size-8 shrink-0 cursor-pointer place-items-center rounded-full text-soft hover:bg-panel hover:text-ink"
        >
          <svg
            aria-hidden
            fill="none"
            height="14"
            stroke="currentColor"
            strokeWidth="1.6"
            viewBox="0 0 14 14"
            width="14"
          >
            <path d="M3 3l8 8M11 3l-8 8" />
          </svg>
        </Dialog.Close>
      </div>
      <div className="flex flex-col gap-6 px-6 py-5">
        <section aria-label="This window">
          {split ? (
            <>
              <p className="font-display text-[1.75rem] leading-tight font-semibold tracking-[-0.03em] tabular-nums">
                {limitEach(budget)}
                <span className="ml-1.5 font-sans text-sm font-normal tracking-normal text-soft">
                  per {definition.splitBy.join(", ")}
                  {top === undefined
                    ? ""
                    : ` · highest at ${percent(top.quantity, definition.limit) ?? 0}%`}
                </span>
              </p>
              {budget.spend.length === 0 ? (
                <p className="mt-2 text-[13px] text-soft">No spend in this window yet.</p>
              ) : (
                <div className="spend-rows -mx-4 mt-3">
                  <Splits at={context.at} budget={budget} depth={0} />
                </div>
              )}
            </>
          ) : (
            <>
              <p className="font-display text-[1.75rem] leading-tight font-semibold tracking-[-0.03em] tabular-nums">
                {definition.unit === "microdollars"
                  ? cents(row?.quantity ?? 0)
                  : cost(row) === null
                    ? compact(row?.quantity ?? 0)
                    : cents(cost(row)?.spent ?? 0)}
                <span className="ml-1.5 font-sans text-sm font-normal tracking-normal text-soft">
                  of{" "}
                  {definition.unit === "microdollars"
                    ? cents(definition.limit)
                    : budget.limitMicrodollars === null
                      ? compact(definition.limit)
                      : cents(budget.limitMicrodollars)}
                  {(() => {
                    const share = percent(row?.quantity ?? 0, definition.limit);
                    return share === null ? "" : ` · ${share}%`;
                  })()}
                </span>
              </p>
              <Gauge
                className="mt-3"
                limit={definition.limit}
                now={context.at}
                pace={ahead}
                spent={spent}
              />
              {ahead === null ? null : (
                <p
                  className={cn(
                    "mt-2 text-[13px]",
                    ahead.runsOutAt === null ? "text-soft" : "text-fix-text",
                  )}
                >
                  {paceWords(ahead, definition.limit, context.at)}
                </p>
              )}
              {definition.unit === "units" && cost(row) !== null ? (
                <p className="mt-1 text-[13px] text-soft tabular-nums">
                  {quantity(spent)} of {quantity(definition.limit)} units
                </p>
              ) : null}
            </>
          )}
        </section>

        <dl>
          <div className={fact}>
            <dt className={factName}>Window</dt>
            <dd>
              {cadence(definition.window)}
              {reset === null ? null : `, ${reset}`}
              <span className="block text-soft">
                {window === null
                  ? "First window starts on the next reservation."
                  : `${boundary(window.start)} to ${boundary(window.end)}`}
              </span>
            </dd>
          </div>
          <div className={fact}>
            <dt className={factName}>ID</dt>
            <dd>
              <Code>{definition.id}</Code>
              <span className="block text-soft">
                Used by the API and agents. Never changes, even if renamed.
              </span>
            </dd>
          </div>
          <div className={fact}>
            <dt className={factName}>Unit</dt>
            <dd>{definition.unit === "microdollars" ? "Dollars" : "Units"}</dd>
          </div>
          <div className={fact}>
            <dt className={factName}>{definition.meters.length === 1 ? "Meter" : "Meters"}</dt>
            <dd className="flex flex-col gap-1">
              {entry.group.meters.map((each) => {
                const now = context.priceNow(each.id);
                return (
                  <span className="flex flex-wrap justify-between gap-x-3" key={each.id}>
                    <span>
                      {each.id}
                      <span className="text-soft"> · {each.vendor}</span>
                    </span>
                    <span className="text-soft tabular-nums">
                      {now === null ? "No price" : price(now)}
                    </span>
                  </span>
                );
              })}
            </dd>
          </div>
          <div className={fact}>
            <dt className={factName}>Scope</dt>
            <dd className="flex flex-wrap gap-1.5">
              {definition.app === null &&
              definition.environment === null &&
              Object.keys(definition.labels).length === 0 ? (
                <span>
                  All reservations on{" "}
                  {definition.meters.length === 1 ? "this meter" : "these meters"}
                </span>
              ) : null}
              {definition.app === null ? null : (
                <span>
                  App <Chip>{definition.app}</Chip>
                </span>
              )}
              {definition.environment === null ? null : (
                <span>
                  Environment <Chip>{definition.environment}</Chip>
                </span>
              )}
              {labels(definition.labels).map((label) => (
                <Chip key={label}>{label}</Chip>
              ))}
            </dd>
          </div>
          {split ? (
            <div className={fact}>
              <dt className={factName}>Split by</dt>
              <dd className="flex flex-wrap gap-1.5">
                {definition.splitBy.map((key) => (
                  <Chip key={key}>{key}</Chip>
                ))}
              </dd>
            </div>
          ) : null}
          <div className={fact}>
            <dt className={factName}>Alerts</dt>
            <dd>
              <BudgetAlerts budget={budget} />
            </dd>
          </div>
          {parent === undefined ? null : (
            <div className={fact}>
              <dt className={factName}>Parent budget</dt>
              <dd>{link(parent.definition)}</dd>
            </div>
          )}
          {children.length === 0 ? null : (
            <div className={fact}>
              <dt className={factName}>Sub-budgets</dt>
              <dd className="flex flex-wrap gap-x-3 gap-y-1">{children.map(link)}</dd>
            </div>
          )}
        </dl>

        {node.crowding.length === 0 && costOf(budget)(undefined) === null ? null : (
          <div className="flex flex-col gap-2">
            {node.crowding.map((each) => (
              <p
                className="rounded-lg bg-near-wash px-3 py-2 text-[13px] text-near-text"
                key={each.each._tag === "Label" ? `label ${each.each.key}` : each.each._tag}
                role="note"
              >
                {crowded(each, definition.unit, current)}
              </p>
            ))}
            <Unpriced budget={budget} />
          </div>
        )}

        {context.canDefine ? (
          <div className="flex flex-wrap gap-2 border-t border-line pt-5">
            {actions.menu.map((action, index) => (
              <Button
                className={action.destructive === true ? "ml-auto text-limit" : undefined}
                key={action.label}
                onClick={action.onSelect}
                size="sm"
                variant={index === 0 ? "primary" : "secondary"}
              >
                {action.label}
              </Button>
            ))}
          </div>
        ) : null}
        {actions.dialogs}
      </div>
    </>
  );
}

const LimitRequest = Schema.Struct({ limit: Quantity });

function ChangeLimit({
  budget,
  onClose,
}: {
  readonly budget: BudgetState;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const { id, name, limit, unit } = budget.definition;
  const form = useFormChange(
    {
      call: (payload: typeof LimitRequest.Type) =>
        client.tenant.setBudgetLimit({ params: { tenant: tenant.id, id }, payload }),
      touches: [queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  return (
    <FormDialog
      {...form}
      description="Applies immediately to new reservations. Spend already recorded in this window stays."
      onSubmit={(data) =>
        form.submit(
          Result.flatMap(readLimit(data, unit), (value) =>
            decodeForm(LimitRequest, { limit: value }),
          ),
        )
      }
      submit="Save limit"
      title={<>Change limit for {name}</>}
    >
      <LimitField defaultValue={limit} unit={unit} />
    </FormDialog>
  );
}

const NameRequest = Schema.Struct({ name: BudgetName });

/**
 * Renames a budget: its id, which the API and agents call it by, stays. The name is trimmed of
 * what's around it, and unique among the budgets in effect.
 */
function Rename({
  budget,
  onClose,
}: {
  readonly budget: BudgetState;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const { id, name } = budget.definition;
  const form = useFormChange(
    {
      call: (payload: typeof NameRequest.Type) =>
        client.tenant.renameBudget({ params: { tenant: tenant.id, id }, payload }),
      touches: [queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  return (
    <FormDialog
      {...form}
      description={
        <>
          The ID (<Code>{id}</Code>) stays the same, so API calls and agents aren't affected.
        </>
      }
      onSubmit={(data) => {
        const next = text(data, "name");
        form.submit(
          isBudgetName(next)
            ? decodeForm(NameRequest, { name: next })
            : Result.fail(new Invalid("Name must be 1 to 128 characters on a single line.")),
        );
      }}
      submit="Rename"
      title={<>Rename {name}</>}
    >
      <Field label="Name">
        <Input autoComplete="off" defaultValue={name} maxLength={128} name="name" required />
      </Field>
    </FormDialog>
  );
}

/** What each change of status asks, and what it says happens. */
const STATUS_CHANGES = {
  frozen: {
    title: "Freeze",
    description:
      "All matching reservations will be denied until you unfreeze this budget. Its limit and current spend stay unchanged.",
    confirm: "Freeze budget",
  },
  archived: {
    title: "Archive",
    description:
      "Stops tracking and limiting spend and moves this budget to Archived. Its history stays intact, and you can restore it anytime.",
    confirm: "Archive budget",
  },
  unfrozen: {
    title: "Unfreeze",
    description: "Resumes allowing reservations up to the budget's limit.",
    confirm: "Unfreeze budget",
  },
  restored: {
    title: "Restore",
    description:
      "Resumes tracking and limiting spend on the next reservation. Spend made while archived isn't counted.",
    confirm: "Restore budget",
  },
} as const;

/** A budget's status beside its name, where it isn't simply active. */
function StatusBadge({ status }: { readonly status: BudgetStatus }) {
  if (status === "active") return null;
  return (
    <span
      className={cn(
        "shrink-0 rounded-full px-2 py-px text-xs font-medium",
        status === "frozen" ? "bg-fix-wash text-fix-text" : "bg-panel text-soft",
      )}
    >
      {status === "frozen" ? "Frozen" : "Archived"}
    </span>
  );
}

/** Freezes, archives, unfreezes, or restores a budget, once asked. */
function ChangeStatus({
  budget,
  to,
  onClose,
}: {
  readonly budget: BudgetState;
  readonly to: BudgetStatus;
  readonly onClose: () => void;
}) {
  const tenant = useTenant();
  const { id, name } = budget.definition;
  const form = useFormChange(
    {
      call: () =>
        client.tenant.setBudgetStatus({
          params: { tenant: tenant.id, id },
          payload: { status: to },
        }),
      touches: [queryKeys.budgets(tenant.id)],
    },
    onClose,
  );
  const change =
    STATUS_CHANGES[to === "active" ? (budget.status === "frozen" ? "unfrozen" : "restored") : to];
  return (
    <Confirm
      {...form}
      confirm={change.confirm}
      description={change.description}
      onConfirm={() => form.submit(Result.succeed(undefined))}
      title={
        <>
          {change.title} {name}?
        </>
      }
      tone={to === "active" ? "primary" : "danger"}
    />
  );
}
