//! The schema's migrations, in Tidegate's own runner: `schema_migrations` has a
//! row per applied version, versions 1 to 4 are the TypeScript server's verbatim, and version 5
//! makes splits `jsonb`. Never `sqlx::migrate!`: production has versions 1 to 4 recorded in
//! `schema_migrations`, which this runner reads.
//!
//! The runner takes any [`Migrations`], not only Tidegate's own ([`TIDEGATE`]): a deployment
//! that keeps tables of its own gives them their own sequence, recorded in a table of its own in
//! a Postgres schema of its own, and migrates it after Tidegate's, so its tables never change
//! Tidegate's and Tidegate's versions never count its.

use snafu::{ResultExt, Snafu};
use sqlx::pool::PoolConnection;
use sqlx::{PgConnection, PgPool, Postgres};

/// The schema version this server needs. `serve` refuses to start on an older schema, and
/// `/ready` reports one. A newer schema is fine: each migration leaves the schema usable by the
/// build before it, except 5 (the move from the TypeScript server) and 6 (the tenant's lock),
/// which their deploys step over (docs/deploy.md).
pub const REQUIRED_VERSION: i32 = 26;

// The Postgres schema, one database for every tenant. Each table carries its tenant's id, and
// every key and reference starts with it, so no row can name another tenant's. Text columns
// order bytewise ("C"), whatever the database's own collation. Times are epoch milliseconds, as
// the model's are, so a window's boundaries are exact integers. Quantities are 64-bit, and
// Postgres refuses a sum past 2^63 − 1, which rolls the call back.
//
// Versions 1 to 4 are the TypeScript server's, character for character: production applied
// them from there, and a fresh database must come out the same.

/// Each entry migrates the schema one version, a statement at a time. `migrate` applies the ones
/// the database lacks. Entries are only ever appended.
const MIGRATIONS: &[&[&str]] = &[
    &[
        // Every tenant: an organization. Until version 6 each call to a tenant locked its row
        // first, so the tenant's calls ran one at a time; now its row holds the facts that span
        // the tenant's rows (version 6).
        r#"CREATE TABLE tenants (id text COLLATE "C" PRIMARY KEY)"#,
        r#"CREATE TABLE apps (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      id text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, id)
    )"#,
        r#"CREATE TABLE meters (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      id text COLLATE "C" NOT NULL,
      vendor text COLLATE "C" NOT NULL,
      vendor_meter text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, id)
    )"#,
        // Each meter's prices, by when they start. A price lasts until the meter's next one starts,
        // so the key alone keeps two from overlapping. Spend is priced when it is read.
        r#"CREATE TABLE prices (
      tenant_id text COLLATE "C" NOT NULL,
      meter_id text COLLATE "C" NOT NULL,
      starts_at bigint NOT NULL,
      microdollars bigint NOT NULL,
      units bigint NOT NULL,
      PRIMARY KEY (tenant_id, meter_id, starts_at),
      FOREIGN KEY (tenant_id, meter_id) REFERENCES meters (tenant_id, id)
    )"#,
        // `anchor` is the definition's; `first_charged_at` anchors a budget defined without one. A
        // null `app_id` counts every app's reservations, and a null `environment` every
        // environment's.
        r#"CREATE TABLE budgets (
      tenant_id text COLLATE "C" NOT NULL,
      id text COLLATE "C" NOT NULL,
      meter_id text COLLATE "C" NOT NULL,
      limit_quantity bigint NOT NULL,
      app_id text COLLATE "C",
      environment text COLLATE "C",
      labels jsonb NOT NULL,
      split_by jsonb NOT NULL,
      window_length jsonb NOT NULL,
      anchor bigint,
      first_charged_at bigint,
      PRIMARY KEY (tenant_id, id),
      FOREIGN KEY (tenant_id, meter_id) REFERENCES meters (tenant_id, id),
      FOREIGN KEY (tenant_id, app_id) REFERENCES apps (tenant_id, id)
    )"#,
        r"CREATE INDEX budgets_by_meter ON budgets (tenant_id, meter_id)",
        r"CREATE INDEX budgets_by_app ON budgets (tenant_id, app_id)",
        // The tenant's API keys. Only a key's secret's SHA-256 is kept, to find the key a request
        // bears. A null `app_id` is the organization's key.
        r#"CREATE TABLE api_keys (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      id text COLLATE "C" NOT NULL,
      name text NOT NULL,
      role text COLLATE "C" NOT NULL,
      hash text COLLATE "C" NOT NULL,
      app_id text COLLATE "C",
      environment text COLLATE "C" NOT NULL,
      created_at bigint NOT NULL,
      last_used_at bigint,
      PRIMARY KEY (tenant_id, id),
      UNIQUE (tenant_id, hash),
      FOREIGN KEY (tenant_id, app_id) REFERENCES apps (tenant_id, id)
    )"#,
        r"CREATE INDEX api_keys_by_app ON api_keys (tenant_id, app_id)",
        r#"CREATE TABLE reservations (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      id text COLLATE "C" NOT NULL,
      app_id text COLLATE "C",
      environment text COLLATE "C" NOT NULL,
      labels jsonb NOT NULL,
      reserved_at bigint NOT NULL,
      settled_at bigint,
      PRIMARY KEY (tenant_id, id),
      FOREIGN KEY (tenant_id, app_id) REFERENCES apps (tenant_id, id)
    )"#,
        r"CREATE INDEX reservations_by_time ON reservations (tenant_id, reserved_at)",
        r"CREATE INDEX reservations_by_app ON reservations (tenant_id, app_id)",
        r"CREATE INDEX reservations_by_environment ON reservations (tenant_id, environment)",
        // `actual` is set, on every line at once, when the reservation settles.
        r#"CREATE TABLE reservation_lines (
      tenant_id text COLLATE "C" NOT NULL,
      reservation_id text COLLATE "C" NOT NULL,
      meter_id text COLLATE "C" NOT NULL,
      estimate bigint NOT NULL,
      actual bigint,
      PRIMARY KEY (tenant_id, reservation_id, meter_id),
      FOREIGN KEY (tenant_id, reservation_id) REFERENCES reservations (tenant_id, id),
      FOREIGN KEY (tenant_id, meter_id) REFERENCES meters (tenant_id, id)
    )"#,
        r"CREATE INDEX reservation_lines_by_meter ON reservation_lines (tenant_id, meter_id)",
        // Each budget's spend in each of its windows, apart for each split (a JSON object of the
        // split labels' values, '{}' for a budget without any, as text, so it is compared exactly).
        // It totals the charges below.
        r#"CREATE TABLE spend (
      tenant_id text COLLATE "C" NOT NULL,
      budget_id text COLLATE "C" NOT NULL,
      window_start bigint NOT NULL,
      split text COLLATE "C" NOT NULL,
      quantity bigint NOT NULL,
      PRIMARY KEY (tenant_id, budget_id, window_start, split),
      FOREIGN KEY (tenant_id, budget_id) REFERENCES budgets (tenant_id, id)
    )"#,
        // Which spend each reservation line counts in. A settlement moves each of these by the
        // difference between the line's estimate and its actual quantity.
        r#"CREATE TABLE charges (
      tenant_id text COLLATE "C" NOT NULL,
      reservation_id text COLLATE "C" NOT NULL,
      meter_id text COLLATE "C" NOT NULL,
      budget_id text COLLATE "C" NOT NULL,
      window_start bigint NOT NULL,
      split text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, reservation_id, meter_id, budget_id),
      FOREIGN KEY (tenant_id, reservation_id, meter_id)
        REFERENCES reservation_lines (tenant_id, reservation_id, meter_id),
      FOREIGN KEY (tenant_id, budget_id, window_start, split)
        REFERENCES spend (tenant_id, budget_id, window_start, split)
    )"#,
        r"CREATE INDEX charges_by_spend ON charges (tenant_id, budget_id, window_start, split)",
        // Every change to the tenant's apps, meters, prices, budgets, and keys, in order, with who
        // made it. Each `sequence` is one past the tenant's last, since no row is ever deleted.
        r#"CREATE TABLE changes (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      sequence bigint NOT NULL,
      at bigint NOT NULL,
      actor jsonb NOT NULL,
      change jsonb NOT NULL,
      PRIMARY KEY (tenant_id, sequence)
    )"#,
    ],
    &[
        // People, organizations, and how each signs in, which Clerk kept until Tidegate kept its own.
        // Each organization has a name. Rows the version before made, by its first call to a tenant,
        // are named by their id until someone names them. That version still serves every tenant it
        // already made; only a tenant's first call fails while it runs beside this schema, which no
        // tenant needs, since organizations are now made by `create-organization`.
        r"ALTER TABLE tenants ADD COLUMN name text",
        r"UPDATE tenants SET name = id",
        r"ALTER TABLE tenants ALTER COLUMN name SET NOT NULL",
        // Everyone who may sign in: a person an organization added by their email, who signs in with
        // the Google account Google says holds it. `google_subject`, Google's own id for the
        // account, is set on their first sign-in, and the person is found by it from then on. `name`
        // is Google's, kept from their latest sign-in, and null until the first. No person is ever
        // deleted, since the history names them.
        r#"CREATE TABLE people (
      id text COLLATE "C" PRIMARY KEY,
      email text COLLATE "C" NOT NULL UNIQUE,
      name text,
      google_subject text COLLATE "C" UNIQUE,
      created_at bigint NOT NULL
    )"#,
        r#"CREATE TABLE memberships (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      person_id text COLLATE "C" NOT NULL REFERENCES people (id),
      role text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, person_id)
    )"#,
        r"CREATE INDEX memberships_by_person ON memberships (person_id)",
        // A person signed in to the pages, by their session token's SHA-256. A session is only who
        // the person is: each call to a tenant finds their membership there itself.
        r#"CREATE TABLE sessions (
      hash text COLLATE "C" PRIMARY KEY,
      person_id text COLLATE "C" NOT NULL REFERENCES people (id),
      created_at bigint NOT NULL,
      expires_at bigint NOT NULL
    )"#,
        r"CREATE INDEX sessions_by_expiry ON sessions (expires_at)",
        // The agents that registered with Tidegate's OAuth authorization server (RFC 7591), each
        // with the addresses it may be sent back to, as a JSON array of strings.
        r#"CREATE TABLE oauth_clients (
      id text COLLATE "C" PRIMARY KEY,
      name text NOT NULL,
      redirect_uris jsonb NOT NULL,
      created_at bigint NOT NULL
    )"#,
        // An authorization code, by its SHA-256, which a person issued an agent for one of their
        // organizations, until the agent trades it for tokens. Removing the membership removes it.
        r#"CREATE TABLE oauth_codes (
      hash text COLLATE "C" PRIMARY KEY,
      client_id text COLLATE "C" NOT NULL REFERENCES oauth_clients (id),
      tenant_id text COLLATE "C" NOT NULL,
      person_id text COLLATE "C" NOT NULL,
      redirect_uri text NOT NULL,
      code_challenge text COLLATE "C" NOT NULL,
      expires_at bigint NOT NULL,
      FOREIGN KEY (tenant_id, person_id) REFERENCES memberships (tenant_id, person_id)
        ON DELETE CASCADE
    )"#,
        // An agent signed in for a person in one organization: its current access token's and
        // refresh token's SHA-256s, which each refresh replaces. `expires_at` is the refresh token's,
        // and so the grant's. Removing the membership removes it.
        r#"CREATE TABLE oauth_grants (
      id text COLLATE "C" PRIMARY KEY,
      client_id text COLLATE "C" NOT NULL REFERENCES oauth_clients (id),
      tenant_id text COLLATE "C" NOT NULL,
      person_id text COLLATE "C" NOT NULL,
      access_hash text COLLATE "C" NOT NULL UNIQUE,
      access_expires_at bigint NOT NULL,
      refresh_hash text COLLATE "C" NOT NULL UNIQUE,
      -- The refresh token this one replaced. Presented again, it was stolen, or this one was:
      -- either way the grant ends.
      previous_refresh_hash text COLLATE "C" UNIQUE,
      expires_at bigint NOT NULL,
      created_at bigint NOT NULL,
      FOREIGN KEY (tenant_id, person_id) REFERENCES memberships (tenant_id, person_id)
        ON DELETE CASCADE
    )"#,
        r"CREATE INDEX oauth_grants_by_membership ON oauth_grants (tenant_id, person_id)",
        r"CREATE INDEX oauth_codes_by_membership ON oauth_codes (tenant_id, person_id)",
    ],
    &[
        // Budgets in micro-dollars, over one meter or several. A budget in units keeps its one meter
        // in `meter_id`, as every budget did before; one in micro-dollars has none there, its meters
        // are in `budget_meters`, and its `limit_quantity` and spend are micro-dollars. The code
        // before this one reads only `meter_id`, so it serves every budget it knew. While it still
        // serves beside this version, it can't read a budget in micro-dollars, nor enforce, settle, or
        // price one correctly, nor read the history this version writes: define none until every
        // replica runs this version.
        r"ALTER TABLE budgets ALTER COLUMN meter_id DROP NOT NULL",
        r#"CREATE TABLE budget_meters (
      tenant_id text COLLATE "C" NOT NULL,
      budget_id text COLLATE "C" NOT NULL,
      meter_id text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, budget_id, meter_id),
      FOREIGN KEY (tenant_id, budget_id) REFERENCES budgets (tenant_id, id),
      FOREIGN KEY (tenant_id, meter_id) REFERENCES meters (tenant_id, id)
    )"#,
        r"CREATE INDEX budget_meters_by_meter ON budget_meters (tenant_id, meter_id)",
    ],
    &[
        // A budget's status: active; frozen, which counts every reservation it would and refuses
        // each one; or archived, out of effect, counting nothing, kept for its record. A budget is
        // never redefined: to change one, archive it and define another. The code before this one
        // ignores the column, so while it still serves beside this version it counts archived
        // budgets and lets frozen ones grant: change no budget's status until every replica runs
        // this version.
        r#"ALTER TABLE budgets ADD COLUMN status text COLLATE "C" NOT NULL DEFAULT 'active'
       CHECK (status IN ('active', 'frozen', 'archived'))"#,
    ],
    &[
        // Splits become `jsonb`, compared by content rather than by their text, so a split's key
        // order and escaping stop mattering. Every stored split is a JSON object of strings, as
        // `JSON.stringify` wrote it, so each converts losslessly. No two of one budget's splits
        // can collide: a budget's split keys are fixed when it is defined, so its splits with
        // the same content always had the same text. The foreign key from charges to spend
        // can't hold while the two columns differ in type, so it is dropped, both columns
        // converted, and the same constraint added back, which checks every charge again. Both
        // primary keys and `charges_by_spend` are rebuilt by the conversions themselves.
        //
        // Early builds of the Rust server numbered these statements version 4, before the
        // statuses took that number. A database one of them migrated records version 4 with no
        // status column, and converting columns that are already `jsonb` succeeds, so without
        // the first statement this version would apply cleanly over it and leave a schema every
        // budget query fails on. No database outside development was migrated by such a build.
        r"DO $$
    BEGIN
      IF NOT EXISTS (
        SELECT FROM pg_attribute
        WHERE attrelid = 'budgets'::regclass AND attname = 'status' AND NOT attisdropped
      ) THEN
        RAISE EXCEPTION 'budgets has no status column: an early build of the Rust server, whose version 4 was not the statuses, migrated this database; recreate it';
      END IF;
    END
    $$",
        r"ALTER TABLE charges DROP CONSTRAINT charges_tenant_id_budget_id_window_start_split_fkey",
        r"ALTER TABLE spend ALTER COLUMN split TYPE jsonb USING split::jsonb",
        r"ALTER TABLE charges ALTER COLUMN split TYPE jsonb USING split::jsonb",
        r"ALTER TABLE charges ADD CONSTRAINT charges_tenant_id_budget_id_window_start_split_fkey
      FOREIGN KEY (tenant_id, budget_id, window_start, split)
      REFERENCES spend (tenant_id, budget_id, window_start, split)",
    ],
    &[
        // The tenant's lock goes: each fact a call used to check under it gets a home of its own
        // (DESIGN.md, "Concurrency"). The build before this one locks each tenant and writes none
        // of these columns, so it must not run on this schema: its settlements would leave
        // charges' amounts behind their spend, and the next reconciling pass would move that
        // spend a second time. Every old replica stops before this runs (a `Recreate` rollout),
        // and this first statement refuses to run while one is still connected: the build before
        // names its sessions `tidegate`, and every build from this one names them
        // `tidegate-<the schema version it needs>`.
        r"DO $$
    BEGIN
      IF EXISTS (
        SELECT FROM pg_stat_activity
        WHERE application_name = 'tidegate' AND datname = current_database()
          AND pid <> pg_backend_pid()
      ) THEN
        RAISE EXCEPTION 'a replica of the build before schema 6 is still connected (application_name tidegate): stop every old replica, then migrate';
      END IF;
    END
    $$",
        // What each charge adds to its budget's spend, so every later change to it is a
        // difference against a row the changing statement writes: the line's quantity in a
        // budget in units, or its cost at its meter's price when it was reserved, rounded up, in
        // micro-dollars, as the build before computed spend. Its spend must then be exactly the
        // sum of its charges, or this migration fails.
        r"ALTER TABLE charges ADD COLUMN amount bigint",
        r"UPDATE charges c SET amount = CASE
        WHEN b.meter_id IS NOT NULL THEN coalesce(l.actual, l.estimate)
        ELSE (SELECT div(coalesce(l.actual, l.estimate)::numeric * p.microdollars + p.units - 1, p.units)
              FROM prices p
              WHERE p.tenant_id = c.tenant_id AND p.meter_id = c.meter_id
                AND p.starts_at <= r.reserved_at
              ORDER BY p.starts_at DESC LIMIT 1)::bigint
      END
    FROM reservation_lines l, reservations r, budgets b
    WHERE l.tenant_id = c.tenant_id AND l.reservation_id = c.reservation_id
      AND l.meter_id = c.meter_id
      AND r.tenant_id = c.tenant_id AND r.id = c.reservation_id
      AND b.tenant_id = c.tenant_id AND b.id = c.budget_id",
        // A full count, not EXISTS: with nothing to find, a fast-start plan for EXISTS is a
        // nested loop that grows with the square of the charges.
        r"DO $$
    DECLARE disagreeing bigint;
    BEGIN
      SELECT count(*) INTO disagreeing
      FROM spend s
      LEFT JOIN (
        SELECT tenant_id, budget_id, window_start, split,
               sum(amount) AS total, count(*) - count(amount) AS unpriced
        FROM charges GROUP BY tenant_id, budget_id, window_start, split
      ) c ON c.tenant_id = s.tenant_id AND c.budget_id = s.budget_id
         AND c.window_start = s.window_start AND c.split = s.split
      WHERE s.quantity IS DISTINCT FROM coalesce(c.total, 0) OR coalesce(c.unpriced, 0) > 0;
      IF disagreeing > 0 THEN
        RAISE EXCEPTION '% spend rows are not the sum of their charges: find them before migrating', disagreeing;
      END IF;
    END
    $$",
        r"ALTER TABLE charges ALTER COLUMN amount SET NOT NULL",
        // A budget's charges in a window, in an order a page of them can resume from.
        r"DROP INDEX charges_by_spend",
        r"CREATE INDEX charges_by_spend ON charges
      (tenant_id, budget_id, window_start, split, reservation_id, meter_id)",
        // The two facts about an organization that span its rows, each on its own row: how many
        // admins it has, which never goes below one, and its history's last sequence, which
        // numbers each change one past it. No defaults, so a writer that forgets them fails.
        r"ALTER TABLE tenants ADD COLUMN admins integer, ADD COLUMN last_change bigint",
        r"UPDATE tenants t SET
      admins = (SELECT count(*) FROM memberships m WHERE m.tenant_id = t.id AND m.role = 'admin'),
      last_change = coalesce((SELECT max(sequence) FROM changes x WHERE x.tenant_id = t.id), 0)",
        r"ALTER TABLE tenants ALTER COLUMN admins SET NOT NULL,
      ALTER COLUMN last_change SET NOT NULL",
        // What the reconciling job may do to a budget, and when it is next due. `backfill_allowed`
        // is whether it may add a past reservation's charge: true for a budget defined with an
        // anchor, false for one without and once archived, never true again. Every budget here
        // finished counting under the tenant's lock, so none has anything left to add.
        // `reconcile_due` puts a budget first in the job's rotation; `reconciled_at` is its last
        // pass.
        r"ALTER TABLE budgets ADD COLUMN backfill_allowed boolean,
      ADD COLUMN reconcile_due boolean, ADD COLUMN reconciled_at bigint",
        r"UPDATE budgets SET backfill_allowed = false, reconcile_due = true",
        r"ALTER TABLE budgets ALTER COLUMN backfill_allowed SET NOT NULL,
      ALTER COLUMN reconcile_due SET NOT NULL",
        // Each meter of a budget in micro-dollars names the meter's first price, so that price
        // can't be removed while the budget counts the meter, and every line it counts has a
        // price. Only setting an earlier price and the job's repair move it.
        r"ALTER TABLE budget_meters ADD COLUMN price_from bigint",
        r"UPDATE budget_meters bm SET price_from = (
      SELECT min(p.starts_at) FROM prices p
      WHERE p.tenant_id = bm.tenant_id AND p.meter_id = bm.meter_id
    )",
        r"ALTER TABLE budget_meters ALTER COLUMN price_from SET NOT NULL",
        r"ALTER TABLE budget_meters ADD CONSTRAINT budget_meters_price_from_fkey
      FOREIGN KEY (tenant_id, meter_id, price_from) REFERENCES prices (tenant_id, meter_id, starts_at)",
        // The first statement's check again, last: an old replica that connected while this ran
        // is still waiting on the tables it holds, so it is caught here, before this commits.
        r"DO $$
    BEGIN
      IF EXISTS (
        SELECT FROM pg_stat_activity
        WHERE application_name = 'tidegate' AND datname = current_database()
          AND pid <> pg_backend_pid()
      ) THEN
        RAISE EXCEPTION 'a replica of the build before schema 6 is still connected (application_name tidegate): stop every old replica, then migrate';
      END IF;
    END
    $$",
    ],
    &[
        // What the provider that made each session said then: which provider it was, the email it
        // vouched for, which may differ from the person's own (a person is found by their account
        // once linked, whatever its email becomes), and the domain whose owner manages the
        // account, if it named one. Sessions made before have none of them. The build before
        // writes none of them, and runs on this schema unchanged.
        r#"ALTER TABLE sessions ADD COLUMN provider text COLLATE "C""#,
        r#"ALTER TABLE sessions ADD COLUMN email text COLLATE "C""#,
        r#"ALTER TABLE sessions ADD COLUMN hosted_domain text COLLATE "C""#,
    ],
    &[
        // How long each organization keeps its spend, and from when what it keeps is whole
        // (DESIGN.md, "Retention"). A missing row is the default: keep forever, nothing ever
        // deleted. `keep_days` null keeps forever, as the operator set it; only the operator's
        // `set-retention` writes it, and `set_at` says when. `kept_since` is where the spend it
        // keeps starts: only the purge writes it, before it deletes anything older, and never
        // moves it back. The build before ignores the table, and deletes nothing, so it serves
        // beside this version unchanged.
        r#"CREATE TABLE retention (
      tenant_id text COLLATE "C" PRIMARY KEY REFERENCES tenants (id),
      keep_days integer,
      set_at bigint,
      kept_since bigint
    )"#,
    ],
    &[
        // How each person signs in: one row per provider account, found by the provider's own id
        // for it (`subject`): Google's `sub`, or GitHub's numeric account id. A person has at
        // most one account of each provider, and an account belongs to one person. Google's rows
        // start as every `people.google_subject` already set; `created_at` for those is the
        // person's own, the earliest they could have been linked. The build before this one
        // reads and writes only `google_subject`, so this build writes both for Google, and a
        // person that build linked while the two ran side by side is found by that column and
        // given their row on their next sign-in.
        r#"CREATE TABLE person_identities (
      provider text COLLATE "C" NOT NULL,
      subject text COLLATE "C" NOT NULL,
      person_id text COLLATE "C" NOT NULL REFERENCES people (id),
      created_at bigint NOT NULL,
      PRIMARY KEY (provider, subject),
      UNIQUE (person_id, provider)
    )"#,
        r"INSERT INTO person_identities (provider, subject, person_id, created_at)
      SELECT 'google', google_subject, id, created_at FROM people WHERE google_subject IS NOT NULL",
        // A link in progress: a signed-in person who asked to link a provider's account, by the
        // SHA-256 of the sign-in's state, which only their browser's cookie holds, until the
        // provider sends them back or ten minutes pass. The person is kept here, not in the
        // cookie, which its browser could rewrite to name someone else.
        r#"CREATE TABLE identity_links (
      state_hash text COLLATE "C" PRIMARY KEY,
      person_id text COLLATE "C" NOT NULL REFERENCES people (id),
      provider text COLLATE "C" NOT NULL,
      expires_at bigint NOT NULL
    )"#,
        r"CREATE INDEX identity_links_by_expiry ON identity_links (expires_at)",
    ],
    &[
        // When an organization's purge began (DESIGN.md, "Ending"): from then on its rows are
        // being deleted, or are gone. Only the purge writes it, once, and every organization made
        // before is live. The build before ignores the column, so it serves beside this version
        // unchanged.
        r"ALTER TABLE tenants ADD COLUMN purged_at bigint",
    ],
    &[
        // When the reconciling job may next claim a budget that is due (DESIGN.md,
        // "Concurrency"): ten seconds after the change that marked it, so the reservations in
        // flight then have committed, or a minute after the job claimed it, so a pass that failed
        // or never finished is claimed again. And how many times a change has marked it due, so
        // a pass clears only the marks it began after. The defaults make every budget due now,
        // and a budget the build before marks or defines claimable at once, so that build serves
        // beside this version unchanged.
        r"ALTER TABLE budgets ADD COLUMN due_at bigint NOT NULL DEFAULT 0,
      ADD COLUMN due_marks bigint NOT NULL DEFAULT 0",
        // When the job last claimed a budget, 0 for never, so a claim's order is one index
        // range. The build before defines budgets without it, and gets the default.
        r"UPDATE budgets SET reconciled_at = 0 WHERE reconciled_at IS NULL",
        r"ALTER TABLE budgets ALTER COLUMN reconciled_at SET DEFAULT 0,
      ALTER COLUMN reconciled_at SET NOT NULL",
        // The job's turns, in the order it takes them: the due budgets, then the rest, each by
        // when it was last claimed. The table holds a row per budget, not per reservation, so
        // building the index holds off writes to it only for a moment.
        r"CREATE INDEX budgets_by_turn ON budgets (reconcile_due, reconciled_at, tenant_id, id)",
    ],
    &[
        // A guard a statement calls to fail itself, and so write nothing, unless `ok`: it raises
        // SQLSTATE TG001, a code no other error has, so the caller knows the failure for its own.
        // A reservation that writes as one statement, with no transaction around it, calls it
        // last, so the statement commits only a whole grant (DESIGN.md, "Concurrency"). The build
        // before never calls it, so it serves beside this version unchanged.
        r"CREATE FUNCTION abort_unless(ok boolean, message text) RETURNS boolean
      LANGUAGE plpgsql AS $$
    BEGIN
      IF ok IS NOT TRUE THEN
        RAISE EXCEPTION USING ERRCODE = 'TG001', MESSAGE = message;
      END IF;
      RETURN true;
    END
    $$",
    ],
    &[
        // Budget alerts (DESIGN.md, "Alerts"). Each budget's alerts: spend reaching, or on pace
        // to reach, a percent of its limit. They go with their budget, so the build before,
        // which knows nothing of them, still removes budgets as it did.
        r#"CREATE TABLE budget_alerts (
      tenant_id text COLLATE "C" NOT NULL,
      budget_id text COLLATE "C" NOT NULL,
      kind text COLLATE "C" NOT NULL,
      percent integer NOT NULL,
      PRIMARY KEY (tenant_id, budget_id, kind, percent),
      FOREIGN KEY (tenant_id, budget_id) REFERENCES budgets (tenant_id, id) ON DELETE CASCADE
    )"#,
        // Every budget there is gets the alerts a new one is defined with, if its windows are a
        // day or longer, whatever its status: one frozen or archived now is mailed about only once
        // it is active again. A budget the build before defines while the two run side by side
        // has none, and its admins can add them.
        r"INSERT INTO budget_alerts (tenant_id, budget_id, kind, percent)
      SELECT b.tenant_id, b.id, a.kind, 100
      FROM budgets b, (VALUES ('spent'), ('pace')) AS a (kind)
      WHERE b.window_length ->> '_tag' = 'Months'
        OR (b.window_length ->> '_tag' = 'Duration'
            AND (b.window_length ->> 'milliseconds')::bigint >= 86400000)",
        // Each time an alert fired: once for a budget's alert, window, split, and limit, which
        // the key holds, so a limit changed in the window arms the alert again. The job keeps a
        // budget's firings of its current window and the one before, and deletes older ones as
        // it records new ones.
        r#"CREATE TABLE alert_firings (
      tenant_id text COLLATE "C" NOT NULL,
      budget_id text COLLATE "C" NOT NULL,
      kind text COLLATE "C" NOT NULL,
      percent integer NOT NULL,
      window_start bigint NOT NULL,
      split jsonb NOT NULL,
      limit_quantity bigint NOT NULL,
      fired_at bigint NOT NULL,
      PRIMARY KEY (tenant_id, budget_id, kind, percent, window_start, split, limit_quantity),
      FOREIGN KEY (tenant_id, budget_id) REFERENCES budgets (tenant_id, id) ON DELETE CASCADE
    )"#,
        // Mail to send, and mail sent or given up on, kept a week. A sender claims what is due
        // and unsent, so the index holds only those. An organization's mail names it, so its
        // purge finds it; mail that is no organization's has none.
        r#"CREATE TABLE outbox (
      id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
      tenant_id text COLLATE "C" REFERENCES tenants (id),
      recipient text COLLATE "C" NOT NULL,
      subject text NOT NULL,
      body text NOT NULL,
      kind text COLLATE "C" NOT NULL,
      created_at bigint NOT NULL,
      due_at bigint NOT NULL,
      attempts integer NOT NULL DEFAULT 0,
      sent_at bigint,
      failed_at bigint,
      last_error text
    )"#,
        r"CREATE INDEX outbox_due ON outbox (due_at) WHERE sent_at IS NULL AND failed_at IS NULL",
        // The day's confirmation links, which setting an alert address counts against its caps.
        r"CREATE INDEX outbox_confirmations ON outbox (created_at)
      WHERE kind = 'alert_address_confirmation'",
        // Each organization's alert address: one, such as a team's list, which its alerts are
        // mailed to once someone there has confirmed it. Until then it holds the SHA-256 of the
        // token its confirmation link carries, and when that expires; confirming clears both.
        r#"CREATE TABLE alert_addresses (
      tenant_id text COLLATE "C" PRIMARY KEY REFERENCES tenants (id),
      address text COLLATE "C" NOT NULL,
      set_at bigint NOT NULL,
      confirmed_at bigint,
      token_hash text COLLATE "C" UNIQUE,
      token_expires_at bigint
    )"#,
        // Whether each member wants budget alerts: true or false as they chose, or null, as every
        // membership starts, for the default by role. The build before ignores it.
        r"ALTER TABLE memberships ADD COLUMN budget_alerts boolean",
    ],
    &[
        // Each reservation a budget denied (DESIGN.md, "Request"): when, and nothing else. A
        // granted reservation is its own row in `reservations`; a denial writes nothing there, so
        // this is its only record, which an organization's requests count alongside grants.
        // Rows are only added, counted by time, and deleted by time (retention, or the
        // organization's purge), so the key leads with the time; `id` only tells apart two
        // denials in the same millisecond. The build before ignores the table, so it serves beside
        // this version, and the denials it makes while both run go uncounted.
        r#"CREATE TABLE denials (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      denied_at bigint NOT NULL,
      id bigint GENERATED ALWAYS AS IDENTITY,
      PRIMARY KEY (tenant_id, denied_at, id)
    )"#,
    ],
    &[
        // Who a mail was sent at the word of, where a person asked for it: the admin who invited
        // its recipient. Invitation mail is capped per inviter, across every organization, and
        // names them, so erasing them deletes it. The build before leaves it null.
        r#"ALTER TABLE outbox ADD COLUMN requested_by text COLLATE "C" REFERENCES people (id)"#,
        // The day's invitation mail, which inviting someone counts against its caps.
        r"CREATE INDEX outbox_invitations ON outbox (created_at) WHERE kind = 'invitation'",
    ],
    // 16: budget alerts posted to Slack channels. The build before ignores every table here: a
    // budget or app it removes takes its channels' choices of it with it, and a session that
    // signs out takes the channel additions it started (`ON DELETE CASCADE`).
    &[
        // Each Slack channel an organization's budget alerts are posted to, by Slack's ids for its
        // workspace and itself: its names as Slack gave them when it was added, the webhook that
        // posts to it (a secret, never read back out), whether it gets every budget's alerts, and
        // why Slack stopped taking its posts, if it did, which adding it again clears.
        r#"CREATE TABLE slack_channels (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      workspace_id text COLLATE "C" NOT NULL,
      channel_id text COLLATE "C" NOT NULL,
      workspace text NOT NULL,
      channel text NOT NULL,
      webhook text NOT NULL,
      all_budgets boolean NOT NULL,
      added_at bigint NOT NULL,
      problem text COLLATE "C",
      PRIMARY KEY (tenant_id, workspace_id, channel_id)
    )"#,
        // The budgets a channel that doesn't get every budget's alerts gets, and the apps whose
        // budgets it gets. Removing the budget or app removes the choice.
        r#"CREATE TABLE slack_channel_budgets (
      tenant_id text COLLATE "C" NOT NULL,
      workspace_id text COLLATE "C" NOT NULL,
      channel_id text COLLATE "C" NOT NULL,
      budget_id text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, workspace_id, channel_id, budget_id),
      FOREIGN KEY (tenant_id, workspace_id, channel_id)
        REFERENCES slack_channels (tenant_id, workspace_id, channel_id) ON DELETE CASCADE,
      FOREIGN KEY (tenant_id, budget_id) REFERENCES budgets (tenant_id, id) ON DELETE CASCADE
    )"#,
        r"CREATE INDEX slack_channel_budgets_by_budget ON slack_channel_budgets (tenant_id, budget_id)",
        r#"CREATE TABLE slack_channel_apps (
      tenant_id text COLLATE "C" NOT NULL,
      workspace_id text COLLATE "C" NOT NULL,
      channel_id text COLLATE "C" NOT NULL,
      app_id text COLLATE "C" NOT NULL,
      PRIMARY KEY (tenant_id, workspace_id, channel_id, app_id),
      FOREIGN KEY (tenant_id, workspace_id, channel_id)
        REFERENCES slack_channels (tenant_id, workspace_id, channel_id) ON DELETE CASCADE,
      FOREIGN KEY (tenant_id, app_id) REFERENCES apps (tenant_id, id) ON DELETE CASCADE
    )"#,
        r"CREATE INDEX slack_channel_apps_by_app ON slack_channel_apps (tenant_id, app_id)",
        // A channel an admin is adding, from the moment Tidegate sends them to Slack to the
        // moment Slack sends them back: by the SHA-256 of the `state` Slack hands back, with the
        // session that started it, which the callback acts as, and which budgets' alerts the
        // channel is to get. Good for ten minutes, and once.
        r#"CREATE TABLE slack_installs (
      state_hash text COLLATE "C" PRIMARY KEY,
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      session_hash text COLLATE "C" NOT NULL REFERENCES sessions (hash) ON DELETE CASCADE,
      alerts jsonb NOT NULL,
      expires_at bigint NOT NULL
    )"#,
        // Posts to send to Slack channels, and posts sent or given up on, kept a week, as the
        // mail's outbox keeps mail. Removing the channel removes its posts.
        r#"CREATE TABLE slack_outbox (
      id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
      tenant_id text COLLATE "C" NOT NULL,
      workspace_id text COLLATE "C" NOT NULL,
      channel_id text COLLATE "C" NOT NULL,
      payload jsonb NOT NULL,
      kind text COLLATE "C" NOT NULL,
      created_at bigint NOT NULL,
      due_at bigint NOT NULL,
      attempts integer NOT NULL DEFAULT 0,
      sent_at bigint,
      failed_at bigint,
      last_error text,
      FOREIGN KEY (tenant_id, workspace_id, channel_id)
        REFERENCES slack_channels (tenant_id, workspace_id, channel_id) ON DELETE CASCADE
    )"#,
        r"CREATE INDEX slack_outbox_due ON slack_outbox (due_at)
      WHERE sent_at IS NULL AND failed_at IS NULL",
        r"CREATE INDEX slack_outbox_by_channel ON slack_outbox (tenant_id, workspace_id, channel_id)",
    ],
    // 17: how many revisions of the defaults each organization has had.
    &[
        // How many revisions of the defaults (`tidegate_domain::defaults`) each organization has
        // had, which `tidegate migrate` brings up to the build's. The build before gives a new
        // organization revision 1's meters, the only revision it knows, and doesn't name the
        // column, so its default is 1. An organization made before default meters has had none:
        // its history doesn't start with Tidegate defining a meter, as every organization made
        // with them does. A purged one's history is gone, and it is never given any.
        r"ALTER TABLE tenants ADD COLUMN defaults integer NOT NULL DEFAULT 1",
        r"UPDATE tenants t SET defaults = 0
      WHERE NOT EXISTS (
        SELECT 1 FROM changes c
        WHERE c.tenant_id = t.id AND c.sequence = 1
          AND c.actor ->> '_tag' = 'Deployment' AND c.change ->> '_tag' = 'MeterDefined'
      )",
    ],
    // 18: GitHub Actions, metered and enforced by the GitHub App.
    &[
        // GitHub Actions (DESIGN.md, "GitHub Actions"). Each installation of the GitHub App
        // connected to an organization, which spends through a key of the organization's made
        // with it: revoking the key deletes the connection, and with it its jobs, runs, and
        // durations. An installation is connected to one organization at most (`id` alone is
        // unique). `settings` is a `GitHubSettings`. The build before ignores all four tables.
        r#"CREATE TABLE github_installations (
      tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
      id bigint NOT NULL UNIQUE,
      key_id text COLLATE "C" NOT NULL,
      account_id bigint NOT NULL,
      account_login text COLLATE "C" NOT NULL,
      account_kind text COLLATE "C" NOT NULL,
      settings jsonb NOT NULL,
      connected_at bigint NOT NULL,
      uninstalled_at bigint,
      PRIMARY KEY (tenant_id, id),
      UNIQUE (tenant_id, key_id),
      FOREIGN KEY (tenant_id, key_id) REFERENCES api_keys (tenant_id, id) ON DELETE CASCADE
    )"#,
        // A workflow run's facts that its jobs' labels need, from its `workflow_run` delivery
        // or, failing one, GitHub's API.
        r#"CREATE TABLE github_runs (
      tenant_id text COLLATE "C" NOT NULL,
      installation_id bigint NOT NULL,
      id bigint NOT NULL,
      workflow text NOT NULL,
      event text NOT NULL,
      actor text NOT NULL,
      seen_at bigint NOT NULL,
      PRIMARY KEY (tenant_id, id),
      FOREIGN KEY (tenant_id, installation_id)
        REFERENCES github_installations (tenant_id, id) ON DELETE CASCADE
    )"#,
        r"CREATE INDEX github_runs_by_seen ON github_runs (seen_at)",
        // Each job of a connected installation: the facts its deliveries brought (completion's
        // three columns set together, once), and the worker's progress on it. `version` moves on
        // with each fact that changes, so a step guarded by the version it read leaves a job a
        // delivery changed meanwhile due. `plan` is the `ReserveRequest` written before it is
        // sent. `due_at` is null once there is nothing to do; `lease` and `leased_until` hold a
        // claimed job from the other replicas.
        r#"CREATE TABLE github_jobs (
      tenant_id text COLLATE "C" NOT NULL,
      installation_id bigint NOT NULL,
      id bigint NOT NULL,
      run_id bigint NOT NULL,
      run_attempt bigint NOT NULL,
      repository text NOT NULL,
      public_repo boolean NOT NULL,
      workflow_name text NOT NULL,
      name text NOT NULL,
      branch text,
      labels jsonb NOT NULL,
      started_at bigint,
      completed_at bigint,
      ran boolean,
      version bigint NOT NULL DEFAULT 1,
      plan jsonb,
      meter_id text COLLATE "C",
      outcome text COLLATE "C",
      reason text COLLATE "C",
      cancelled boolean NOT NULL DEFAULT false,
      settled boolean NOT NULL DEFAULT false,
      due_at bigint,
      lease text COLLATE "C",
      leased_until bigint,
      tries integer NOT NULL DEFAULT 0,
      last_error text,
      seen_at bigint NOT NULL,
      PRIMARY KEY (tenant_id, id),
      FOREIGN KEY (tenant_id, installation_id)
        REFERENCES github_installations (tenant_id, id) ON DELETE CASCADE
    )"#,
        r"CREATE INDEX github_jobs_due ON github_jobs (due_at) WHERE due_at IS NOT NULL",
        r"CREATE INDEX github_jobs_by_installation ON github_jobs (tenant_id, installation_id, seen_at)",
        r"CREATE INDEX github_jobs_by_seen ON github_jobs (seen_at)",
        // Each job's last ten runs' minutes, newest first, which its estimate reads: a job is its
        // repository, its workflow's name, and its own name.
        r#"CREATE TABLE github_durations (
      tenant_id text COLLATE "C" NOT NULL,
      installation_id bigint NOT NULL,
      repository text COLLATE "C" NOT NULL,
      workflow_name text COLLATE "C" NOT NULL,
      job text COLLATE "C" NOT NULL,
      minutes bigint[] NOT NULL,
      updated_at bigint NOT NULL,
      PRIMARY KEY (tenant_id, installation_id, repository, workflow_name, job),
      FOREIGN KEY (tenant_id, installation_id)
        REFERENCES github_installations (tenant_id, id) ON DELETE CASCADE
    )"#,
        r"CREATE INDEX github_durations_by_update ON github_durations (updated_at)",
    ],
    // 19: budget names. Every budget is named by its id, as each was before; no two budgets in
    // effect share a name, ignoring case.
    &[
        // A budget's name, as people see it, and the name in lower case, which no two budgets in
        // effect share. The server works the lower case out (`BudgetName::key`), since Postgres's
        // `lower` under "C" lowers only ASCII; an id is ASCII, so `lower` makes the same of it.
        r#"ALTER TABLE budgets ADD COLUMN name text COLLATE "C", ADD COLUMN name_key text COLLATE "C""#,
        r"UPDATE budgets SET name = id, name_key = lower(id)",
        // Ids are compared byte for byte, so two budgets in effect may have ids that differ only
        // in case; each after the first, by id, is named with its place among them, as
        // `Daily (2)`, which no id can be, since an id has no spaces. Its first 120 characters
        // leave room for the place within a name's 128.
        r"UPDATE budgets b
      SET name = left(b.id, 120) || ' (' || d.place || ')',
          name_key = lower(left(b.id, 120)) || ' (' || d.place || ')'
      FROM (
        SELECT tenant_id, id,
               row_number() OVER (PARTITION BY tenant_id, lower(id) ORDER BY id) AS place
        FROM budgets WHERE status <> 'archived'
      ) d
      WHERE d.place > 1 AND b.tenant_id = d.tenant_id AND b.id = d.id",
        r"ALTER TABLE budgets ALTER COLUMN name SET NOT NULL, ALTER COLUMN name_key SET NOT NULL",
        // The build before inserts budgets without a name: each is named by its id, as that
        // build shows it.
        r"CREATE FUNCTION budgets_named_by_id() RETURNS trigger
      LANGUAGE plpgsql AS $$
    BEGIN
      IF NEW.name IS NULL THEN
        NEW.name := NEW.id;
        NEW.name_key := lower(NEW.id);
      END IF;
      RETURN NEW;
    END
    $$",
        r"CREATE TRIGGER budgets_named_by_id BEFORE INSERT ON budgets
      FOR EACH ROW EXECUTE FUNCTION budgets_named_by_id()",
        r"CREATE UNIQUE INDEX budgets_names_in_effect ON budgets (tenant_id, name_key)
      WHERE status <> 'archived'",
    ],
    // 20: list prices, the deployment's. `tidegate migrate` writes the default meters and their
    // list prices here on every deploy (`crate::defaults`); they price a default meter for every
    // organization that has it as defined, until the first of the organization's own prices for
    // it. The prices revision 3 copied into each organization stay its own until version 22
    // removes them, so the build before, which reads only `prices`, keeps every price it had.
    &[
        r#"CREATE TABLE default_meters (
      id text COLLATE "C" PRIMARY KEY,
      vendor text COLLATE "C" NOT NULL,
      vendor_meter text COLLATE "C" NOT NULL
    )"#,
        r#"CREATE TABLE default_prices (
      meter_id text COLLATE "C" NOT NULL REFERENCES default_meters (id),
      starts_at bigint NOT NULL,
      microdollars bigint NOT NULL,
      units bigint NOT NULL,
      PRIMARY KEY (meter_id, starts_at)
    )"#,
        // Every price in effect for each organization's meters: its own, and, for a meter it has
        // as the defaults define it, each list price that starts before its own first, marked
        // `listed`. Every read of a price reads this; setting and removing one writes `prices`.
        r"CREATE VIEW tenant_prices AS
      SELECT p.tenant_id, p.meter_id, p.starts_at, p.microdollars, p.units, false AS listed
      FROM prices p
      UNION ALL
      SELECT m.tenant_id, m.id, d.starts_at, d.microdollars, d.units, true
      FROM meters m
      JOIN default_meters dm
        ON dm.id = m.id AND dm.vendor = m.vendor AND dm.vendor_meter = m.vendor_meter
      JOIN default_prices d ON d.meter_id = m.id
      WHERE NOT EXISTS (
        SELECT 1 FROM prices o
        WHERE o.tenant_id = m.tenant_id AND o.meter_id = m.id AND o.starts_at <= d.starts_at
      )",
        // A budget in micro-dollars whose meter's first price is a list price holds the meter's
        // list prices, which are never removed, rather than one of the organization's: null.
        r"ALTER TABLE budget_meters ALTER COLUMN price_from DROP NOT NULL",
    ],
    // 21: price tiers. A price may rise for a large request, such as a long prompt: each step
    // prices every unit of a request whose quantities on the tiers' meters add up to its `from`.
    &[
        // A price's tiers, null for a price without any, as every price before this version is:
        // the meters they add up, and each step's start and rate, in order. They are the price's
        // own, so they come and go with its row, and the build before, which neither writes nor
        // reads them, sets and removes prices as it did. While it serves beside this version, a
        // reservation it prices pays the ordinary rate, which no tenant has a tier to differ from
        // until the defaults or an admin set one.
        r#"ALTER TABLE prices ADD COLUMN tier_meters text[] COLLATE "C",
      ADD COLUMN tier_from bigint[], ADD COLUMN tier_microdollars bigint[],
      ADD COLUMN tier_units bigint[]"#,
        // A list price's tiers, the same way, which `tidegate migrate` writes with it.
        r#"ALTER TABLE default_prices ADD COLUMN tier_meters text[] COLLATE "C",
      ADD COLUMN tier_from bigint[], ADD COLUMN tier_microdollars bigint[],
      ADD COLUMN tier_units bigint[]"#,
        // Every price in effect, as version 20 has it, with its tiers after its other columns, so
        // the build before reads the view as it did.
        r"CREATE OR REPLACE VIEW tenant_prices AS
      SELECT p.tenant_id, p.meter_id, p.starts_at, p.microdollars, p.units, false AS listed,
        p.tier_meters, p.tier_from, p.tier_microdollars, p.tier_units
      FROM prices p
      UNION ALL
      SELECT m.tenant_id, m.id, d.starts_at, d.microdollars, d.units, true,
        d.tier_meters, d.tier_from, d.tier_microdollars, d.tier_units
      FROM meters m
      JOIN default_meters dm
        ON dm.id = m.id AND dm.vendor = m.vendor AND dm.vendor_meter = m.vendor_meter
      JOIN default_prices d ON d.meter_id = m.id
      WHERE NOT EXISTS (
        SELECT 1 FROM prices o
        WHERE o.tenant_id = m.tenant_id AND o.meter_id = m.id AND o.starts_at <= d.starts_at
      )",
        // The step of its price's tiers a reservation line reached (0 for none, so the ordinary
        // rate): of the meter's price in effect at `at`, how many steps start at or below the
        // reservation's total on the tiers' meters, each line at its actual quantity, or its
        // estimate until it settles. `Price::step_for` is the same rule in Rust, which a
        // reservation prices by; settling works it out from the actual quantities it is given,
        // in its own statement. A spend report and a budget in units read spend by it.
        r"CREATE FUNCTION price_step(tenant text, reservation text, meter text, at bigint)
      RETURNS integer LANGUAGE sql STABLE AS $$
    SELECT coalesce((
      SELECT (SELECT count(*) FROM unnest(p.tier_from) AS f (quantity)
              WHERE f.quantity <= (SELECT coalesce(sum(coalesce(l.actual, l.estimate)), 0)
                                   FROM reservation_lines l
                                   WHERE l.tenant_id = $1 AND l.reservation_id = $2
                                     AND l.meter_id = ANY (p.tier_meters)))
      FROM tenant_prices p
      WHERE p.tenant_id = $1 AND p.meter_id = $3 AND p.starts_at <= $4
      ORDER BY p.starts_at DESC LIMIT 1
    ), 0)::integer
    $$",
    ],
    // 22: removes the list prices revision 3 copied into each organization, so its meters read
    // the deployment's list prices, which Tidegate keeps current, as version 20 made them.
    // A copy is a price Tidegate's history records setting at that cost, that no one else has
    // set or removed since; and only a meter whose own prices are all copies loses them, since
    // removing one beside a price of the organization's own would hide the list prices after
    // that one. Each budget holding a copy holds the list prices instead, and is marked due, so
    // the job recounts its spend at them.
    &[
        // The build before version 20 reads only `prices`, so without the copies it would leave
        // those meters unpriced. Every build from version 20 names its sessions
        // `tidegate-<version>`, so this refuses while one of the build before is connected.
        r"DO $$
    BEGIN
      IF EXISTS (
        SELECT FROM pg_stat_activity
        WHERE application_name IN ('tidegate', 'tidegate-19') AND datname = current_database()
          AND pid <> pg_backend_pid()
      ) THEN
        RAISE EXCEPTION 'a replica of the build before schema 20 is still connected (application_name tidegate-19): let the deploy of schema 20 finish, then migrate';
      END IF;
    END
    $$",
        r#"CREATE TEMPORARY TABLE price_copies ON COMMIT DROP AS
      SELECT p.tenant_id, p.meter_id, p.starts_at FROM prices p
      WHERE p.tier_meters IS NULL
      AND EXISTS (
        SELECT FROM changes c
        WHERE c.tenant_id = p.tenant_id
          AND c.actor = '{"_tag": "Deployment", "label": "Tidegate"}'::jsonb
          AND c.change = jsonb_build_object('_tag', 'PriceSet', 'price', jsonb_build_object(
            'meter', p.meter_id, 'startsAt', p.starts_at,
            'microdollars', p.microdollars, 'units', p.units))
      )
      AND NOT EXISTS (
        SELECT FROM changes c
        WHERE c.tenant_id = p.tenant_id
          AND c.change ->> '_tag' IN ('PriceSet', 'PriceRemoved')
          AND c.change -> 'price' ->> 'meter' = p.meter_id
          AND (c.change -> 'price' ->> 'startsAt')::bigint = p.starts_at
          AND c.actor <> '{"_tag": "Deployment", "label": "Tidegate"}'::jsonb
      )"#,
        r"DELETE FROM price_copies k
      WHERE EXISTS (
        SELECT FROM prices p
        WHERE p.tenant_id = k.tenant_id AND p.meter_id = k.meter_id
          AND NOT EXISTS (
            SELECT FROM price_copies o
            WHERE o.tenant_id = p.tenant_id AND o.meter_id = p.meter_id
              AND o.starts_at = p.starts_at
          )
      )",
        // Taken by organization, then id, as every writer of several budgets takes them.
        r#"WITH held AS (
        SELECT DISTINCT bm.tenant_id, bm.budget_id FROM budget_meters bm
        JOIN price_copies k
          ON k.tenant_id = bm.tenant_id AND k.meter_id = bm.meter_id
         AND k.starts_at = bm.price_from
      ), due AS (
        SELECT b.tenant_id, b.id FROM budgets b
        JOIN held h ON h.tenant_id = b.tenant_id AND h.budget_id = b.id
        ORDER BY b.tenant_id, b.id COLLATE "C" FOR NO KEY UPDATE OF b
      )
      UPDATE budgets b SET reconcile_due = true, due_marks = b.due_marks + 1
      FROM due WHERE b.tenant_id = due.tenant_id AND b.id = due.id"#,
        r"UPDATE budget_meters bm SET price_from = NULL
      FROM price_copies k
      WHERE k.tenant_id = bm.tenant_id AND k.meter_id = bm.meter_id
        AND k.starts_at = bm.price_from",
        r"DELETE FROM prices p USING price_copies k
      WHERE p.tenant_id = k.tenant_id AND p.meter_id = k.meter_id AND p.starts_at = k.starts_at",
    ],
    // 23: Slack channels that get the organization's access changes, and channels that get no
    // budget's alerts. Both columns default to what every channel the build before added gets:
    // budget alerts, and no access changes. The build before names neither, so a channel it adds
    // or adds again keeps what they held, and its alert job never posts to a channel of no
    // budgets (one with neither `all_budgets` nor a choice), as it never did.
    &[
        // Whether a channel gets access changes: a post as a person is added, joins, changes
        // role, leaves, or is removed, and as a key is created or revoked.
        r"ALTER TABLE slack_channels ADD COLUMN access_changes boolean NOT NULL DEFAULT false",
        // Whether a channel that doesn't get every budget's alerts was set to get none, rather
        // than chosen budgets and apps: a channel of chosen ones whose choices were all removed
        // has none left but was set to get them.
        r"ALTER TABLE slack_channels ADD COLUMN no_budgets boolean NOT NULL DEFAULT false",
        // Whether the channel an admin is adding is to get access changes.
        r"ALTER TABLE slack_installs ADD COLUMN access_changes boolean NOT NULL DEFAULT false",
    ],
    // 24: the mailbox each mail goes to, which the day's mail caps count by.
    &[
        // `Email::mailbox` of the recipient, so an address and its tags share one mailbox. Null
        // for mail queued before this version and by the build before, which the caps count by
        // its recipient; mail is kept a week, and the caps look back a day.
        r#"ALTER TABLE outbox ADD COLUMN mailbox text COLLATE "C""#,
    ],
    // 25: the GitHub App cancels a denied job's run by force if it is still going five minutes
    // after its cancellation, and tells whether another caller's reservation is the job's by its
    // branch too. The build before names none of these columns: it still reads and writes
    // `cancelled`, which this build writes with `cancelled_at`, so it doesn't cancel such a run
    // again, and a run it cancels isn't cancelled by force.
    &[
        // When GitHub answered the run's cancellation, in epoch milliseconds.
        r"ALTER TABLE github_jobs ADD COLUMN cancelled_at bigint",
        // Whether GitHub has accepted its cancellation by force.
        r"ALTER TABLE github_jobs ADD COLUMN force_cancelled boolean NOT NULL DEFAULT false",
        // The repository's default branch, or null for a job a build before this one recorded.
        r"ALTER TABLE github_jobs ADD COLUMN default_branch text",
    ],
    // 26: since when an agent has been unused, with no code and no grant, so that clearing can tell
    // how long it has been, where `created_at` says only how old it is; and indexes for clearing the
    // unused ones: by when each registered, to find the newest, by how long each has been unused, and
    // by client on what refers to them, to find the ones in use and to check those references as a
    // client goes. The build before sets none of it: clearing corrects it for an agent that build
    // lets in.
    &[
        // In epoch milliseconds; null while the agent is in use, or until clearing next looks.
        r"ALTER TABLE oauth_clients ADD COLUMN unused_since bigint",
        r"CREATE INDEX oauth_clients_by_time ON oauth_clients (created_at)",
        r"CREATE INDEX oauth_clients_unused ON oauth_clients (unused_since, created_at)",
        r"CREATE INDEX oauth_codes_by_client ON oauth_codes (client_id)",
        r"CREATE INDEX oauth_grants_by_client ON oauth_grants (client_id)",
    ],
];

/// A sequence of migrations, recorded in a table of its own: Tidegate's ([`TIDEGATE`]), or a
/// deployment's, beside it.
#[derive(Clone, Copy, Debug)]
pub struct Migrations {
    /// The Postgres schema the sequence's table is in, which the runner creates if it is missing;
    /// `None` for the search path's, as Tidegate's own are. A deployment's names its own, so its
    /// table never meets Tidegate's, and its statements name their tables in it.
    pub schema: Option<&'static str>,
    /// The table with a row per applied version, such as `schema_migrations`.
    pub table: &'static str,
    /// Each entry migrates one version, a statement at a time, starting at version 1; entries
    /// are only ever appended.
    pub versions: &'static [&'static [&'static str]],
    /// The version this build needs: `serve` refuses to start on an older one, and `/ready`
    /// reports one, and [`Migrations::migrate`] applies every version up to it.
    pub required: i32,
}

/// Tidegate's own schema: its sequence in `schema_migrations`, on the search path.
pub const TIDEGATE: Migrations = Migrations {
    schema: None,
    table: "schema_migrations",
    versions: MIGRATIONS,
    required: REQUIRED_VERSION,
};

/// Why the schema's version couldn't be read, or a migration failed.
#[derive(Debug, Snafu)]
pub enum MigrationError {
    /// A statement failed.
    #[snafu(display("{doing} failed"))]
    Statement {
        /// What the runner was doing, such as `applying version 3`.
        doing: String,
        /// The failure.
        source: sqlx::Error,
    },
}

/// Tidegate's schema's version: [`Migrations::version`] of [`TIDEGATE`].
pub async fn schema_version(pool: &PgPool) -> Result<i32, MigrationError> {
    TIDEGATE.version(pool).await
}

/// Applies every migration Tidegate's schema lacks: [`Migrations::migrate`] of [`TIDEGATE`].
pub async fn migrate(pool: &PgPool) -> Result<i32, MigrationError> {
    TIDEGATE.migrate(pool).await
}

/// [`migrate`], stopping at `target`: [`Migrations::migrate_to`] of [`TIDEGATE`].
pub async fn migrate_to(pool: &PgPool, target: i32) -> Result<i32, MigrationError> {
    TIDEGATE.migrate_to(pool, target).await
}

impl Migrations {
    /// How messages name the sequence's schema: `schema` for Tidegate's, so they read "the
    /// database's schema is version 5", and `<schema> schema` for one in a Postgres schema of
    /// its own.
    pub fn label(&self) -> String {
        match self.schema {
            None => "schema".to_owned(),
            Some(schema) => format!("{schema} schema"),
        }
    }

    /// The table's name as messages give it: `schema_migrations`, or `<schema>.<table>`.
    fn table_name(&self) -> String {
        match self.schema {
            None => self.table.to_owned(),
            Some(schema) => format!("{schema}.{}", self.table),
        }
    }

    /// The table's name as SQL names it, each part quoted, so no name can be read as anything
    /// but one.
    fn table_sql(&self) -> String {
        match self.schema {
            None => quoted(self.table),
            Some(schema) => format!("{}.{}", quoted(schema), quoted(self.table)),
        }
    }

    /// The sequence's version: the highest version in its table, or 0 when the table isn't
    /// there (for Tidegate's, when it isn't on the search path).
    pub async fn version(&self, pool: &PgPool) -> Result<i32, MigrationError> {
        // Both statements on one connection, so a readiness probe takes one from the pool, not
        // two.
        let mut conn = self.acquire(pool).await?;
        self.version_on(&mut conn).await
    }

    /// A connection from `pool` to read versions on. Connecting is the first step of finding
    /// the table, and a failure to connect says so.
    pub async fn acquire(&self, pool: &PgPool) -> Result<PoolConnection<Postgres>, MigrationError> {
        pool.acquire().await.context(StatementSnafu {
            doing: format!("finding {}", self.table_name()),
        })
    }

    /// [`Migrations::version`], on a connection the caller holds, so a check of several
    /// sequences takes one connection.
    pub async fn version_on(&self, conn: &mut PgConnection) -> Result<i32, MigrationError> {
        // Two statements, since one can't name a table that may not exist.
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(self.table_sql())
            .fetch_one(&mut *conn)
            .await
            .context(StatementSnafu {
                doing: format!("finding {}", self.table_name()),
            })?;
        if !exists {
            return Ok(0);
        }
        // The table's name is the sequence's own, from code, and quoted.
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT coalesce(max(version), 0) FROM {}",
            self.table_sql()
        )))
        .fetch_one(&mut *conn)
        .await
        .context(StatementSnafu {
            doing: format!("reading the {}'s version", self.label()),
        })
    }

    /// Applies every migration past the sequence's version, up to the version this build needs,
    /// each in its own transaction (its row in the table first, then its statements), and
    /// returns the version after. The schema and the table themselves are created first, each
    /// in a statement of its own, outside any migration's transaction.
    ///
    /// Runs may overlap, as when two replicas start at once: a run that finds another applying
    /// the same version waits on that version's row until the other commits, then leaves the
    /// version to it and goes on to the next. If the other rolls back instead, this run applies
    /// the version itself. Either way each version is applied once, in order.
    pub async fn migrate(&self, pool: &PgPool) -> Result<i32, MigrationError> {
        self.migrate_to(pool, self.required).await
    }

    /// [`Migrations::migrate`], stopping at `target`: the schema an older server left behind,
    /// for the tests of the migrations that follow it. A schema already past `target` is left as
    /// it is.
    pub async fn migrate_to(&self, pool: &PgPool, target: i32) -> Result<i32, MigrationError> {
        self.create_table(pool).await?;
        let applied = self.version(pool).await?;
        for (version, statements) in (1..).zip(self.versions) {
            if version <= applied || version > target {
                continue;
            }
            self.apply(pool, version, statements).await?;
        }
        self.version(pool).await
    }

    /// Creates the schema, if the sequence has one, and the table, unless they exist, each in a
    /// statement of its own.
    async fn create_table(&self, pool: &PgPool) -> Result<(), MigrationError> {
        if let Some(schema) = self.schema {
            created(
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                    "CREATE SCHEMA IF NOT EXISTS {}",
                    quoted(schema)
                )))
                .execute(pool)
                .await,
                format!("creating the {schema} schema"),
            )?;
        }
        created(
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "CREATE TABLE IF NOT EXISTS {} (
       version integer PRIMARY KEY,
       applied_at timestamptz NOT NULL DEFAULT now()
     )",
                self.table_sql()
            )))
            .execute(pool)
            .await,
            format!("creating {}", self.table_name()),
        )
    }

    /// Applies one version in a transaction: its row in the table, then its statements.
    async fn apply(
        &self,
        pool: &PgPool,
        version: i32,
        statements: &[&'static str],
    ) -> Result<(), MigrationError> {
        let doing = || match self.schema {
            None => format!("applying version {version}"),
            Some(_) => format!("applying version {version} of the {}", self.label()),
        };
        let mut transaction = pool
            .begin()
            .await
            .context(StatementSnafu { doing: doing() })?;
        // A migration may rewrite every row of a table, and an overlapping run waits on this
        // one's version row for as long as that takes, so neither is held to the pool's
        // timeouts, which are for calls: this transaction gets half an hour for its statements,
        // and for its wait on the version row. Its waits for anything else, such as a table that
        // serving replicas use, keep the pool's lock timeout (set again below), so a migration
        // stuck behind a session gives up, and lets the calls queued behind it through, until
        // Kubernetes retries it.
        sqlx::raw_sql("SET LOCAL statement_timeout = '30min'; SET LOCAL lock_timeout = '30min'")
            .execute(&mut *transaction)
            .await
            .context(StatementSnafu { doing: doing() })?;
        // The row goes first, so an overlapping run waits here, before any of the version's
        // statements, and finds out whether it still has the version to apply.
        let recorded = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO {} (version) VALUES ($1)",
            self.table_sql()
        )))
        .bind(version)
        .execute(&mut *transaction)
        .await;
        match recorded {
            Ok(_) => {}
            Err(error) if is_unique_violation(&error) => {
                // Another run applied this version while this one waited for it.
                return transaction
                    .rollback()
                    .await
                    .context(StatementSnafu { doing: doing() });
            }
            Err(error) => return Err(error).context(StatementSnafu { doing: doing() }),
        }
        sqlx::raw_sql("SET LOCAL lock_timeout TO DEFAULT")
            .execute(&mut *transaction)
            .await
            .context(StatementSnafu { doing: doing() })?;
        for statement in statements {
            sqlx::raw_sql(*statement)
                .execute(&mut *transaction)
                .await
                .context(StatementSnafu { doing: doing() })?;
        }
        transaction
            .commit()
            .await
            .context(StatementSnafu { doing: doing() })
    }
}

/// The outcome of a `CREATE … IF NOT EXISTS`, with another run's creating the same object at
/// the same moment taken as success.
fn created(
    outcome: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
    doing: String,
) -> Result<(), MigrationError> {
    match outcome {
        Ok(_) => Ok(()),
        // `IF NOT EXISTS` doesn't cover another run creating the object at the same moment: this
        // statement then collides with the other's catalog rows once it commits, by which point
        // the object exists. Which error it gets depends on where it collides: a duplicate key on
        // a catalog (`pg_type`, `pg_namespace`) while it waits on the other's row, or the object
        // (42P07 a table, 42P06 a schema) or a table's row type (42710) already existing when the
        // other committed just before it looked.
        Err(error) if is_unique_violation(&error) || is_duplicate_catalog_entry(&error) => Ok(()),
        Err(error) => Err(error).context(StatementSnafu { doing }),
    }
}

/// `name` as a quoted SQL identifier: in double quotes, with each double quote in it doubled.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Whether `error` is Postgres refusing a duplicate key (SQLSTATE 23505).
fn is_unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation)
}

/// Whether `error` is Postgres refusing to create a table (SQLSTATE 42P07), a schema (42P06), or
/// another catalog object, such as a table's row type (42710), that exists.
fn is_duplicate_catalog_entry(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == "42P07" || code == "42P06" || code == "42710")
}
