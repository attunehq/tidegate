import { Effect, Schema, SchemaGetter } from "effect";

// The values Tidegate's API carries. Inputs are decoded once where they enter, and the request
// types are branded, so the ledger can only be handed values that went through these schemas.
// Value rules (lengths, patterns, bounds) live only here; the tables check structure, not values.

/** A caller-chosen key: a meter, budget, app, or reservation id, an environment, or a label key. */
const Key = (maxLength: number) =>
  Schema.String.check(Schema.isPattern(/^[A-Za-z0-9._:-]+$/), Schema.isBetweenLength(1, maxLength));

const Id = Key(128);

export const BudgetId = Id.pipe(Schema.brand("BudgetId"));
export type BudgetId = typeof BudgetId.Type;

export const MeterId = Id.pipe(Schema.brand("MeterId"));
export type MeterId = typeof MeterId.Type;

export const AppId = Id.pipe(Schema.brand("AppId"));
export type AppId = typeof AppId.Type;

/**
 * The app a key or a budget belongs to, or null for none, which makes it organization-wide.
 * Absent decodes as null, so a request that names no app, and a history row written before apps,
 * read as organization-wide.
 */
const InApp = Schema.NullOr(AppId).pipe(Schema.withDecodingDefaultKey(Effect.succeed(null)));

/**
 * Where a service runs, such as `production`, `staging`, or `development`. A key spends in one,
 * fixed when it is created, and every reservation it makes is in it. An environment is only its
 * name: the tenant's are the ones its keys, budgets, and reservations name, and `production`.
 */
export const EnvironmentId = Key(64).pipe(Schema.brand("EnvironmentId"));
export type EnvironmentId = typeof EnvironmentId.Type;

/** The environment of a key created without one, and of every key and reservation made before environments. */
export const DEFAULT_ENVIRONMENT = EnvironmentId.make("production");

/**
 * The environment a key spends in. Absent decodes as the default, so a request that names none,
 * and a history row written before environments, read as production.
 */
const InEnvironment = EnvironmentId.pipe(
  Schema.withDecodingDefaultKey(Effect.succeed(DEFAULT_ENVIRONMENT)),
);

/**
 * The environment a budget counts, or null for every environment. Absent decodes as null, so a
 * request that names none, and a history row written before environments, count every one.
 */
const ForEnvironment = Schema.NullOr(EnvironmentId).pipe(
  Schema.withDecodingDefaultKey(Effect.succeed(null)),
);

/**
 * An organization's id. Each organization is one tenant. Those made before Tidegate kept its own
 * were Clerk's, and kept their ids, which have the same form.
 */
export const TenantId = Schema.String.check(
  Schema.isPattern(/^org_[A-Za-z0-9]+$/),
  Schema.isMaxLength(64),
).pipe(Schema.brand("TenantId"));
export type TenantId = typeof TenantId.Type;

/** An organization's name, as people see it. */
export const OrganizationName = Schema.String.check(
  Schema.isPattern(/\S/),
  Schema.isBetweenLength(1, 100),
);

/**
 * A person's id. Those who signed in before Tidegate kept its own people were Clerk users, and
 * kept their Clerk user ids, so the history still names them; ids since have the same form.
 */
export const PersonId = Schema.String.check(
  Schema.isPattern(/^user_[A-Za-z0-9]+$/),
  Schema.isMaxLength(64),
).pipe(Schema.brand("PersonId"));
export type PersonId = typeof PersonId.Type;

/**
 * An email address, in lower case, as people are added by and Google names them: the plain ASCII
 * address alone (a dot-atom of at most 64 characters, `@`, and a domain of letter-digit-hyphen
 * labels with at least one dot), with no name, brackets, quotes, or comments. Only its form is
 * checked: Google says whether a person holds it, when they sign in. It is the rule for an address
 * someone gives now: one on file may be older than the rule, and is read as a string.
 */
export const Email = Schema.String.check(
  Schema.isPattern(
    /^[a-z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[a-z0-9!#$%&'*+/=?^_`{|}~-]+)*@(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/,
    { message: "Enter a plain email address, such as ada@example.com" },
  ),
  Schema.isPattern(/^[^@]{1,64}@/, {
    message: "Enter a plain email address, such as ada@example.com",
  }),
  Schema.isMaxLength(254, { message: "Enter a plain email address, such as ada@example.com" }),
);

/**
 * A GitHub login, in lower case, as an admin names the account of a person to add: 1 to 39
 * letters, digits, and hyphens. GitHub says whose account it is when they are added, and Tidegate
 * keeps the account by its id from then on, which no rename changes.
 */
export const GitHubLogin = Schema.String.check(
  Schema.isPattern(/^[a-z0-9-]{1,39}$/, { message: "Enter a GitHub username, such as ada" }),
);

/** The domain of GitHub's no-reply addresses, `<id>+<login>@users.noreply.github.com`. */
const NOREPLY = /^\d+\+([a-z0-9-]{1,39})@users\.noreply\.github\.com$/;

/**
 * The GitHub login in `email`, if it is a GitHub account's no-reply address: the email of a
 * person added by, or made from, their GitHub account, which Tidegate keeps current with the
 * account's login each time they sign in with it.
 */
export function githubLoginOf(email: string): string | null {
  return NOREPLY.exec(email)?.[1] ?? null;
}

/** A person's role in an organization: an admin manages it, and a member only reads. */
export const PersonRole = Schema.Literals(["admin", "member"]);
export type PersonRole = typeof PersonRole.Type;

/** A person in an organization, with their role there. */
export const Member = Schema.Struct({
  person: PersonId,
  /** Their email, as it is on file: one recorded under an older rule is still listed. */
  email: Schema.String,
  /**
   * Their name, as their latest sign-in gave it (or GitHub, when added by their GitHub login), or
   * null until then.
   */
  name: Schema.NullOr(Schema.String),
  role: PersonRole,
});
export type Member = typeof Member.Type;

/**
 * A person an admin added, and whether Tidegate mailed them that it did: not when it sends no
 * mail, when they were a member already, or when their mailbox, or the admin, has had the day's
 * invitation mail.
 */
export const AddedMember = Schema.Struct({ ...Member.fields, mailed: Schema.Boolean });
export type AddedMember = typeof AddedMember.Type;

/**
 * Adds a person to an organization, whether or not they have signed in yet: by their email, which
 * they sign in with the Google account of, or by their GitHub account's login, which they sign in
 * with. `mail`, true unless given, says whether Tidegate mails a person added by email that they
 * were, where it sends mail; false when the admin tells them themselves. A person added by GitHub
 * login is never mailed: Tidegate has no address of theirs it can trust.
 */
export const MemberRequest = Schema.Union([
  Schema.Struct({
    email: Email,
    role: PersonRole,
    mail: Schema.optionalKey(Schema.Boolean),
  }),
  Schema.Struct({
    github: GitHubLogin,
    role: PersonRole,
    mail: Schema.optionalKey(Schema.Boolean),
  }),
]).pipe(Schema.brand("MemberRequest"));
export type MemberRequest = typeof MemberRequest.Type;

/** What a membership is, as its history records it. */
const MemberDescription = Schema.Struct({
  person: Schema.String,
  email: Schema.String,
  role: PersonRole,
});

/**
 * A provider a person signs in with. Google signs in anyone an organization added by email;
 * GitHub signs in someone an organization added by their GitHub login, or who linked their GitHub
 * account from a signed-in session.
 */
export const SignInProvider = Schema.Literals(["google", "github"]);
export type SignInProvider = typeof SignInProvider.Type;

/** The providers this Tidegate signs people in with: Google always, GitHub when configured. */
export const SignInProviders = Schema.Struct({ providers: Schema.Array(SignInProvider) });
export type SignInProviders = typeof SignInProviders.Type;

/** Where to send the person to link an account: the provider's page, which comes back to Tidegate. */
export const LinkStart = Schema.Struct({ url: Schema.String });
export type LinkStart = typeof LinkStart.Type;

/**
 * The person a session is for, with the providers they can sign in with, and the organizations
 * they are in, with their role in each.
 */
export const Account = Schema.Struct({
  person: Schema.Struct({
    id: PersonId,
    /** Their email, as it is on file. */
    email: Schema.String,
    name: Schema.NullOr(Schema.String),
    providers: Schema.Array(SignInProvider),
  }),
  organizations: Schema.Array(
    Schema.Struct({ id: TenantId, name: OrganizationName, role: PersonRole }),
  ),
});
export type Account = typeof Account.Type;

/**
 * What a caller may do in an organization (`crates/domain/src/access.rs`): read its definitions
 * and spend; spend (reserve and settle); define apps, meters, prices, and budgets; audit (read its
 * keys, members, and history); manage keys; manage members; and leave it.
 */
export const Capability = Schema.Literals([
  "read",
  "spend",
  "define",
  "audit",
  "keys",
  "members",
  "leave",
]);
export type Capability = typeof Capability.Type;

/** What the caller may do in the organization: each capability their role there allows. */
export const Access = Schema.Struct({ capabilities: Schema.Array(Capability) });
export type Access = typeof Access.Type;

// The bounds below keep every window boundary an exact integer within the dates JavaScript
// represents: anchors before the year 10000, and window lengths of at most a century.
const latest = Date.UTC(9999, 11, 31, 23, 59, 59, 999);
const century = 100 * 366 * 24 * 60 * 60 * 1000;

/** Epoch milliseconds. */
export const Timestamp = Schema.Natural.check(Schema.isLessThanOrEqualTo(latest));

/** An agent's grant's id, which Tidegate chooses when a person lets an agent in. */
export const GrantId = Schema.String.check(
  Schema.isPattern(/^grant_[A-Za-z0-9]+$/),
  Schema.isMaxLength(64),
).pipe(Schema.brand("GrantId"));
export type GrantId = typeof GrantId.Type;

/**
 * An agent the person connected to Tidegate, in the one organization they let it into: the name
 * it registered with, when they let it in, and when it stops working unless it refreshes its
 * tokens first, which it does as it works (30 days from its last refresh).
 */
export const ConnectedAgent = Schema.Struct({
  id: GrantId,
  name: Schema.String,
  organization: Schema.Struct({ id: TenantId, name: OrganizationName }),
  createdAt: Timestamp,
  expiresAt: Timestamp,
});
export type ConnectedAgent = typeof ConnectedAgent.Type;

/** One of a budget's windows: from `start` up to, not including, `end`, in epoch milliseconds. */
export const Window = Schema.Struct({ start: Schema.Number, end: Schema.Number });
export type Window = typeof Window.Type;

/** A count of a meter's own units: tokens, credits, calls, or micro-dollars. */
export const Quantity = Schema.Natural.pipe(Schema.brand("Quantity"));
export type Quantity = typeof Quantity.Type;

/** The most labels one reservation carries, and so the most label keys a spend filter names. */
export const MAX_LABELS = 16;

/** Labels on a reservation, such as `member` or `job`, that budgets can match. */
export const Labels = Schema.Record(
  Key(64),
  Schema.String.check(Schema.isBetweenLength(1, 256)),
).check(Schema.isMaxProperties(MAX_LABELS));
export type Labels = typeof Labels.Type;

/** Label keys whose values a budget counts apart, such as `member` for a cap per member. */
export const SplitKeys = Schema.Array(Key(64)).check(Schema.isMaxLength(4), Schema.isUnique());

/** Quantities by meter id. One reservation may charge several meters at once. */
export const Quantities = Schema.Record(Id, Quantity).check(Schema.isBetweenProperties(1, 16));
export type Quantities = typeof Quantities.Type;

/** How long each of a budget's windows lasts. */
export const WindowLength = Schema.Union([
  Schema.TaggedStruct("Months", {
    count: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 1200 })),
  }),
  Schema.TaggedStruct("Duration", {
    milliseconds: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: century })),
  }),
]);
export type WindowLength = typeof WindowLength.Type;

/**
 * One of the tenant's apps: a service or product whose spend is counted apart. A key may belong
 * to one, and every reservation the key makes is then that app's.
 */
export const AppDefinition = Schema.Struct({ id: AppId }).pipe(Schema.brand("AppDefinition"));
export type AppDefinition = typeof AppDefinition.Type;

export const MeterDefinition = Schema.Struct({
  id: Id,
  /** The vendor that charges for this meter, such as `openai`. */
  vendor: Schema.String.check(Schema.isBetweenLength(1, 64)),
  /** The vendor's own name for what this meter counts, used to match the vendor's usage reports. */
  vendorMeter: Schema.String.check(Schema.isBetweenLength(1, 128)),
}).pipe(Schema.brand("MeterDefinition"));
export type MeterDefinition = typeof MeterDefinition.Type;

/** The most meters a price's tiers add up. */
export const MAX_TIER_METERS = 16;

/** The most steps a price's tiers have. */
export const MAX_TIER_STEPS = 8;

/**
 * One step of a price's tiers: from a request's total of `from` on the tiers' meters, every unit
 * costs `microdollars` for every `units`. `from` is at least 1, so a request of none pays the
 * ordinary rate.
 */
export const TierStep = Schema.Struct({
  from: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: Number.MAX_SAFE_INTEGER })),
  microdollars: Schema.Natural,
  units: Schema.Int.check(Schema.isGreaterThanOrEqualTo(1)),
});
export type TierStep = typeof TierStep.Type;

/**
 * A price's tiers: higher rates for a large request, such as a long prompt. A request pays the
 * rate of the last step whose `from` its quantities on `over` add up to, for every unit of the
 * meter priced, or the price's ordinary rate if it reaches none: the whole request at one rate, as
 * model providers bill a long prompt.
 */
export const Tiers = Schema.Struct({
  /**
   * The meters whose quantities in one request add up to the total each step compares with, such
   * as a model's input and cache tokens. They need not include the meter priced. 1 to 16, each
   * once; the server keeps them in id order.
   */
  over: Schema.Array(MeterId).check(Schema.isBetweenLength(1, MAX_TIER_METERS), Schema.isUnique()),
  /** The steps, each starting above the last: 1 to 8. */
  steps: Schema.Array(TierStep).check(
    Schema.isBetweenLength(1, MAX_TIER_STEPS),
    Schema.makeFilter<ReadonlyArray<TierStep>>(
      (steps) =>
        steps.every((step, index) => {
          const before = steps[index - 1];
          return before === undefined || before.from < step.from;
        }) || "each step must start higher than the previous one",
    ),
  ),
});
export type Tiers = typeof Tiers.Type;

/**
 * What a meter's units cost, from a moment on: `microdollars` for every `units` of them, as
 * vendors quote "$2.50 per million tokens". A price lasts until the meter's next one starts.
 */
export const Price = Schema.Struct({
  meter: MeterId,
  startsAt: Timestamp,
  /** The cost of `units` of the meter's units, in micro-dollars (millionths of a dollar). */
  microdollars: Schema.Natural,
  /** How many units cost `microdollars`, so a unit may cost less than a micro-dollar. */
  units: Schema.Int.check(Schema.isGreaterThanOrEqualTo(1)),
  /**
   * Higher rates for a large request, or null for none, so every request pays the ordinary rate.
   * Absent decodes as null, so a request that sets none, and a history row written before tiers,
   * read as none.
   */
  tiers: Schema.NullOr(Tiers).pipe(Schema.withDecodingDefaultKey(Effect.succeed(null))),
}).pipe(Schema.brand("Price"));
export type Price = typeof Price.Type;

/**
 * A price in effect for one of the organization's meters, as it lists them: one of its own, or a
 * list price, which Tidegate sets for a default meter until the first of the organization's own
 * prices for it starts.
 */
export const EffectivePrice = Schema.Struct({
  meter: MeterId,
  startsAt: Timestamp,
  /** The cost of `units` of the meter's units, in micro-dollars (millionths of a dollar). */
  microdollars: Schema.Natural,
  /** How many units cost `microdollars`, so a unit may cost less than a micro-dollar. */
  units: Schema.Int.check(Schema.isGreaterThanOrEqualTo(1)),
  /** Its higher rates for a large request, as a price's `tiers`: null for none. */
  tiers: Schema.NullOr(Tiers),
  /**
   * Whether it is Tidegate's list price rather than the organization's own. A list price can't be
   * removed; a price of the organization's own, from any moment, takes over from it.
   */
  listPrice: Schema.Boolean,
}).pipe(Schema.brand("EffectivePrice"));
export type EffectivePrice = typeof EffectivePrice.Type;

/**
 * What a budget's limit and spend are counted in: its one meter's own units, or micro-dollars,
 * each reservation at its meters' prices when it was made.
 */
export const BudgetUnit = Schema.Literals(["units", "microdollars"]);
export type BudgetUnit = typeof BudgetUnit.Type;

/** The most meters one budget counts. */
export const MAX_BUDGET_METERS = 100;

/** What every budget is, whatever it counts. */
const budgetScope = {
  /** The most spend each window may hold, in the budget's unit. */
  limit: Quantity,
  /**
   * The budget counts only the reservations this app's keys make. Null counts every reservation,
   * whichever app's key made it, or a key without one.
   */
  app: InApp,
  /**
   * The budget counts only the reservations made in this environment, by keys for it. Null counts
   * every environment's.
   */
  environment: ForEnvironment,
  /** The budget counts only reservations that carry every one of these labels. */
  labels: Labels,
  /** Counted apart for each value of these labels; a reservation without one of them is not counted. */
  splitBy: SplitKeys,
  window: Schema.Struct({
    length: WindowLength,
    /** The start of one window; the rest repeat back to back from it in both directions. Null starts the first window at the budget's first reservation. */
    anchor: Schema.NullOr(Timestamp),
  }),
};

/**
 * A budget's name, as people see it, such as `OpenAI – monthly`: 1 to 128 characters, on one line,
 * with no whitespace at either end. No two budgets in effect (not archived) share one, ignoring
 * case. Unlike its id, it can change. Every id is a name, as a budget defined by its id alone is
 * named by it.
 */
export const BudgetName = Schema.String.check(
  Schema.isPattern(/^\S(?:[^\n\r\u2028\u2029]*\S)?$/),
  Schema.isBetweenLength(1, 128),
);

/** The meters a budget counts, by id: 1 to 100, each once. */
const BudgetMeters = Schema.Array(MeterId).check(
  Schema.isBetweenLength(1, MAX_BUDGET_METERS),
  Schema.isUnique(),
);

export const BudgetDefinition = Schema.Struct({
  /** What paths, refusals, alerts, and the history name it by, fixed for its life. */
  id: BudgetId,
  /** Its name, as people see it. It can change. */
  name: BudgetName,
  /**
   * The meters whose spend it counts, by id. A budget in units counts exactly one, since units of
   * different meters don't add up; one in micro-dollars counts any number, at their prices.
   */
  meters: BudgetMeters,
  unit: BudgetUnit,
  ...budgetScope,
})
  .check(
    Schema.makeFilter(
      (budget) =>
        budget.unit === "microdollars" ||
        budget.meters.length === 1 ||
        "a budget in units counts exactly one meter; count several in micro-dollars",
    ),
  )
  .pipe(Schema.brand("BudgetDefinition"));
export type BudgetDefinition = typeof BudgetDefinition.Type;

/**
 * A budget as the history recorded one before budgets had names: named by its id.
 */
const UnnamedBudget = Schema.Struct({
  id: BudgetId,
  meters: BudgetMeters,
  unit: BudgetUnit,
  ...budgetScope,
}).pipe(
  Schema.decodeTo(BudgetDefinition, {
    decode: SchemaGetter.transform((budget) => ({ ...budget, name: budget.id })),
    // A definition always encodes as one of today, `RecordedBudget`'s first member, so this way
    // back is never taken.
    encode: SchemaGetter.forbidden(() => "a budget encodes with its name"),
  }),
);

/** What a budget with one `meter`, as clients defined one before budgets could be in micro-dollars, holds. */
const singleMeterFields = { id: BudgetId, meter: MeterId, ...budgetScope };

/**
 * A budget as it was defined before budgets could count several meters or be in micro-dollars:
 * one meter, in its units, named by its id. The history recorded budgets so then.
 */
const SingleMeterBudget = Schema.Struct(singleMeterFields).pipe(
  Schema.decodeTo(BudgetDefinition, {
    decode: SchemaGetter.transform(({ meter, ...rest }) => ({
      ...rest,
      name: rest.id,
      meters: [meter],
      unit: "units" as const,
    })),
    // A definition always encodes as one of today, `RecordedBudget`'s first member, so this way
    // back is never taken.
    encode: SchemaGetter.forbidden(() => "a budget encodes with its meters and unit"),
  }),
);

/**
 * A budget as the history records it: as defined today; as the history recorded one before
 * budgets had names, which is named by its id; or with one `meter`, as before budgets could be in
 * micro-dollars, which is that meter's, in its units. It always encodes as today's.
 */
export const RecordedBudget = Schema.Union([BudgetDefinition, UnnamedBudget, SingleMeterBudget]);

/**
 * A request to define a budget: what it counts, with a `name`, an `id`, or both. A budget defined
 * by its name alone gets an id Tidegate chooses; one defined by its id alone is named by its id.
 * Defining the same budget again returns it: by its id, if the request has one, else the budget
 * in effect with its name, ignoring case.
 */
export const NewBudgetFields = Schema.Struct({
  /** The id it asks for. Absent, Tidegate chooses one. */
  id: Schema.optionalKey(BudgetId),
  /** Its name, as people see it. Absent, it is named by its id. */
  name: Schema.optionalKey(BudgetName),
  meters: BudgetMeters,
  unit: BudgetUnit,
  ...budgetScope,
}).check(
  Schema.makeFilter(
    (budget) =>
      budget.unit === "microdollars" ||
      budget.meters.length === 1 ||
      "a budget in units counts exactly one meter; count several in micro-dollars",
  ),
  Schema.makeFilter(
    (budget) =>
      budget.id !== undefined ||
      budget.name !== undefined ||
      "a budget needs a `name`, an `id`, or both",
  ),
);
export type NewBudgetFields = typeof NewBudgetFields.Type;

/**
 * A request to define a budget, as today's fields, or, as clients sent before budgets could be in
 * micro-dollars, with one `meter` and an `id`, which is that meter's, in its units, named by its
 * id. It always encodes as today's.
 */
export const NewBudget = Schema.Union([
  NewBudgetFields,
  Schema.Struct(singleMeterFields).pipe(
    Schema.decodeTo(NewBudgetFields, {
      decode: SchemaGetter.transform(({ meter, ...rest }) => ({
        ...rest,
        meters: [meter],
        unit: "units" as const,
      })),
      // A request always encodes as today's, `NewBudget`'s first member, so this way back is
      // never taken.
      encode: SchemaGetter.forbidden(() => "a budget encodes with its meters and unit"),
    }),
  ),
]);
export type NewBudget = typeof NewBudget.Type;

export const ReserveRequest = Schema.Struct({
  /** Chosen by the caller, so a retried reserve finds the reservation it already made. */
  id: Id,
  quantities: Quantities,
  labels: Labels,
}).pipe(Schema.brand("ReserveRequest"));
export type ReserveRequest = typeof ReserveRequest.Type;

export const SettleRequest = Schema.Struct({
  id: Id,
  /** The actual quantities, for exactly the meters the reservation charged. */
  quantities: Quantities,
}).pipe(Schema.brand("SettleRequest"));
export type SettleRequest = typeof SettleRequest.Type;

/** A granted reservation. */
export const Reservation = Schema.Struct({ id: Schema.String, reservedAt: Timestamp });

/** A settled reservation. */
export const Settlement = Schema.Struct({ id: Schema.String, settledAt: Timestamp });

/** The values of a budget's split labels, by key. Empty for a budget that does not split. */
export const Split = Schema.Record(Schema.String, Schema.String);
export type Split = typeof Split.Type;

/**
 * Whether a budget is in effect: active; frozen, refusing every reservation it counts; or
 * archived, out of effect, counting nothing.
 */
export const BudgetStatus = Schema.Literals(["active", "frozen", "archived"]);
export type BudgetStatus = typeof BudgetStatus.Type;

/**
 * What a budget alert watches: spend that reached a percent of the limit, or spend on pace to
 * reach it before the window resets.
 */
export const AlertKind = Schema.Literals(["spent", "pace"]);
export type AlertKind = typeof AlertKind.Type;

/** One of a budget's alerts: it fires at `percent` of the limit, 1 to 1000. */
export const Alert = Schema.Struct({
  kind: AlertKind,
  percent: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 1000 })),
});
export type Alert = typeof Alert.Type;

/** The most alerts one budget has. */
export const MAX_ALERTS = 10;

/**
 * A budget's alerts, each once, at most `MAX_ALERTS`. The server keeps them sorted, spent before
 * pace, each by percent, and refuses a set that repeats one. A budget whose windows are shorter
 * than a day has none.
 */
export const AlertSet = Schema.Array(Alert).check(Schema.isMaxLength(MAX_ALERTS));
export type AlertSet = typeof AlertSet.Type;

/** The alerts a budget is defined with, when its windows are a day or longer. */
export const DEFAULT_ALERTS: AlertSet = [
  { kind: "spent", percent: 100 },
  { kind: "pace", percent: 100 },
];

/** The shortest window a budget with alerts may have: a day, in milliseconds. */
export const SHORTEST_ALERTED_WINDOW_MS = 24 * 60 * 60 * 1000;

/**
 * A member's own budget alerts: their `setting` (true or false as they chose, or null for their
 * role's default: on for an admin, unless the organization has a confirmed alert address, and off
 * for a member), and whether alerts are `emailed` to them now, which also needs them to have
 * signed in and the deployment to send mail.
 */
export const AlertPreference = Schema.Struct({
  setting: Schema.NullOr(Schema.Boolean),
  emailed: Schema.Boolean,
});
export type AlertPreference = typeof AlertPreference.Type;

/**
 * The organization's alert address, such as a team's list, which its budget alerts are mailed to
 * once someone there confirms it from the link mailed to it; null for none.
 */
export const AlertAddress = Schema.Struct({
  address: Schema.NullOr(Email),
  confirmed: Schema.Boolean,
});
export type AlertAddress = typeof AlertAddress.Type;

/** An alert address, confirmed: the organization's name, and the address. */
export const ConfirmedAlertAddress = Schema.Struct({
  organization: OrganizationName,
  address: Email,
});
export type ConfirmedAlertAddress = typeof ConfirmedAlertAddress.Type;

/**
 * What this deployment offers: whether it sends mail, which budget alerts and alert addresses
 * need; whether it posts to Slack, which Slack channels need; and its GitHub App, if it has one.
 */
export const Features = Schema.Struct({
  mail: Schema.Boolean,
  slack: Schema.Boolean,
  /**
   * The slug of the deployment's GitHub App, which meters and enforces GitHub Actions minutes
   * (`https://github.com/apps/{slug}` installs it), or null when it has none.
   */
  githubApp: Schema.NullOr(Schema.String),
});
export type Features = typeof Features.Type;

/** A Slack workspace's or channel's id, as Slack writes it: 1 to 32 capital letters and digits. */
const SlackId = Schema.String.check(Schema.isPattern(/^[A-Z0-9]+$/), Schema.isBetweenLength(1, 32));

export const SlackWorkspaceId = SlackId.pipe(Schema.brand("SlackWorkspaceId"));
export type SlackWorkspaceId = typeof SlackWorkspaceId.Type;

export const SlackChannelId = SlackId.pipe(Schema.brand("SlackChannelId"));
export type SlackChannelId = typeof SlackChannelId.Type;

/** The most budgets, and the most apps, one Slack channel names. */
export const MAX_CHANNEL_CHOICES = 100;

/**
 * Which budgets' alerts a Slack channel gets: every budget's, those defined later included; the
 * chosen budgets' and those of every budget of the chosen apps; or none, for a channel that gets
 * only access changes. The server keeps each list in id order and refuses one that repeats an id.
 * A chosen budget or app that is removed leaves the choice with it; a choice left with none
 * (unlike `None`, which an admin chose) means the channel lost what it was set to get.
 */
export const ChannelAlerts = Schema.Union([
  Schema.TaggedStruct("All", {}),
  Schema.TaggedStruct("Chosen", {
    budgets: Schema.Array(BudgetId).check(Schema.isMaxLength(MAX_CHANNEL_CHOICES)),
    apps: Schema.Array(AppId).check(Schema.isMaxLength(MAX_CHANNEL_CHOICES)),
  }),
  Schema.TaggedStruct("None", {}),
]);
export type ChannelAlerts = typeof ChannelAlerts.Type;

/**
 * What a Slack channel gets: which budgets' alerts, and whether the organization's access changes
 * (a post as a person is added, joins, changes role, leaves, or is removed, and as an API key is
 * created or revoked). It gets one or both: no budget's alerts with access changes off is
 * refused. The body that starts adding a channel, and the one that changes what a channel gets.
 */
export const ChannelPosts = Schema.Struct({
  alerts: ChannelAlerts,
  accessChanges: Schema.Boolean,
}).check(
  Schema.makeFilter(
    (posts) =>
      posts.alerts._tag !== "None" ||
      posts.accessChanges ||
      "a channel gets budget alerts, access changes, or both",
  ),
);
export type ChannelPosts = typeof ChannelPosts.Type;

/**
 * Why Slack stopped taking a channel's posts, so none is posted there until an admin adds it
 * again: it was archived, it is gone, the app was removed from the workspace, or the workspace
 * forbids the post.
 */
export const SlackProblem = Schema.Literals([
  "archived",
  "channel_not_found",
  "removed",
  "prohibited",
]);
export type SlackProblem = typeof SlackProblem.Type;

/**
 * A Slack channel an organization's budget alerts or access changes are posted to. Its webhook is
 * never shown.
 */
export const SlackChannel = Schema.Struct({
  workspaceId: SlackWorkspaceId,
  /** The workspace's name, as Slack named it when the channel was added. */
  workspace: Schema.String,
  channelId: SlackChannelId,
  /** The channel's name, such as `#sre`, as Slack named it when it was added. */
  channel: Schema.String,
  alerts: ChannelAlerts,
  /** Whether it gets the organization's access changes. */
  accessChanges: Schema.Boolean,
  addedAt: Timestamp,
  /** Why Slack stopped taking its posts, or null while it takes them. */
  problem: Schema.NullOr(SlackProblem),
});
export type SlackChannel = typeof SlackChannel.Type;

/** Where to send the admin to choose a channel at Slack. */
export const SlackInstallStart = Schema.Struct({ url: Schema.String });
export type SlackInstallStart = typeof SlackInstallStart.Type;

/**
 * The most splits one answer holds the spend of, over all of its budgets. One with more budgets
 * than this holds each one's highest.
 */
export const MAX_SPLITS = 1_000;

export const BudgetState = Schema.Struct({
  /** The definition, with the budget's current limit. */
  definition: BudgetDefinition,
  status: BudgetStatus,
  /** Its alerts. */
  alerts: AlertSet,
  /** The window that holds the present, or null before the budget's first reservation. */
  window: Schema.NullOr(Window),
  /**
   * Where its windows repeat from: the definition's anchor, else its first reservation, or null
   * before that. Budgets with the same anchor and window length have the same windows.
   */
  anchor: Schema.NullOr(Timestamp),
  /**
   * The limit in micro-dollars: a budget in micro-dollars' own, or a budget in units' cost at its
   * meter's price now, or null if the meter has no price now.
   */
  limitMicrodollars: Schema.NullOr(Schema.Number),
  /**
   * Spend in that window, for the splits that spent the most: every split that has any, up to
   * `MAX_SPLITS` in one answer. A list takes each budget's highest, then each one's second, and so
   * on, so it leaves none out while they all fit, and always has each budget's highest. Compare
   * `splits` to see whether any are left out.
   */
  spend: Schema.Array(
    Schema.Struct({
      split: Split,
      /** In the budget's unit. */
      quantity: Schema.Number,
      /**
       * What the priced part of `quantity` cost, each reservation at its meter's price then. A
       * budget in micro-dollars has no other part, so this is `quantity`.
       */
      microdollars: Schema.Number,
      /** The part of `quantity` reserved while its meter had no price: none, in micro-dollars. */
      unpriced: Schema.Number,
    }),
  ),
  /**
   * How many splits have spend in that window, with any `spend` leaves out. A budget that does not
   * split has at most one.
   */
  splits: Schema.Number,
  /** The spend of all of those splits together. The limit applies to each split, not to this. */
  total: Schema.Struct({
    /** In the budget's unit. */
    quantity: Schema.Number,
    /**
     * What the priced part of `quantity` cost, each reservation at its meter's price then. It is
     * priced from the total, so it can be a few micro-dollars from the sum of the splits', each
     * rounded alone.
     */
    microdollars: Schema.Number,
    /** The part of `quantity` reserved while its meter had no price: none, in micro-dollars. */
    unpriced: Schema.Number,
  }),
});
export type BudgetState = typeof BudgetState.Type;

export const KeyId = Id.pipe(Schema.brand("KeyId"));
export type KeyId = typeof KeyId.Type;

/** A spender key reserves, settles, and reads; a manager key also defines meters and budgets. */
export const KeyRole = Schema.Literals(["spender", "manager"]);
export type KeyRole = typeof KeyRole.Type;

const KeyName = Schema.String.check(Schema.isBetweenLength(1, 64));

export const KeyRequest = Schema.Struct({
  /** Who holds the key, such as the service that sends it. */
  name: KeyName,
  role: KeyRole,
  /** The app the key spends for, fixed once it is created. Null is a key for the organization. */
  app: InApp,
  /** The environment the key spends in, fixed once it is created. Absent is production. */
  environment: InEnvironment,
}).pipe(Schema.brand("KeyRequest"));
export type KeyRequest = typeof KeyRequest.Type;

/** The SHA-256 of a key's secret, in hex: the only form of the secret a tenant keeps. */
export const KeyHash = Schema.String.check(Schema.isPattern(/^[0-9a-f]{64}$/)).pipe(
  Schema.brand("KeyHash"),
);
export type KeyHash = typeof KeyHash.Type;

/** What a key is, as its history records it. Never its secret, nor the secret's hash. */
export const KeyDescription = Schema.Struct({
  id: KeyId,
  name: KeyName,
  role: KeyRole,
  app: InApp,
  environment: InEnvironment,
});

export const ApiKey = Schema.Struct({
  ...KeyDescription.fields,
  createdAt: Timestamp,
  /** When the key last authenticated a call, or null if it never has. */
  lastUsedAt: Schema.NullOr(Timestamp),
});
export type ApiKey = typeof ApiKey.Type;

/** A new key, with its secret. The secret is shown only here; Tidegate keeps only its hash. */
export const CreatedKey = Schema.Struct({ key: ApiKey, secret: Schema.String });

/** An id GitHub gave something, such as an installation of the App or an account. */
export const GitHubId = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(Number.MAX_SAFE_INTEGER),
).pipe(Schema.brand("GitHubId"));
export type GitHubId = typeof GitHubId.Type;

/** The GitHub account an installation is on, as GitHub named it when it was connected. */
export const GitHubAccount = Schema.Struct({
  id: GitHubId,
  login: Schema.String,
  kind: Schema.Literals(["organization", "user"]),
});
export type GitHubAccount = typeof GitHubAccount.Type;

/** A runner label, as a workflow's `runs-on` names it: no whitespace. */
export const RunnerLabel = Schema.String.check(
  Schema.isPattern(/^\S+$/),
  Schema.isBetweenLength(1, 128),
);

/** The most runner labels a connection may name a meter for. */
export const MAX_RUNNER_METERS = 100;

/** The estimate of a connection whose admins haven't set one. */
export const DEFAULT_ESTIMATE_MINUTES = 10;

/** How a connection meters its jobs. A request may leave any field out, for its default. */
export const GitHubSettings = Schema.Struct({
  /**
   * The minutes a job reserves while it runs when Tidegate hasn't seen it finish; once it has, a
   * job reserves what its own recent runs took.
   */
  estimateMinutes: Schema.Int.check(
    Schema.isGreaterThanOrEqualTo(1),
    Schema.isLessThanOrEqualTo(4320),
  ).pipe(Schema.withDecodingDefaultKey(Effect.succeed(DEFAULT_ESTIMATE_MINUTES))),
  /** Whether to count standard runners' minutes in public repositories, which GitHub doesn't bill. */
  countFreeMinutes: Schema.Boolean.pipe(Schema.withDecodingDefaultKey(Effect.succeed(false))),
  /** The meter each runner label's jobs count on, for labels GitHub's own don't cover. */
  runnerMeters: Schema.Record(RunnerLabel, MeterId)
    .check(Schema.isMaxProperties(MAX_RUNNER_METERS))
    .pipe(Schema.withDecodingDefaultKey(Effect.succeed({}))),
});
export type GitHubSettings = typeof GitHubSettings.Type;

/** A request to connect an installation of the deployment's GitHub App to the organization. */
export const ConnectGitHub = Schema.Struct({
  /** The installation's id, as GitHub's redirect after installing the App names it. */
  installation: GitHubId,
  /** The app its jobs' spend is counted for. Null is the organization's. */
  app: InApp,
  /** The environment its jobs spend in. Absent is production. */
  environment: InEnvironment,
});
export type ConnectGitHub = typeof ConnectGitHub.Type;

/** How many of a connection's jobs came to each outcome, over the last week. */
export const GitHubJobCounts = Schema.Struct({
  granted: Schema.Int,
  denied: Schema.Int,
  covered: Schema.Int,
  skipped: Schema.Int,
  failed: Schema.Int,
});
export type GitHubJobCounts = typeof GitHubJobCounts.Type;

/** A GitHub installation connected to the organization. */
export const GitHubConnection = Schema.Struct({
  installation: GitHubId,
  account: GitHubAccount,
  /** The key its jobs spend through; revoking it disconnects the installation. */
  key: KeyId,
  app: Schema.NullOr(AppId),
  environment: EnvironmentId,
  settings: GitHubSettings,
  connectedAt: Timestamp,
  /** When the App was uninstalled from the account, if it has been. */
  uninstalledAt: Schema.NullOr(Timestamp),
  /** What came of its jobs over the last week. */
  week: GitHubJobCounts,
  /** The runner labels it couldn't price over the last week, the most used first. */
  unpriced: Schema.Array(Schema.Struct({ label: Schema.String, jobs: Schema.Int })),
});
export type GitHubConnection = typeof GitHubConnection.Type;

export const GitHubConnections = Schema.Struct({ connections: Schema.Array(GitHubConnection) });
export type GitHubConnections = typeof GitHubConnections.Type;

/** A connection, as its history records it. */
const GitHubInstallation = Schema.Struct({ installation: GitHubId, account: GitHubAccount });

/** Text on one line: no line feed, carriage return, or Unicode line or paragraph separator. */
const Line = (maxLength: number) =>
  Schema.String.check(
    Schema.isPattern(/^[^\n\r\u2028\u2029]+$/),
    Schema.isBetweenLength(1, maxLength),
  );

/**
 * What a deployment calls a kind of thing it records in a tenant's history: an entry of its own,
 * such as `access.granted`, or what a person acted through, such as `staff`.
 */
export const Kind = Key(64);

/**
 * What the history shows for who acted: for a person, in place of looking them up among the
 * members; for the deployment acting itself, what it calls itself, such as `Maintenance job`.
 */
export const ActorLabel = Line(200);

/** What a deployment's history entry did, shown beside its actor. It names no one. */
export const Summary = Line(500);

/** Where a person's summary puts an entry's subject. */
export const SUBJECT = "{subject}";

/**
 * What a person acted through, when not a session of their own: an agent, by its client's name,
 * or something the deployment names by its kind.
 */
export const Through = Schema.Union([
  Schema.TaggedStruct("Agent", { client: Schema.String }),
  Schema.TaggedStruct("Deployment", { kind: Kind }),
]);
export type Through = typeof Through.Type;

/**
 * Who made a change: a person, by their id, a key, or the deployment itself. The field is `user`,
 * as the history has recorded people since Clerk named them. A person may carry what they acted
 * through, and a label the history shows for them; rows recorded before either have neither. The
 * deployment acts itself, with no person behind it, in a scheduled job or a command an operator
 * runs on the server, and carries only its label.
 */
export const Actor = Schema.Union([
  Schema.TaggedStruct("Person", {
    user: Schema.String,
    through: Schema.optionalKey(Through),
    label: Schema.optionalKey(ActorLabel),
  }),
  Schema.TaggedStruct("Key", { key: KeyId }),
  Schema.TaggedStruct("Deployment", { label: ActorLabel }),
]);
export type Actor = typeof Actor.Type;

/**
 * A change to a tenant's apps, meters, prices, budgets and their alerts, alert address, Slack
 * channels, GitHub connections, keys, or members, or an entry of the deployment's.
 */
export const Change = Schema.Union([
  Schema.TaggedStruct("AppDefined", { app: AppDefinition }),
  Schema.TaggedStruct("AppRemoved", { app: AppDefinition }),
  Schema.TaggedStruct("MeterDefined", { meter: MeterDefinition }),
  Schema.TaggedStruct("MeterRemoved", { meter: MeterDefinition }),
  Schema.TaggedStruct("PriceSet", { price: Price }),
  Schema.TaggedStruct("PriceRemoved", { price: Price }),
  Schema.TaggedStruct("BudgetDefined", { budget: RecordedBudget }),
  Schema.TaggedStruct("LimitChanged", {
    budget: BudgetId,
    before: Quantity,
    after: Quantity,
    /** What the limits are in. Recorded before budgets could be in micro-dollars, units. */
    unit: BudgetUnit.pipe(Schema.withDecodingDefaultKey(Effect.succeed("units" as const))),
  }),
  Schema.TaggedStruct("BudgetRemoved", { budget: RecordedBudget }),
  Schema.TaggedStruct("BudgetStatusChanged", {
    budget: BudgetId,
    before: BudgetStatus,
    after: BudgetStatus,
  }),
  Schema.TaggedStruct("BudgetRenamed", {
    budget: BudgetId,
    before: BudgetName,
    after: BudgetName,
  }),
  Schema.TaggedStruct("BudgetAlertsChanged", {
    budget: BudgetId,
    before: AlertSet,
    after: AlertSet,
  }),
  Schema.TaggedStruct("AlertAddressSet", { address: Schema.String }),
  Schema.TaggedStruct("AlertAddressRemoved", { address: Schema.String }),
  Schema.TaggedStruct("SlackChannelAdded", {
    workspace: Schema.String,
    channel: Schema.String,
    alerts: ChannelAlerts,
    /** Whether it gets access changes. Recorded before channels could, false. */
    accessChanges: Schema.Boolean.pipe(Schema.withDecodingDefaultKey(Effect.succeed(false))),
  }),
  /** What a Slack channel gets changed: which budgets' alerts, whether access changes, or both. */
  Schema.TaggedStruct("SlackChannelAlertsChanged", {
    workspace: Schema.String,
    channel: Schema.String,
    before: ChannelAlerts,
    after: ChannelAlerts,
    accessChangesBefore: Schema.Boolean.pipe(Schema.withDecodingDefaultKey(Effect.succeed(false))),
    accessChangesAfter: Schema.Boolean.pipe(Schema.withDecodingDefaultKey(Effect.succeed(false))),
  }),
  Schema.TaggedStruct("SlackChannelRemoved", { workspace: Schema.String, channel: Schema.String }),
  Schema.TaggedStruct("GitHubConnected", { installation: GitHubInstallation, key: KeyId }),
  Schema.TaggedStruct("GitHubSettingsChanged", {
    installation: GitHubInstallation,
    before: GitHubSettings,
    after: GitHubSettings,
  }),
  Schema.TaggedStruct("GitHubDisconnected", { installation: GitHubInstallation }),
  Schema.TaggedStruct("KeyCreated", { key: KeyDescription }),
  Schema.TaggedStruct("KeyRevoked", { key: KeyDescription }),
  Schema.TaggedStruct("MemberAdded", { member: MemberDescription }),
  Schema.TaggedStruct("MemberRoleChanged", {
    person: Schema.String,
    email: Schema.String,
    before: PersonRole,
    after: PersonRole,
  }),
  Schema.TaggedStruct("MemberRemoved", { member: MemberDescription }),
  /**
   * An entry the deployment recorded, of a kind it names. Every name and email in it is in a
   * field the history knows: the actor's, and `subject`, which the page shows where `summary`
   * places it with `{subject}`. `details` names no one.
   */
  Schema.TaggedStruct("Deployment", {
    kind: Kind,
    summary: Summary,
    /** The email of the person the entry is about, if any, as it was recorded. */
    subject: Schema.NullOr(Schema.String),
    details: Schema.Record(Schema.String, Schema.Unknown),
  }),
]);
export type Change = typeof Change.Type;

export const HistoryEntry = Schema.Struct({
  /** Increases with each change, so it orders the history and pages through it. */
  sequence: Schema.Int,
  at: Timestamp,
  actor: Actor,
  change: Change,
});
export type HistoryEntry = typeof HistoryEntry.Type;

/** Changes, newest first. `next` pages to the older ones, or is null at the first change. */
export const HistoryPage = Schema.Struct({
  entries: Schema.Array(HistoryEntry),
  next: Schema.NullOr(Schema.Int),
});

/** The most periods one spend report adds up: a year by day, with room for a leap year. */
export const MAX_PERIODS = 400;

/** A vendor, as meters name it. */
const Vendor = Schema.String.check(Schema.isBetweenLength(1, 64));

/**
 * Which reservations a spend report counts. Each facet given narrows it to reservations with one
 * of its values, and the facets apply together. A facet left out counts every value.
 */
export const SpendFilter = Schema.Struct({
  /** Reservations these apps' keys made; null is keys without an app. */
  apps: Schema.optionalKey(
    Schema.Array(Schema.NullOr(AppId)).check(Schema.isBetweenLength(1, 100)),
  ),
  /** Reservations made in these environments. */
  environments: Schema.optionalKey(
    Schema.Array(EnvironmentId).check(Schema.isBetweenLength(1, 100)),
  ),
  /** Charges to these vendors' meters. */
  vendors: Schema.optionalKey(Schema.Array(Vendor).check(Schema.isBetweenLength(1, 100))),
  /** Charges to these meters. */
  meters: Schema.optionalKey(Schema.Array(MeterId).check(Schema.isBetweenLength(1, 100))),
  /** Reservations carrying one of the given values of each of these label keys. */
  labels: Schema.optionalKey(
    Schema.Record(
      Key(64),
      Schema.Array(Schema.String.check(Schema.isBetweenLength(1, 256))).check(
        Schema.isBetweenLength(1, 100),
      ),
    ).check(Schema.isMaxProperties(MAX_LABELS)),
  ),
});
export type SpendFilter = typeof SpendFilter.Type;

/** The facet a spend report groups by: each of its values is a group. */
export const SpendGroupBy = Schema.Union([
  Schema.TaggedStruct("App", {}),
  Schema.TaggedStruct("Environment", {}),
  Schema.TaggedStruct("Vendor", {}),
  Schema.TaggedStruct("Meter", {}),
  Schema.TaggedStruct("Label", { key: Key(64) }),
]);
export type SpendGroupBy = typeof SpendGroupBy.Type;

/** Whether two facets to group by are the same one. */
export function sameGroupBy(a: SpendGroupBy, b: SpendGroupBy): boolean {
  return a._tag === b._tag && (a._tag !== "Label" || (b._tag === "Label" && a.key === b.key));
}

export const SpendQuery = Schema.Struct({
  /**
   * Where each period starts, then where the last one ends: each a moment after the one before.
   * The caller chooses them, so periods can follow any calendar and time zone.
   */
  boundaries: Schema.Array(Timestamp).check(
    Schema.isBetweenLength(2, MAX_PERIODS + 1),
    Schema.makeFilter<ReadonlyArray<number>>(
      (boundaries) =>
        boundaries.every((at, index) => index === 0 || at > (boundaries[index - 1] ?? at)) ||
        "each boundary must come after the one before it",
    ),
  ),
  filter: SpendFilter.pipe(Schema.withDecodingDefaultKey(Effect.succeed({}))),
  /**
   * The facets to keep spend apart by, each at most once, and no more label keys than a
   * reservation carries: each combination of their values is a group. None adds everything up
   * together, as one group. Rows hold only the combinations that spent, so a finer grouping costs
   * what the reservations do, not every combination of every value.
   */
  groupBy: Schema.Array(SpendGroupBy)
    .check(
      // The app, environment, vendor, and meter, and the label keys: a cheap bound before the
      // checks below.
      Schema.isMaxLength(4 + MAX_LABELS),
      Schema.makeFilter<ReadonlyArray<SpendGroupBy>>(
        (groupBy) =>
          groupBy.filter((facet) => facet._tag === "Label").length <= MAX_LABELS ||
          `at most ${MAX_LABELS} label keys`,
      ),
      Schema.makeFilter<ReadonlyArray<SpendGroupBy>>(
        (groupBy) =>
          groupBy.every(
            (facet, index) => groupBy.findIndex((each) => sameGroupBy(each, facet)) === index,
          ) || "each facet may be grouped by only once",
      ),
    )
    .pipe(Schema.withDecodingDefaultKey(Effect.succeed([]))),
}).pipe(Schema.brand("SpendQuery"));
export type SpendQuery = typeof SpendQuery.Type;

/**
 * Spend in one period, on one meter, by one group. Each reservation counts at its settled
 * quantity, or its estimate until it settles, in the period it was made in, priced at its
 * meter's price then.
 */
export const SpendRow = Schema.Struct({
  /**
   * The group: its value of each facet the query groups by, in the query's order, each an app,
   * environment, vendor, meter, or label value. Null for reservations without one: a key without an app, or
   * no such label. Empty for a report that doesn't group.
   */
  group: Schema.Array(Schema.NullOr(Schema.String)),
  /** The period, by its place among the query's: 0 is the first. */
  period: Schema.Int,
  meter: MeterId,
  quantity: Schema.Number,
  /** What the priced part of `quantity` cost. */
  microdollars: Schema.Number,
  /** The part of `quantity` reserved while its meter had no price. */
  unpriced: Schema.Number,
});
export type SpendRow = typeof SpendRow.Type;

/** Where an organization's kept spend starts, or null; absent (an older server) is null. */
const KeptSince = Schema.NullOr(Timestamp).pipe(
  Schema.withDecodingDefaultKey(Effect.succeed(null)),
);

export const SpendReport = Schema.Struct({
  /** Every period, group, and meter with spend, by period, then group, then meter. */
  rows: Schema.Array(SpendRow),
  /** The label keys on the reservations the filter counts, to group or filter by. */
  labelKeys: Schema.Array(Schema.String),
  /**
   * Where the organization's kept spend starts, or null if it keeps all of it. The report counts
   * nothing before it: a period that ends by then is unknown, not zero, and one it falls in
   * counts only what came after. A server from before retention says nothing, which is null.
   */
  keptSince: KeptSince,
});
export type SpendReport = typeof SpendReport.Type;

/**
 * Where an organization's kept spend starts: reservations made before it are no longer kept, under
 * its retention window. Null until a purge first runs under one.
 */
export const Retention = Schema.Struct({ keptSince: KeptSince });
export type Retention = typeof Retention.Type;
