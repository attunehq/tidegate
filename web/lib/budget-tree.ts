import { Schema } from "effect";
import {
  type BudgetDefinition,
  type BudgetState,
  type MeterDefinition,
  MeterId,
  type SpendRow,
  WindowLength,
} from "../../src/model.ts";
import { sameWindows } from "../../src/windows.ts";

// How the Budgets page lays out a tenant's budgets: by vendor, then by the meters they count, then
// as trees in which each budget sits under the narrowest budget that counts every reservation it
// counts. Every budget that counts a reservation must have room for it, so a budget under another
// is a narrower limit within it: on one app, say, on one environment, on bulk calls, or on each
// user. Budgets over several meters are grouped by those meters, under their vendor, or apart
// from every vendor's where they count several vendors' meters.

export interface BudgetNode {
  readonly budget: BudgetState;
  readonly children: readonly BudgetNode[];
  /** Where the budgets within it allow more together than it does. */
  readonly crowding: readonly Crowding[];
}

export interface MeterBudgets {
  /** The meters its budgets count, by id: one, or several for budgets in micro-dollars. */
  readonly meters: readonly MeterDefinition[];
  /** Its budgets that sit under no other, by id: those in units, then those in micro-dollars. */
  readonly roots: readonly BudgetNode[];
}

export interface VendorBudgets {
  /** The vendor whose meters they count, or null for budgets that count several vendors'. */
  readonly vendor: string | null;
  /** Its budgets over several of its meters first, by their meters, then each meter's. */
  readonly groups: readonly MeterBudgets[];
}

const sameLength = Schema.toEquivalence(WindowLength);

/**
 * Whether `broad` counts every reservation `narrow` counts, more coarsely, in the same terms: the
 * same meters, unit, and window length, every app or `narrow`'s own, every environment or
 * `narrow`'s own, a subset of `narrow`'s labels and of its split keys, and at least one fewer of
 * these. Budgets whose windows differ only in where they start still nest, since they limit spans
 * of the same length. A budget over other meters, or in another unit, is drawn apart, since its
 * limit can't be read against this one's.
 */
export function within(narrow: BudgetDefinition, broad: BudgetDefinition): boolean {
  const labels = Object.entries(broad.labels);
  return (
    meterKey(narrow) === meterKey(broad) &&
    narrow.unit === broad.unit &&
    sameLength(narrow.window.length, broad.window.length) &&
    (broad.app === null || broad.app === narrow.app) &&
    (broad.environment === null || broad.environment === narrow.environment) &&
    labels.every(([key, value]) => own(narrow.labels, key) === value) &&
    broad.splitBy.every((key) => narrow.splitBy.includes(key)) &&
    narrowness(broad) < narrowness(narrow)
  );
}

/**
 * Whether two budgets have the same windows: as long, and repeating from equivalent moments.
 * Ones that differ only in where they repeat from nest, but count different spans of time, so
 * their limits can't be compared span for span. A budget that hasn't started its windows has
 * none to share.
 */
export function aligned(a: BudgetState, b: BudgetState): boolean {
  const { length } = a.definition.window;
  return (
    a.anchor !== null &&
    b.anchor !== null &&
    sameLength(length, b.definition.window.length) &&
    sameWindows(length, a.anchor, b.anchor)
  );
}

/**
 * How many labels a budget requires and keys it splits by, one more if it is one app's, and one
 * more if it is one environment's.
 */
function narrowness(definition: BudgetDefinition): number {
  return (
    (definition.app === null ? 0 : 1) +
    (definition.environment === null ? 0 : 1) +
    Object.keys(definition.labels).length +
    definition.splitBy.length
  );
}

/** The meters a budget counts, as one key, the same for any budget over the same meters. */
function meterKey(definition: BudgetDefinition): string {
  return JSON.stringify([...definition.meters].sort(compare));
}

/**
 * Budgets by vendor, then by the meters they count, as trees: a budget sits under the narrowest
 * of the budgets it is `within`, the first by name, ignoring case, among equals. Budgets over several vendors'
 * meters come first, then each vendor's, by name; within a vendor, budgets over several of its
 * meters come first, then each meter's, by name, and siblings by name, ignoring case. Meters without budgets are
 * left out.
 */
export function byVendor(
  meters: readonly MeterDefinition[],
  budgets: readonly BudgetState[],
): VendorBudgets[] {
  // By name ignoring case, as Tidegate keeps names apart, then by id, so equals stay in one order.
  const sorted = [...budgets].sort(
    (a, b) =>
      compare(a.definition.name.toLowerCase(), b.definition.name.toLowerCase()) ||
      compare(a.definition.id, b.definition.id),
  );
  const parents = new Map<string, string>();
  for (const { definition } of sorted) {
    let parent: BudgetDefinition | undefined;
    for (const other of sorted) {
      if (!within(definition, other.definition)) continue;
      if (parent === undefined || narrowness(other.definition) > narrowness(parent)) {
        parent = other.definition;
      }
    }
    if (parent !== undefined) parents.set(definition.id, parent.id);
  }
  const node = (budget: BudgetState): BudgetNode => ({
    budget,
    children: sorted
      .filter((child) => parents.get(child.definition.id) === budget.definition.id)
      .map(node),
    crowding: crowding(budget, sorted),
  });

  const byId = new Map(meters.map((meter) => [meter.id, meter]));
  // Each group of meters, by key, with its root budgets: those in units first, then by id.
  const groups = new Map<string, { meters: MeterDefinition[]; roots: BudgetState[] }>();
  for (const budget of sorted) {
    if (parents.has(budget.definition.id)) continue;
    const key = meterKey(budget.definition);
    const group = groups.get(key) ?? {
      meters: [...budget.definition.meters].sort(compare).flatMap((id) => byId.get(id) ?? []),
      roots: [],
    };
    group.roots.push(budget);
    groups.set(key, group);
  }
  const vendors = new Map<string | null, MeterBudgets[]>();
  for (const { meters: counted, roots } of groups.values()) {
    if (counted.length === 0) continue;
    const named = new Set(counted.map((meter) => meter.vendor));
    const [only] = named;
    const vendor = named.size === 1 && only !== undefined ? only : null;
    const inUnits = (budget: BudgetState) => (budget.definition.unit === "units" ? 0 : 1);
    vendors.set(vendor, [
      ...(vendors.get(vendor) ?? []),
      { meters: counted, roots: roots.sort((a, b) => inUnits(a) - inUnits(b)).map(node) },
    ]);
  }
  const names = (group: MeterBudgets) => group.meters.map((meter) => meter.id);
  return [...vendors.entries()]
    .sort(([a], [b]) => (a === null ? -1 : b === null ? 1 : compare(a, b)))
    .map(([vendor, each]) => ({
      vendor,
      groups: each.sort(
        (a, b) =>
          Number(a.meters.length === 1) - Number(b.meters.length === 1) ||
          compareGroups(names(a), names(b)),
      ),
    }));
}

/**
 * Which meters each group is where a link to a meter's budgets lands: the narrowest group that
 * counts the meter, its own where it has one, the first on the page among equals.
 */
export function meterAnchors(vendors: readonly VendorBudgets[]): Map<MeterBudgets, string[]> {
  const groups = vendors
    .flatMap((vendor) => vendor.groups)
    .toSorted((a, b) => a.meters.length - b.meters.length);
  const anchored = new Map<string, MeterBudgets>();
  for (const group of groups) {
    for (const meter of group.meters) {
      if (!anchored.has(meter.id)) anchored.set(meter.id, group);
    }
  }
  const result = new Map<MeterBudgets, string[]>();
  for (const [meter, group] of anchored) result.set(group, [...(result.get(group) ?? []), meter]);
  return result;
}

/** What a vendor's section spent in a span: in dollars, and whether some of it had no price. */
export interface SectionSpend {
  readonly microdollars: number;
  /** Whether some of it was reserved while its meter had no price, which the dollars leave out. */
  readonly unpriced: boolean;
}

/**
 * The meters whose spend a section adds up: a vendor's, every one of its meters, budgeted or not,
 * as its spend on the Spend page counts them; across vendors, the meters its budgets count.
 */
export function sectionMeters(
  section: VendorBudgets,
  meters: readonly MeterDefinition[],
): MeterId[] {
  const ids =
    section.vendor === null
      ? section.groups.flatMap((group) => group.meters.map((meter) => meter.id))
      : meters.filter((meter) => meter.vendor === section.vendor).map((meter) => meter.id);
  return [...new Set(ids)].sort(compare).map((id) => MeterId.make(id));
}

/** What each section, by its vendor, spent of `rows`, each row a meter's, on `sectionMeters`. */
export function sectionSpend(
  sections: readonly VendorBudgets[],
  meters: readonly MeterDefinition[],
  rows: readonly SpendRow[],
): Map<string | null, SectionSpend> {
  const result = new Map<string | null, SectionSpend>();
  for (const section of sections) {
    const counted = new Set(sectionMeters(section, meters));
    let microdollars = 0;
    let unpriced = false;
    for (const row of rows) {
      if (!counted.has(row.meter)) continue;
      microdollars += row.microdollars;
      if (row.unpriced > 0) unpriced = true;
    }
    result.set(section.vendor, { microdollars, unpriced });
  }
  return result;
}

/** By their first names, then their next, and so on; a group that runs out first goes first. */
function compareGroups(a: readonly string[], b: readonly string[]): number {
  for (let index = 0; index < Math.min(a.length, b.length); index += 1) {
    const order = compare(a[index] ?? "", b[index] ?? "");
    if (order !== 0) return order;
  }
  return a.length - b.length;
}

/**
 * What narrower budgets each count one value of: one app, one environment, or one value of a
 * label, by its key.
 */
export type Dimension =
  | { readonly _tag: "App" }
  | { readonly _tag: "Environment" }
  | { readonly _tag: "Label"; readonly key: string };

/**
 * Narrower budgets, each for one app, for one environment, or on one value of a label, that allow
 * more together than the one above.
 */
export interface Crowding {
  readonly each: Dimension;
  /** The apps, environments, or the label's values they count, by name. */
  readonly values: readonly string[];
  /** Their limits added up, a value's tightest where two budgets count the same one. */
  readonly together: bigint;
  /** The limit of the budget above them. */
  readonly limit: number;
}

/**
 * Where the budgets within `broad`, of all `budgets`, allow more together than it does: those
 * with its windows that each add one thing, either an app, an environment, or a label for the
 * same key, which it doesn't split by, and split no further, so they count apart what it counts
 * together. Past its limit they compete for it, and what one uses the others can't; a lone one
 * past it never refuses anything. Every budget within it counts, wherever the page draws it,
 * since a budget is drawn under only one of the budgets it is within. Apps come first, then
 * environments, then labels by key.
 */
export function crowding(broad: BudgetState, budgets: readonly BudgetState[]): Crowding[] {
  const { definition } = broad;
  // By app, by environment, and by label key, then value: the tightest limit on each, since
  // every budget on it applies.
  const apps = new Map<string, number>();
  const environments = new Map<string, number>();
  const labels = new Map<string, Map<string, number>>();
  const tighten = (limits: Map<string, number>, value: string, limit: number) =>
    limits.set(value, Math.min(limits.get(value) ?? limit, limit));
  for (const budget of budgets) {
    const narrow = budget.definition;
    if (!within(narrow, definition) || !aligned(budget, broad)) continue;
    if (narrow.splitBy.length !== definition.splitBy.length) continue;
    const app = definition.app === null ? narrow.app : null;
    const environment = definition.environment === null ? narrow.environment : null;
    const added = Object.entries(narrow.labels).filter(
      ([key]) => own(definition.labels, key) === undefined,
    );
    // Only those that add exactly one thing count one value of a dimension.
    if ((app === null ? 0 : 1) + (environment === null ? 0 : 1) + added.length !== 1) continue;
    const [label] = added;
    if (app !== null) {
      tighten(apps, app, narrow.limit);
    } else if (environment !== null) {
      tighten(environments, environment, narrow.limit);
    } else if (label !== undefined) {
      const [key, value] = label;
      // Each value of a key it splits by has a limit of its own above, not a share of one.
      if (definition.splitBy.includes(key)) continue;
      const limits = labels.get(key) ?? new Map<string, number>();
      labels.set(key, tighten(limits, value, narrow.limit));
    }
  }
  const groups: Array<[Dimension, Map<string, number>]> = [
    [{ _tag: "App" }, apps],
    [{ _tag: "Environment" }, environments],
    ...[...labels.entries()]
      .sort(([a], [b]) => compare(a, b))
      .map(([key, limits]): [Dimension, Map<string, number>] => [{ _tag: "Label", key }, limits]),
  ];
  const result: Crowding[] = [];
  for (const [each, limits] of groups) {
    // Exact, however many there are: each limit is a safe integer, but their sum may not be.
    const together = [...limits.values()].reduce((sum, limit) => sum + BigInt(limit), 0n);
    if (together <= BigInt(definition.limit)) continue;
    result.push({
      each,
      values: [...limits.keys()].sort(compare),
      together,
      limit: definition.limit,
    });
  }
  return result;
}

/** A record's own value for a key, never one every object inherits, such as `constructor`. */
function own<V>(record: Readonly<Record<string, V>>, key: string): V | undefined {
  return Object.hasOwn(record, key) ? record[key] : undefined;
}

function compare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}
