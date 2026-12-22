import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { Option, Schema } from "effect";
import { useId, useState } from "react";
import {
  type AppDefinition,
  type EnvironmentId,
  type MeterDefinition,
  SpendFilter,
  type SpendGroupBy,
  SpendQuery,
  type SpendReport,
  sameGroupBy,
} from "../../src/model.ts";
import {
  Card,
  Chip,
  Code,
  Empty,
  ErrorMessage,
  Loading,
  PageHeader,
  td,
  th,
} from "../components/page.tsx";
import { fieldLabel, Input } from "../components/ui/field.tsx";
import { type Choice, Select } from "../components/ui/select.tsx";
import { ApiError, run } from "../lib/api.ts";
import { client } from "../lib/client.ts";
import { cn } from "../lib/cn.ts";
import { cents, compact, dollarsShort, moment, quantity } from "../lib/format.ts";
import {
  type Branch,
  branches,
  type Chart,
  chart,
  comparison,
  customSpan,
  cut,
  dateInput,
  type Earlier,
  earlier,
  facetParam,
  type Group,
  groupName,
  groupParam,
  kept,
  type Measure,
  measures,
  naturalMeasure,
  naturalPeriod,
  niceCeiling,
  notKept,
  parseFacet,
  parseGroup,
  type Period,
  PERIODS,
  PERIOD_KEYS,
  type Preset,
  PRESET_KEYS,
  PRESETS,
  presetSpan,
  SERIES,
  type Series,
  type Span,
  type Unpriced,
  valueName,
} from "../lib/spend-report.ts";
import { queryKeys, useTenant } from "../lib/tenant.ts";

/** Each chart color's class, by its slot; `bg-other` for the groups past them. */
const SWATCH = ["bg-series-1", "bg-series-2", "bg-series-3", "bg-series-4", "bg-series-5"];

function swatch(slot: number | null): string {
  return slot === null ? "bg-other" : (SWATCH[slot] ?? "bg-other");
}

const decodeFilter = Schema.decodeUnknownOption(SpendFilter);

export default function SpendPage() {
  const tenant = useTenant();
  const params = { tenant: tenant.id };
  const search = useSearch({ from: "/_signed/_shell/spend" });
  const navigate = useNavigate({ from: "/spend" });
  // Today, as of when the page opened: presets end with it, so the report holds still.
  const [now] = useState(() => Date.now());
  const apps = useQuery({
    queryKey: queryKeys.apps(tenant.id),
    queryFn: () => run(client.tenant.apps({ params })),
  });
  const meters = useQuery({
    queryKey: queryKeys.meters(tenant.id),
    queryFn: () => run(client.tenant.meters({ params })),
  });
  const environments = useQuery({
    queryKey: queryKeys.environments(tenant.id),
    queryFn: () => run(client.tenant.environments({ params })),
  });

  const custom =
    search.range === "custom" && search.from !== undefined && search.to !== undefined
      ? customSpan(search.from, search.to)
      : undefined;
  const preset: Preset =
    search.range === "custom" || search.range === undefined ? "30d" : search.range;
  const span: Span = custom ?? presetSpan(preset, now);
  // Days, unless a range holds too many to draw, which months always fit.
  const chosen = search.by ?? naturalPeriod(span);
  const period: Period = cut(span, chosen) === undefined ? "month" : chosen;
  const boundaries = cut(span, period) ?? [span.from, span.to];
  const parsed = search.group === undefined ? undefined : parseGroup(search.group);
  // By app where the organization has apps, which is what they're for, and otherwise by meter.
  const groupBy: readonly SpendGroupBy[] =
    parsed === undefined
      ? [(apps.data?.length ?? 0) > 0 ? { _tag: "App" } : { _tag: "Meter" }]
      : parsed;
  const [first, second] = groupBy;
  const filter = search.filter ?? {};
  const query = SpendQuery.make({ boundaries, filter, groupBy });
  // The span before, for the line under the total: one period, all of it together.
  const before = earlier(custom === undefined ? preset : "custom", span);
  const report = useQuery({
    // A preset and a custom range can share boundaries, but not the span before.
    queryKey: [...queryKeys.spend(tenant.id), query, before.span],
    // With the query and periods it answers, which a report kept on screen is drawn by, and the
    // span before it, which it's compared with.
    queryFn: () =>
      run(client.tenant.spend({ params, payload: query })).then((spend) => ({
        tenant: tenant.id,
        query,
        period,
        before,
        spend,
      })),
    // Only the default grouping waits for the apps; an address that names one starts at once.
    enabled: parsed !== undefined || apps.isSuccess,
    // Services spend between visits, so each visit reads the report again, however recently.
    refetchOnMount: "always",
    // A new range, grouping, or filter keeps the last report on screen, dimmed, until its own
    // arrives.
    placeholderData: keepPreviousData,
  });

  // Cut into the same periods and groups as the report, since each period's and group's dollars
  // round on their own: added up whole, the same spend could round apart and read as a change.
  // None before 1970, where a long custom range's span before can reach, and nothing was spent.
  const beforeQuery =
    before.span.from < 0
      ? null
      : SpendQuery.make({
          boundaries: cut(before.span, period) ?? [before.span.from, before.span.to],
          filter,
          groupBy,
        });
  // Asked for alongside the report, not after it, and drawn only beside the report it's for.
  const prior = useQuery({
    queryKey: [...queryKeys.spend(tenant.id), beforeQuery],
    queryFn: () =>
      beforeQuery === null
        ? Promise.resolve(undefined)
        : run(client.tenant.spend({ params, payload: beforeQuery })).then((spend) => ({
            tenant: tenant.id,
            query: beforeQuery,
            spend,
          })),
    enabled: beforeQuery !== null && (parsed !== undefined || apps.isSuccess),
    refetchOnMount: "always",
    placeholderData: keepPreviousData,
  });

  // A report too large to answer says nothing of the labels to group by instead. They come from the
  // same spend added up together, which is one row a meter.
  const together = SpendQuery.make({ boundaries: [span.from, span.to], filter, groupBy: [] });
  const labels = useQuery({
    queryKey: [...queryKeys.spend(tenant.id), "labels", together],
    queryFn: () =>
      run(client.tenant.spend({ params, payload: together })).then(({ labelKeys }) => labelKeys),
    enabled: tooLarge(report.error),
  });

  const facetsOffered = offeredFacets(report.data?.spend.labelKeys ?? labels.data ?? [], groupBy);
  const regroup = (next: ReadonlyArray<SpendGroupBy | undefined>) => {
    const group = groupParam(next.filter((facet) => facet !== undefined));
    void navigate({ search: (previous) => ({ ...previous, group }) });
  };
  const available = report.data === undefined ? ["dollars" as const] : measures(report.data.spend);
  // The reader's choice, or else what reads best: units, where nothing shown has a price.
  const wanted =
    search.measure ?? (report.data === undefined ? "dollars" : naturalMeasure(report.data.spend));
  const measure: Measure = wanted === "units" && available.includes("units") ? "units" : "dollars";

  return (
    <>
      <PageHeader
        title="Spend"
        help={
          <>
            <p>
              Spend across your services by day, week, or month, grouped by app, environment,
              vendor, meter, or label. Reservations appear in the period they were created, using
              their settled amount (or estimate until settled). Dates use your local time zone.
            </p>
            <p>
              The comparison below the total matches the prior period of the same length (or the
              same days last month / last year for month-to-date and 12-month views).
            </p>
          </>
        }
      />
      <div className="mb-3 flex flex-wrap items-end gap-x-4 gap-y-3">
        <Control label="Range">
          {(id) => (
            <Select
              choices={[
                ...PRESET_KEYS.map((value) => ({ value, label: PRESETS[value] })),
                { value: "custom", label: "Custom…" },
              ]}
              className="w-auto min-w-36"
              id={id}
              onValueChange={(value) => {
                void navigate({
                  search: (previous) =>
                    value === "custom"
                      ? {
                          ...previous,
                          range: "custom",
                          from: dateInput(span.from),
                          to: dateInput(span.to - 1),
                        }
                      : {
                          ...previous,
                          range: PRESET_KEYS.find((key) => key === value),
                          from: undefined,
                          to: undefined,
                          by: undefined,
                        },
                });
              }}
              value={custom === undefined ? preset : "custom"}
            />
          )}
        </Control>
        {custom === undefined ? null : (
          <>
            <Control label="From">
              {(id) => (
                <Input
                  className="w-auto"
                  id={id}
                  onChange={(event) => {
                    const from = event.target.value;
                    if (customSpan(from, search.to ?? from) === undefined) return;
                    void navigate({ search: (previous) => ({ ...previous, from }) });
                  }}
                  type="date"
                  value={search.from}
                />
              )}
            </Control>
            <Control label="Through">
              {(id) => (
                <Input
                  className="w-auto"
                  id={id}
                  onChange={(event) => {
                    const to = event.target.value;
                    if (customSpan(search.from ?? to, to) === undefined) return;
                    void navigate({ search: (previous) => ({ ...previous, to }) });
                  }}
                  type="date"
                  value={search.to}
                />
              )}
            </Control>
          </>
        )}
        <Control label="By">
          {(id) => (
            <Select
              choices={PERIOD_KEYS.map((value) => ({
                value,
                label: PERIODS[value],
                disabled: cut(span, value) === undefined,
              }))}
              className="w-auto min-w-28"
              id={id}
              onValueChange={(value) => {
                const by = PERIOD_KEYS.find((key) => key === value);
                void navigate({ search: (previous) => ({ ...previous, by }) });
              }}
              value={period}
            />
          )}
        </Control>
        <Control label="Group by">
          {(id) => (
            <Select
              choices={[{ value: "none", label: "None" }, ...facetChoices(facetsOffered)]}
              className="w-auto min-w-36"
              id={id}
              onValueChange={(value) => {
                const facet = parseFacet(value);
                // The second facet stays, unless it's the one now first.
                regroup(
                  facet === undefined
                    ? []
                    : [
                        facet,
                        second !== undefined && sameGroupBy(second, facet) ? undefined : second,
                      ],
                );
              }}
              value={first === undefined ? "none" : facetParam(first)}
            />
          )}
        </Control>
        {first === undefined ? null : (
          <Control label="Then by">
            {(id) => (
              <Select
                choices={[
                  { value: "none", label: "None" },
                  ...facetChoices(facetsOffered.filter((facet) => !sameGroupBy(facet, first))),
                ]}
                className="w-auto min-w-36"
                id={id}
                onValueChange={(value) => regroup([first, parseFacet(value)])}
                value={second === undefined ? "none" : facetParam(second)}
              />
            )}
          </Control>
        )}
        {available.includes("units") ? (
          <Control label="Measure">
            {(id) => (
              <Select
                choices={[
                  { value: "dollars", label: "Dollars" },
                  { value: "units", label: "Units" },
                ]}
                className="w-auto min-w-28"
                id={id}
                onValueChange={(value) => {
                  // Kept even where it's what the page would pick, so it holds as the report changes.
                  const chosen = value === "units" ? "units" : "dollars";
                  void navigate({ search: (previous) => ({ ...previous, measure: chosen }) });
                }}
                value={measure}
              />
            )}
          </Control>
        ) : null}
      </div>
      {apps.data === undefined ||
      meters.data === undefined ||
      environments.data === undefined ? null : (
        <Filters
          apps={apps.data}
          environments={environments.data}
          filter={filter}
          meters={meters.data}
          onChange={(next) =>
            void navigate({
              search: (previous) => ({
                ...previous,
                filter: Object.keys(next).length === 0 ? undefined : next,
              }),
            })
          }
        />
      )}
      {apps.isError ? (
        <ErrorMessage error={apps.error} />
      ) : meters.isError ? (
        <ErrorMessage error={meters.error} />
      ) : environments.isError ? (
        <ErrorMessage error={environments.error} />
      ) : report.isError ? (
        <ErrorMessage error={report.error} />
      ) : report.data === undefined ? (
        <Loading />
      ) : (
        <div className={cn("transition-opacity", report.isPlaceholderData && "opacity-60")}>
          <KeptSince
            from={report.data.query.boundaries[0] ?? 0}
            keptSince={report.data.spend.keptSince}
          />
          <Breakdown
            boundaries={report.data.query.boundaries}
            filter={filter}
            groupBy={report.data.query.groupBy}
            measure={measure}
            offered={facetsOffered}
            onBreakDown={(next, facet) =>
              void navigate({
                search: (previous) => ({ ...previous, filter: next, group: groupParam([facet]) }),
              })
            }
            onFilter={(next) =>
              void navigate({ search: (previous) => ({ ...previous, filter: next }) })
            }
            period={report.data.period}
            shaped={chart(report.data.spend, report.data.query.boundaries.length - 1, measure)}
            previous={beside(report.data, prior.data, measure)}
            singleMeter={measure === "units" ? report.data.spend.rows[0]?.meter : undefined}
            unitsOffered={available.includes("units")}
          />
        </div>
      )}
    </>
  );
}

/**
 * Where the organization's kept spend starts, when the range reaches back before it: what came
 * before was deleted under its retention window, so periods there show nothing because nothing is
 * known of them, not because nothing was spent.
 */
function KeptSince({
  from,
  keptSince,
}: {
  readonly from: number;
  readonly keptSince: number | null;
}) {
  if (keptSince === null || keptSince <= from) return null;
  return (
    <p className="mb-3 text-[13px] text-soft">
      Spend history starts {moment(keptSince)}. Earlier data is outside this organization's
      retention window.
    </p>
  );
}

/** The span before a report, added up in the page's measure, to compare its total with. */
interface Previous {
  readonly before: Earlier;
  readonly total: number;
  /** Whether, in dollars, it had units with no price, so $0.00 there isn't nothing spent. */
  readonly unpriced: boolean;
  readonly keptSince: number | null;
}

/**
 * The span before the report on screen, once its own report is in: never another range's or
 * filter's, which a report kept on screen while the next loads would be misread against.
 */
function beside(
  shown: {
    readonly tenant: string;
    readonly before: Earlier;
    readonly query: SpendQuery;
    readonly spend: SpendReport;
  },
  previous:
    | { readonly tenant: string; readonly query: SpendQuery; readonly spend: SpendReport }
    | undefined,
  measure: Measure,
): Previous | undefined {
  if (
    previous === undefined ||
    previous.tenant !== shown.tenant ||
    previous.query.boundaries[0] !== shown.before.span.from ||
    previous.query.boundaries.at(-1) !== shown.before.span.to ||
    JSON.stringify(previous.query.filter) !== JSON.stringify(shown.query.filter) ||
    JSON.stringify(previous.query.groupBy) !== JSON.stringify(shown.query.groupBy)
  ) {
    return undefined;
  }
  // In units, the one meter's; the span before may have spent on others too.
  const meter = measure === "units" ? shown.spend.rows[0]?.meter : undefined;
  const rows = previous.spend.rows.filter((row) => meter === undefined || row.meter === meter);
  return {
    before: shown.before,
    total: rows.reduce(
      (sum, row) => sum + (measure === "dollars" ? row.microdollars : row.quantity),
      0,
    ),
    unpriced: measure === "dollars" && rows.some((row) => row.unpriced > 0),
    // The later of the two cutoffs: a purge between the two reads moves it, and the span before
    // read first may still hold spend the server no longer keeps.
    keptSince: later(previous.spend.keptSince, shown.spend.keptSince),
  };
}

function later(a: number | null, b: number | null): number | null {
  return a === null ? b : b === null ? a : Math.max(a, b);
}

/** The line under a total that holds it against the span before, or why it can't. */
function AgainstBefore({
  total,
  previous,
  measure,
}: {
  readonly total: number;
  readonly previous: Previous | undefined;
  readonly measure: Measure;
}) {
  return (
    // Held open while the span before loads, so the chart doesn't jump.
    <p className="mb-3 min-h-5 text-[13px] text-soft tabular-nums">
      {previous === undefined
        ? null
        : kept(previous.before.span, previous.keptSince)
          ? comparison(
              total,
              previous.total,
              previous.before.name,
              (value) => amount(measure, value),
              previous.unpriced,
            )
          : notKept(previous.before.name, previous.before.span, previous.keptSince ?? 0)}
    </p>
  );
}

/** A labeled control in the page's row of them. */
function Control({
  label,
  children,
}: {
  readonly label: string;
  readonly children: (id: string) => React.ReactNode;
}) {
  const id = useId();
  return (
    <div className="flex flex-col gap-1">
      <label className={fieldLabel} htmlFor={id}>
        {label}
      </label>
      {children(id)}
    </div>
  );
}

function tooLarge(error: Error | null): boolean {
  return error instanceof ApiError && error.error._tag === "SpendReportTooLarge";
}

/** The facets to offer to group by: each one, with the report's label keys and those grouped by now. */
function offeredFacets(keys: readonly string[], groupBy: readonly SpendGroupBy[]): SpendGroupBy[] {
  const current = groupBy.flatMap((facet) => (facet._tag === "Label" ? [facet.key] : []));
  return [
    { _tag: "App" },
    { _tag: "Environment" },
    { _tag: "Vendor" },
    { _tag: "Meter" },
    ...[...new Set([...keys, ...current])]
      .sort()
      .map((key): SpendGroupBy => ({ _tag: "Label", key })),
  ];
}

function facetChoices(offered: readonly SpendGroupBy[]): Choice[] {
  return offered.map((facet) => ({
    value: facetParam(facet),
    label: facet._tag === "Label" ? `Label ${facet.key}` : facet._tag,
  }));
}

/** One facet of a filter, and a value of it, as the page adds and removes them. */
type Facet =
  | { readonly _tag: "apps"; readonly value: string | null }
  | { readonly _tag: "environments"; readonly value: string }
  | { readonly _tag: "vendors"; readonly value: string }
  | { readonly _tag: "meters"; readonly value: string }
  | { readonly _tag: "label"; readonly key: string; readonly value: string };

function sameFacet(a: Facet, b: Facet): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** Each value a filter holds, facet by facet. */
function facets(filter: SpendFilter): Facet[] {
  return [
    ...(filter.apps ?? []).map((value): Facet => ({ _tag: "apps", value })),
    ...(filter.environments ?? []).map((value): Facet => ({ _tag: "environments", value })),
    ...(filter.vendors ?? []).map((value): Facet => ({ _tag: "vendors", value })),
    ...(filter.meters ?? []).map((value): Facet => ({ _tag: "meters", value })),
    ...Object.entries(filter.labels ?? {}).flatMap(([key, values]) =>
      values.map((value): Facet => ({ _tag: "label", key, value })),
    ),
  ];
}

/** A filter with a value added, or removed, as the API's own schema reads it. */
function changed(filter: SpendFilter, facet: Facet, add: boolean): SpendFilter {
  const toggle = <T,>(values: readonly T[] | undefined, value: T) => {
    const rest = (values ?? []).filter((each) => each !== value);
    const next = add ? [...rest, value] : rest;
    return next.length === 0 ? undefined : next;
  };
  const plain: Record<string, unknown> = { ...filter };
  if (facet._tag === "label") {
    const labels: Record<string, unknown> = { ...filter.labels };
    labels[facet.key] = toggle(filter.labels?.[facet.key], facet.value);
    if (labels[facet.key] === undefined) delete labels[facet.key];
    plain["labels"] = Object.keys(labels).length === 0 ? undefined : labels;
  } else {
    plain[facet._tag] = toggle<string | null>(filter[facet._tag], facet.value);
  }
  for (const key of Object.keys(plain)) if (plain[key] === undefined) delete plain[key];
  return Option.getOrElse(decodeFilter(plain), () => filter);
}

function facetName(facet: Facet): React.ReactNode {
  switch (facet._tag) {
    case "apps":
      return facet.value === null ? (
        "No app"
      ) : (
        <>
          app <Code>{facet.value}</Code>
        </>
      );
    case "environments":
      return (
        <>
          environment <Code>{facet.value}</Code>
        </>
      );
    case "vendors":
      return (
        <>
          vendor <Code>{facet.value}</Code>
        </>
      );
    case "meters":
      return (
        <>
          meter <Code>{facet.value}</Code>
        </>
      );
    case "label":
      return <Code>{`${facet.key}=${facet.value}`}</Code>;
  }
}

/** The filter's values, each removable, and a menu to add an app, environment, vendor, or meter. */
function Filters({
  apps,
  environments,
  meters,
  filter,
  onChange,
}: {
  readonly apps: readonly AppDefinition[];
  readonly environments: readonly EnvironmentId[];
  readonly meters: readonly MeterDefinition[];
  readonly filter: SpendFilter;
  readonly onChange: (filter: SpendFilter) => void;
}) {
  const id = useId();
  const held = facets(filter);
  const vendors = [...new Set(meters.map((meter) => meter.vendor))].sort();
  // What the menu offers, by facet: each value the filter doesn't hold yet, by its option's value.
  const menu = [
    {
      label: "App",
      facets: [...apps.map((app): string | null => app.id), null].map((value): Facet => ({
        _tag: "apps",
        value,
      })),
    },
    {
      label: "Environment",
      facets: environments.map((value): Facet => ({ _tag: "environments", value })),
    },
    { label: "Vendor", facets: vendors.map((value): Facet => ({ _tag: "vendors", value })) },
    { label: "Meter", facets: meters.map((meter): Facet => ({ _tag: "meters", value: meter.id })) },
  ].map(({ label, facets: all }) => ({
    label,
    offered: all.filter((facet) => !held.some((each) => sameFacet(each, facet))),
  }));
  const choices = new Map(
    menu.flatMap(({ offered }) => offered.map((facet) => [JSON.stringify(facet), facet] as const)),
  );
  return (
    <div className="mb-5 flex flex-wrap items-center gap-2">
      <label className={cn(fieldLabel, "mr-1")} htmlFor={id}>
        Filter
      </label>
      {held.length === 0 ? <span className="text-soft">All spend</span> : null}
      {held.map((facet) => (
        <span
          className="inline-flex items-center gap-1 rounded-md border border-line bg-surface py-0.5 pr-1 pl-2 text-[13px]"
          key={JSON.stringify(facet)}
        >
          {facetName(facet)}
          <button
            aria-label="Remove"
            className="cursor-pointer rounded px-1 text-soft hover:text-ink"
            onClick={() => onChange(changed(filter, facet, false))}
            type="button"
          >
            ×
          </button>
        </span>
      ))}
      <Select
        choices={menu
          .filter(({ offered }) => offered.length > 0)
          .map(({ label, offered }) => ({
            group: label,
            choices: offered.map((facet) => ({
              value: JSON.stringify(facet),
              label: facet._tag === "apps" ? (facet.value ?? "No app") : facet.value,
            })),
          }))}
        className="w-auto"
        id={id}
        onValueChange={(value) => {
          const facet = choices.get(value);
          if (facet !== undefined) onChange(changed(filter, facet, true));
        }}
        placeholder="Add filter…"
        size="sm"
        value={null}
      />
    </div>
  );
}

/** A value in the page's measure: dollars to the cent and exact units, or short for a chart's scale. */
function amount(measure: Measure, value: number, short = false): string {
  if (measure === "dollars") return short ? dollarsShort(value) : cents(value);
  return short ? compact(value) : quantity(value);
}

const dayLabel = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });
const dayFull = new Intl.DateTimeFormat("en-US", {
  weekday: "short",
  month: "short",
  day: "numeric",
  year: "numeric",
});
const monthLabel = new Intl.DateTimeFormat("en-US", { month: "short" });
const monthFull = new Intl.DateTimeFormat("en-US", { month: "long", year: "numeric" });
const rangeDay = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  year: "numeric",
});

/** A period's name: short, under its column, or in full. */
function periodName(period: Period, start: number, end: number, full: boolean): string {
  switch (period) {
    case "day":
      return (full ? dayFull : dayLabel).format(start);
    case "week":
      return full ? `${rangeDay.formatRange(start, end - 1)}` : dayLabel.format(start);
    case "month":
      return full ? monthFull.format(start) : monthLabel.format(start);
  }
}

/** Units with no price, by meter, in a phrase: "107 serp.searches and 42 maps.lookups". */
function UnpricedUnits({ units }: { readonly units: Unpriced }) {
  return units.map(({ meter, quantity: count }, index) => (
    <span key={meter}>
      {index === 0 ? null : index === units.length - 1 ? " and " : ", "}
      {quantity(count)} <Code>{meter}</Code>
    </span>
  ));
}

const headline = "font-display text-[1.75rem] font-semibold tracking-[-0.03em] tabular-nums";

/** The total, the chart, and the table of groups, for one report, with what the dollars leave out. */
function Breakdown({
  shaped,
  boundaries,
  period,
  measure,
  groupBy,
  filter,
  offered,
  onFilter,
  onBreakDown,
  previous,
  singleMeter,
  unitsOffered,
}: {
  readonly shaped: Chart;
  readonly boundaries: readonly number[];
  readonly period: Period;
  readonly measure: Measure;
  readonly groupBy: readonly SpendGroupBy[];
  readonly filter: SpendFilter;
  /** The facets to offer to break a row down by. */
  readonly offered: readonly SpendGroupBy[];
  readonly onFilter: (filter: SpendFilter) => void;
  /** Shows only what a filter counts, grouped by one facet. */
  readonly onBreakDown: (filter: SpendFilter, facet: SpendGroupBy) => void;
  /** The span before, to compare the total with, once it's in. */
  readonly previous: Previous | undefined;
  /** The one meter the units are of, when the measure is units. */
  readonly singleMeter: string | undefined;
  /** Whether the report can be counted in units, all of it being on one meter. */
  readonly unitsOffered: boolean;
}) {
  const total = shaped.totals.reduce((sum, value) => sum + value, 0);
  // Units count everything, so only dollars leave some out.
  const unpriced = measure === "dollars" ? shaped.unpriced : [];
  // What fell to nothing still says what it fell from.
  const fell = previous !== undefined && previous.total > 0;
  if (total === 0 && unpriced.length === 0) {
    return (
      <>
        <Empty>
          No spend in this range{facets(filter).length === 0 ? "" : " matching your filters"}.
        </Empty>
        {fell ? (
          <div className="mt-3">
            <AgainstBefore measure={measure} previous={previous} total={0} />
          </div>
        ) : null}
      </>
    );
  }
  // Nothing priced, so no dollars to draw: the units are the news, not $0.00. Units with a price
  // whose dollars round to nothing are priced all the same.
  const unpricedOnly = total === 0 && !shaped.priced;
  // Only Other, the groups past the colored ones, has no color of its own.
  const others = shaped.groups.filter((group) => group.total > 0).length - SERIES;
  const range = rangeDay.formatRange(boundaries[0] ?? 0, (boundaries.at(-1) ?? 1) - 1);
  const named = shaped.series.map((series) => ({
    series,
    name: series.key === null ? `${quantity(others)} others` : groupName(groupBy, series.key),
  }));
  return (
    <>
      {unpricedOnly ? (
        <>
          <p className="mb-3">
            {unpriced.map(({ meter, quantity: count }, index) => (
              <span key={meter}>
                {index === 0 ? null : (
                  <span className="text-soft">
                    {index === unpriced.length - 1 ? " and " : ", "}
                  </span>
                )}
                <span className={headline}>{quantity(count)}</span>
                <span className="text-soft">
                  {" "}
                  <Code>{meter}</Code>
                </span>
              </span>
            ))}
            <span className="text-soft"> (unpriced) from {range}</span>
          </p>
          {fell ? <AgainstBefore measure={measure} previous={previous} total={0} /> : null}
          <p className="mb-3 text-[13px] text-soft">
            No prices are set for this usage, so there's no dollar total to chart.{" "}
            {unitsOffered
              ? "Switch Measure to Units to chart it."
              : "Filter to a single meter to chart its units."}
          </p>
        </>
      ) : (
        <>
          <p className="mb-0.5">
            <span className={headline}>{amount(measure, total)}</span>
            <span className="text-soft">
              {" "}
              {measure === "units" && singleMeter !== undefined ? (
                <>
                  <Code>{singleMeter}</Code>{" "}
                </>
              ) : null}
              from {range}
              {unpriced.length === 0 ? null : (
                <>
                  , plus <UnpricedUnits units={unpriced} /> (unpriced)
                </>
              )}
            </span>
          </p>
          <AgainstBefore measure={measure} previous={previous} total={total} />
          <Card className="mb-3 px-4 pt-4 pb-3">
            {named.length > 1 ? (
              <ul aria-label="Legend" className="mb-3 flex flex-wrap gap-x-4 gap-y-1 text-[13px]">
                {named.map(({ series, name: label }) => (
                  <li className="flex items-center gap-1.5" key={`${series.slot ?? "other"}`}>
                    <span
                      aria-hidden
                      className={cn("size-2.5 rounded-[2px]", swatch(series.slot))}
                    />
                    {label}
                  </li>
                ))}
              </ul>
            ) : null}
            <Columns
              boundaries={boundaries}
              measure={measure}
              named={named}
              period={period}
              totals={shaped.totals}
            />
          </Card>
        </>
      )}
      <Groups
        filter={filter}
        groupBy={groupBy}
        measure={measure}
        offered={offered}
        onBreakDown={onBreakDown}
        onFilter={onFilter}
        shaped={shaped}
        total={total}
      />
      {unpricedOnly ? null : (
        <PeriodTable
          boundaries={boundaries}
          measure={measure}
          named={named}
          period={period}
          totals={shaped.totals}
        />
      )}
    </>
  );
}

interface ColumnsProps {
  readonly boundaries: readonly number[];
  readonly period: Period;
  readonly measure: Measure;
  readonly named: ReadonlyArray<{ readonly series: Series; readonly name: string }>;
  readonly totals: readonly number[];
}

/** How many columns may be named under the chart before the names would crowd. */
const NAMED_COLUMNS = 8;

/**
 * Stacked columns, one a period, each group's part from the baseline up in the legend's order,
 * on a scale from zero to a round number past the most any period spent. Each column's whole
 * height is its hover and focus target, which names every part of it.
 */
function Columns({ boundaries, period, measure, named, totals }: ColumnsProps) {
  const [shown, setShown] = useState<number | null>(null);
  const top = niceCeiling(Math.max(...totals, 0));
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((share) => share * top);
  const every = Math.ceil(totals.length / NAMED_COLUMNS);
  return (
    <div className="flex">
      <div
        aria-hidden
        className="relative h-52 w-14 shrink-0 text-right text-xs text-faint tabular-nums"
      >
        {ticks.map((tick) => (
          <span
            className="absolute right-2 translate-y-1/2"
            key={tick}
            style={{ bottom: `${(tick / top) * 100}%` }}
          >
            {amount(measure, tick, true)}
          </span>
        ))}
      </div>
      <div className="min-w-0 flex-1">
        <div className="relative h-52">
          {ticks.map((tick) => (
            <div
              aria-hidden
              className={cn("absolute inset-x-0 h-px", tick === 0 ? "bg-soft/40" : "bg-line")}
              key={tick}
              style={{ bottom: `${(tick / top) * 100}%` }}
            />
          ))}
          <ol aria-label="Spend by period" className="absolute inset-0 flex">
            {totals.map((total, index) => {
              const start = boundaries[index] ?? 0;
              const end = boundaries[index + 1] ?? start;
              const parts = named.filter(({ series }) => (series.values[index] ?? 0) > 0);
              return (
                <li className="relative h-full flex-1" key={start}>
                  {/* A tap shows or hides what it holds, for screens without a pointer to hover. */}
                  <button
                    aria-label={`${periodName(period, start, end, true)}: ${amount(measure, total)}${parts
                      .map(
                        ({ series, name }) =>
                          `, ${name} ${amount(measure, series.values[index] ?? 0)}`,
                      )
                      .join("")}`}
                    className="absolute inset-0 flex cursor-default flex-col-reverse items-center gap-[2px] outline-none focus-visible:bg-sunken"
                    onBlur={() => setShown(null)}
                    onClick={() => setShown(shown === index ? null : index)}
                    onFocus={() => setShown(index)}
                    onPointerEnter={() => setShown(index)}
                    onPointerLeave={() => setShown(null)}
                    type="button"
                  >
                    {parts.map(({ series }, part) => (
                      <div
                        aria-hidden
                        className={cn(
                          "w-[min(24px,70%)] shrink-0",
                          swatch(series.slot),
                          part === parts.length - 1 && "rounded-t-[4px]",
                          shown === index && "brightness-110",
                        )}
                        key={series.slot ?? "other"}
                        style={{ height: `${((series.values[index] ?? 0) / top) * 100}%` }}
                      />
                    ))}
                  </button>
                  {shown === index ? (
                    <Tooltip
                      align={index < totals.length / 2 ? "left" : "right"}
                      index={index}
                      measure={measure}
                      name={periodName(period, start, end, true)}
                      parts={parts}
                      total={total}
                    />
                  ) : null}
                </li>
              );
            })}
          </ol>
        </div>
        <div aria-hidden className="mt-1.5 flex text-xs text-faint">
          {totals.map((_, index) => {
            const start = boundaries[index] ?? 0;
            return (
              <span
                className={cn(
                  "flex-1 overflow-visible text-center whitespace-nowrap",
                  // A narrow screen names every other one of them.
                  (index / every) % 2 === 1 && "max-sm:invisible",
                )}
                key={start}
              >
                {index % every === 0
                  ? periodName(period, start, boundaries[index + 1] ?? start, false)
                  : null}
              </span>
            );
          })}
        </div>
      </div>
    </div>
  );
}

/** What one column holds: its period, its total, and each group's part, the value first. */
function Tooltip({
  name,
  total,
  parts,
  index,
  measure,
  align,
}: {
  readonly name: string;
  readonly total: number;
  readonly parts: ReadonlyArray<{ readonly series: Series; readonly name: string }>;
  readonly index: number;
  readonly measure: Measure;
  readonly align: "left" | "right";
}) {
  return (
    <div
      aria-hidden
      className={cn(
        "pointer-events-none absolute top-0 z-10 w-max max-w-64 rounded-md border border-line bg-surface px-3 py-2 text-[13px] shadow-md",
        align === "left" ? "left-1/2" : "right-1/2",
      )}
    >
      <p className="text-soft">{name}</p>
      <p className="font-semibold tabular-nums">{amount(measure, total)}</p>
      {parts.length > 1 ? (
        <ul className="mt-1 flex flex-col gap-0.5">
          {[...parts].reverse().map(({ series, name: label }) => (
            <li className="flex items-center gap-2" key={series.slot ?? "other"}>
              <span className={cn("h-0.5 w-3 shrink-0 rounded-full", swatch(series.slot))} />
              <span className="font-medium tabular-nums">
                {amount(measure, series.values[index] ?? 0)}
              </span>
              <span className="truncate text-soft">{label}</span>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

/** The filter facet a facet's value stands for, if the API can filter by it. */
function facetOf(groupBy: SpendGroupBy, value: string | null): Facet | undefined {
  switch (groupBy._tag) {
    case "App":
      return { _tag: "apps", value };
    case "Environment":
      return value === null ? undefined : { _tag: "environments", value };
    case "Vendor":
      return value === null ? undefined : { _tag: "vendors", value };
    case "Meter":
      return value === null ? undefined : { _tag: "meters", value };
    // A filter keeps reservations with a label's value, never those without the label.
    case "Label":
      return value === null ? undefined : { _tag: "label", key: groupBy.key, value };
  }
}

/** Whether two filter values are of the same facet: the same label key, for labels. */
function sameKind(a: Facet, b: Facet): boolean {
  return a._tag === b._tag && (a._tag !== "label" || (b._tag === "label" && a.key === b.key));
}

/** The filter facets a group's values stand for, or undefined if any can't be filtered by. */
function facetsOf(groupBy: readonly SpendGroupBy[], group: Group): Facet[] | undefined {
  const each = groupBy.map((facet, index) => facetOf(facet, group[index] ?? null));
  const all = each.filter((facet) => facet !== undefined);
  return all.length === each.length ? all : undefined;
}

/** A filter that keeps only the given values of their facets, alongside its other facets. */
function onlyFilter(filter: SpendFilter, only: readonly Facet[]): SpendFilter {
  let next = filter;
  for (const facet of only) {
    for (const each of facets(next)) if (sameKind(each, facet)) next = changed(next, each, false);
    next = changed(next, facet, true);
  }
  return next;
}

/** Whether a filter keeps one value of a facet, so grouping by it would make one group. */
function pinned(filter: SpendFilter, facet: SpendGroupBy): boolean {
  switch (facet._tag) {
    case "App":
      return filter.apps?.length === 1;
    case "Environment":
      return filter.environments?.length === 1;
    case "Vendor":
      return filter.vendors?.length === 1;
    case "Meter":
      return filter.meters?.length === 1;
    case "Label":
      return filter.labels?.[facet.key]?.length === 1;
  }
}

/** A facet's name as a column heads it. */
function facetHeading(facet: SpendGroupBy): React.ReactNode {
  return facet._tag === "Label" ? <Chip>{facet.key}</Chip> : facet._tag;
}

/**
 * Every group, the most spent first, with its share and ways to see it alone or break it down by
 * another facet. Grouped by two facets, each value of the first heads the groups it holds, with
 * its own total.
 */
function Groups({
  shaped,
  total,
  measure,
  groupBy,
  filter,
  offered,
  onFilter,
  onBreakDown,
}: {
  readonly shaped: Chart;
  readonly total: number;
  readonly measure: Measure;
  readonly groupBy: readonly SpendGroupBy[];
  readonly filter: SpendFilter;
  readonly offered: readonly SpendGroupBy[];
  readonly onFilter: (filter: SpendFilter) => void;
  readonly onBreakDown: (filter: SpendFilter, facet: SpendGroupBy) => void;
}) {
  const [first, second] = groupBy;
  if (first === undefined || shaped.groups.length === 0) return null;
  const held = facets(filter);
  const row = (props: {
    readonly id: string;
    readonly name: string;
    readonly absent: boolean;
    readonly slot: number | null | undefined;
    readonly value: number;
    readonly unpriced: Unpriced;
    readonly only: Facet[] | undefined;
    readonly nested: boolean;
  }) => (
    <GroupRow
      {...props}
      filter={filter}
      held={held}
      key={props.id}
      measure={measure}
      offered={offered}
      onBreakDown={onBreakDown}
      onFilter={onFilter}
      total={total}
    />
  );
  return (
    <Card className="mb-3 overflow-x-auto">
      <table className="w-full border-collapse text-left">
        <thead>
          <tr>
            <th className={th}>
              {facetHeading(first)}
              {second === undefined ? null : <> · {facetHeading(second)}</>}
            </th>
            <th className={cn(th, "text-right")}>{measure === "dollars" ? "Spend" : "Units"}</th>
            <th className={cn(th, "text-right")}>Share</th>
            <th className={th}>
              <span className="sr-only">Filter or break down</span>
            </th>
          </tr>
        </thead>
        <tbody>
          {second === undefined
            ? shaped.groups.map((group) =>
                row({
                  id: group.id,
                  name: valueName(first, group.key?.[0] ?? null),
                  absent: (group.key?.[0] ?? null) === null,
                  slot: group.slot,
                  value: group.total,
                  unpriced: group.unpriced,
                  only: facetsOf(groupBy, group.key ?? []),
                  nested: false,
                }),
              )
            : branches(shaped.groups).flatMap((branch: Branch) => [
                row({
                  id: `head:${JSON.stringify(branch.value)}`,
                  name: valueName(first, branch.value),
                  absent: branch.value === null,
                  slot: undefined,
                  value: branch.total,
                  unpriced: branch.unpriced,
                  only: facetsOf([first], [branch.value]),
                  nested: false,
                }),
                ...branch.groups.map((group) =>
                  row({
                    id: group.id,
                    name: valueName(second, group.key?.[1] ?? null),
                    absent: (group.key?.[1] ?? null) === null,
                    slot: group.slot,
                    value: group.total,
                    unpriced: group.unpriced,
                    only: facetsOf(groupBy, group.key ?? []),
                    nested: true,
                  }),
                ),
              ])}
        </tbody>
      </table>
    </Card>
  );
}

/** One row of the groups table: a group, or the head of the groups under one value. */
function GroupRow({
  name,
  absent,
  slot,
  value,
  unpriced,
  only,
  nested,
  total,
  measure,
  filter,
  held,
  offered,
  onFilter,
  onBreakDown,
}: {
  readonly name: string;
  /** Whether it stands for spend without the facet's value, named by what that means. */
  readonly absent: boolean;
  /** Its chart color; undefined for a head, which the chart doesn't draw. */
  readonly slot: number | null | undefined;
  readonly value: number;
  /** Its units with no price, by meter, which its dollars leave out. */
  readonly unpriced: Unpriced;
  /** The filter values that keep only it, or undefined if the filter can't. */
  readonly only: Facet[] | undefined;
  readonly nested: boolean;
  readonly total: number;
  readonly measure: Measure;
  readonly filter: SpendFilter;
  readonly held: readonly Facet[];
  readonly offered: readonly SpendGroupBy[];
  readonly onFilter: (filter: SpendFilter) => void;
  readonly onBreakDown: (filter: SpendFilter, facet: SpendGroupBy) => void;
}) {
  // Already alone: the filter holds each of its values, and no other of the same facet.
  const alone =
    only !== undefined &&
    only.every(
      (facet) =>
        held.filter((each) => sameKind(each, facet)).length === 1 &&
        held.some((each) => sameFacet(each, facet)),
    );
  const head = slot === undefined;
  // The filter that keeps only it, and the facets to break it down by: those that filter doesn't
  // hold to one value, which would make one group.
  const rowFilter = only === undefined ? undefined : onlyFilter(filter, only);
  const further =
    rowFilter === undefined ? [] : offered.filter((facet) => !pinned(rowFilter, facet));
  return (
    <tr className={cn(head && "bg-sunken/40")}>
      <td className={cn(td, nested && "pl-9")}>
        <span className="flex items-center gap-2">
          {head ? null : (
            <span
              aria-hidden
              className={cn(
                "size-2.5 shrink-0 rounded-[2px]",
                // The chart draws nothing of a group with only units with no price.
                value === 0 ? "invisible" : swatch(slot),
              )}
            />
          )}
          {absent ? (
            <span className="text-soft">{name}</span>
          ) : (
            <span className={cn(head && "font-semibold")}>
              <Code>{name}</Code>
            </span>
          )}
        </span>
      </td>
      <td className={cn(td, "text-right tabular-nums", head && "font-semibold")}>
        {value === 0 && unpriced.length > 0 ? (
          <span className="font-normal text-soft">
            <UnpricedUnits units={unpriced} /> (unpriced)
          </span>
        ) : (
          <>
            {amount(measure, value)}
            {unpriced.length === 0 ? null : (
              <span className="block text-[13px] font-normal text-soft">
                plus <UnpricedUnits units={unpriced} /> (unpriced)
              </span>
            )}
          </>
        )}
      </td>
      <td className={cn(td, "text-right text-soft tabular-nums")}>
        {total === 0 || value === 0 ? "" : `${((value / total) * 100).toFixed(1)}%`}
      </td>
      <td className={cn(td, "w-px py-1.5 text-right whitespace-nowrap")}>
        <span className="flex items-center justify-end gap-1">
          {rowFilter === undefined || alone ? null : (
            <button
              className="cursor-pointer rounded-md px-2 py-1 text-[13px] text-soft hover:bg-sunken hover:text-ink"
              onClick={() => onFilter(rowFilter)}
              type="button"
            >
              Only this
            </button>
          )}
          {rowFilter === undefined || further.length === 0 ? null : (
            <Select
              aria-label={`Break ${name} down by`}
              choices={facetChoices(further)}
              className="w-auto"
              onValueChange={(value) => {
                const facet = parseFacet(value);
                if (facet !== undefined) onBreakDown(rowFilter, facet);
              }}
              placeholder="Break down…"
              quiet
              size="sm"
              value={null}
            />
          )}
        </span>
      </td>
    </tr>
  );
}

const TABLE_LABEL: Readonly<Record<Period, string>> = {
  day: "Daily totals",
  week: "Weekly totals",
  month: "Monthly totals",
};

/** The chart's numbers, period by period, for reading without it. */
function PeriodTable({ boundaries, period, measure, named, totals }: ColumnsProps) {
  return (
    <details className="text-[13px]">
      <summary className="cursor-pointer text-soft hover:text-ink">{TABLE_LABEL[period]}</summary>
      <Card className="mt-2 overflow-x-auto">
        <table className="w-full border-collapse text-left">
          <thead>
            <tr>
              <th className={th}>{PERIODS[period]}</th>
              {named.length > 1
                ? named.map(({ series, name }) => (
                    <th className={cn(th, "text-right")} key={series.slot ?? "other"}>
                      {name}
                    </th>
                  ))
                : null}
              <th className={cn(th, "text-right")}>Total</th>
            </tr>
          </thead>
          <tbody>
            {totals.map((total, index) => {
              const start = boundaries[index] ?? 0;
              return (
                <tr key={start}>
                  <td className={cn(td, "whitespace-nowrap")}>
                    {periodName(period, start, boundaries[index + 1] ?? start, true)}
                  </td>
                  {named.length > 1
                    ? named.map(({ series }) => (
                        <td
                          className={cn(td, "text-right tabular-nums")}
                          key={series.slot ?? "other"}
                        >
                          {amount(measure, series.values[index] ?? 0)}
                        </td>
                      ))
                    : null}
                  <td className={cn(td, "text-right font-medium tabular-nums")}>
                    {amount(measure, total)}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </Card>
    </details>
  );
}
