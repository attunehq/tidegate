//! Ending: purging an organization, and erasing a person. A self-hoster gets deletion requests
//! too: an organization is wound up, and a person asks to be forgotten. Each is the one
//! sanctioned exception to a rule the rest of Tidegate keeps, and nothing else breaks it:
//!
//! - [`purge_organization`] deletes an organization's ledger, people, and history, which nothing
//!   else deletes wholesale, and keeps its `tenants` row, marked purged and renamed, as a
//!   tombstone other rows may still reference: no organization's row is ever deleted.
//! - [`erase_person`] rewrites the email and label the history recorded for a person, the one
//!   rewrite of append-only history, and replaces what identifies them in their `people` row with
//!   placeholders ([`tidegate_domain::ending`]): no person's row is ever deleted either, since
//!   the history names them by id.
//!
//! Neither takes a lock of its own: each locks only the rows it writes, in the statement that
//! writes them, and races are settled by guarded writes and constraints, as everywhere else
//! (DESIGN.md, "Concurrency").

use snafu::{ResultExt, Snafu};
use sqlx::{Connection, PgConnection, PgPool};
use tidegate_domain::ending::{
    ERASED_NAME, PURGED_ORGANIZATION_NAME, erased_email, erased_subject,
};
use tidegate_domain::ids::{Email, PersonId, TenantId};
use tidegate_domain::model::Purged;
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::slack::escape;

use crate::accounts::{self, AccountsError};
use crate::ledger::{BudgetsPurged, Ledger, LedgerError, Pins};
use crate::organizations::Organization;
use crate::slack::PostKind;

/// How many rows one batch of a purge deletes at most: charges of a budget, reservations, or
/// changes in the history. Each batch is its own transaction.
pub const PURGE_BATCH: i64 = 1_000;

/// Why a purge or an erasure failed. Each step it finished stays done; running it again resumes.
#[derive(Debug, Snafu)]
pub enum EndingError {
    /// A statement failed.
    #[snafu(display("{doing} failed"))]
    Query {
        /// What was being done, such as `deleting an organization's keys`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// The ledger failed, deleting a batch of budgets or reservations.
    #[snafu(display("the ledger failed"))]
    Ledger {
        /// The failure.
        source: LedgerError,
    },
    /// An organization read back broke one of today's value rules.
    #[snafu(display("could not read an organization"))]
    Accounts {
        /// The failure.
        source: AccountsError,
    },
}

/// What purging an organization deleted, step by step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OrganizationPurge {
    /// Its API keys.
    pub keys: u64,
    /// Its memberships, and with them their agents' grants and codes.
    pub members: u64,
    /// Its budgets, with their charges and spend.
    pub budgets: BudgetsPurged,
    /// Its reservations, with their lines, and its denials' records.
    pub spend: Purged,
    /// Its meters' prices.
    pub prices: u64,
    /// Its meters.
    pub meters: u64,
    /// Its apps.
    pub apps: u64,
    /// Its retention setting, if it had one.
    pub retention: u64,
    /// Its alert address, if it had one.
    pub alert_address: u64,
    /// Its mail in the outbox, sent or not.
    pub mail: u64,
    /// Its Slack channels, with their posts, sent or not, and the channel additions it left
    /// unfinished.
    pub slack_channels: u64,
    /// The changes in its history.
    pub history: u64,
}

impl OrganizationPurge {
    /// Whether it deleted nothing: the organization was purged already.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Purges `tenant`: marks when its purge began, deletes every row it has but its own, and renames
/// it "Deleted organization", keeping its row as a tombstone. `None` if there is no such
/// organization. Each step runs in batches, each a short transaction of its own, in an order
/// that keeps every step safe while the ones after it haven't run:
///
/// 0. `tenants.purged_at`, now, unless an earlier run set it, which keeps its time. From here on
///    the organization reads as purged ([`crate::organizations::is_purged`]), whatever its name;
///    the statements that delete its memberships and rename it act only on a marked organization.
/// 1. Its keys, then its memberships (and with them their agents' grants and codes), until a
///    round finds neither. This stops every caller first: a reservation finds its key again in
///    the statement that writes, so a deleted key writes nothing; a person's change holds a share
///    of their membership, so its deletion waits for the change, and the person's next call finds
///    none. An organization's admin count moves down with its admins' memberships, to zero: this
///    is the one statement that may take it there.
/// 2. Its budgets, a batch of charges at a time, each budget, once its charges are gone, with its
///    meters, spend, alerts, and their firings. With budgets gone before what they count, a
///    reconciling pass that overlaps the purge fails on a foreign key, changing nothing, and
///    finds nothing left to claim; so does a check of alerts that read the budget before the
///    mark, and would queue its mail.
/// 3. Its denials' records ([`Ledger::purge_denials_batch`]), then its reservations, with their
///    lines ([`Ledger::purge_spend_batch`], with no pins). Its keys are gone, so no reservation is
///    granted or denied after.
/// 4. Its prices, meters, and apps, its retention setting, its alert address, its mail in the
///    outbox, and its Slack channels, with their posts, and the channel additions it left
///    unfinished, after the budgets, so no check of its alerts queues more once this has run.
/// 5. Its history, a batch at a time. `tenants.last_change` stays, as the high-water mark.
/// 6. The rename, last, so the new name comes only once nothing is left. The name marks
///    nothing, since a live organization may carry it too: `purged_at` does.
///
/// Nothing records progress but the mark: what is left is what the next run deletes, so a purge
/// that stops partway, at any step, resumes by running again, and a purge of a purged
/// organization deletes nothing.
///
/// The caller must already refuse every call to the organization: a call that is running as the
/// purge starts can still commit what it writes, within the database timeout, after its step has
/// passed. What such a call wrote either fails a later step on a foreign key (a reservation's
/// lines name its meters) or stays until the purge runs again; nothing it writes is reachable,
/// since no key or member is left to read it.
pub async fn purge_organization(
    pool: &PgPool,
    tenant: &TenantId,
    now: Timestamp,
) -> Result<Option<OrganizationPurge>, EndingError> {
    let mut connection = pool.acquire().await.context(QuerySnafu {
        doing: "acquiring a connection for a purge",
    })?;
    let answer = purge(&mut connection, tenant, now).await;
    if answer.is_err() {
        connection.close_on_drop();
    }
    answer
}

/// [`purge_organization`], on one connection.
async fn purge(
    connection: &mut PgConnection,
    tenant: &TenantId,
    now: Timestamp,
) -> Result<Option<OrganizationPurge>, EndingError> {
    let marked = sqlx::query!(
        "UPDATE tenants SET purged_at = $2 WHERE id = $1 AND purged_at IS NULL",
        tenant.as_str(),
        now.get(),
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "marking the organization purged",
    })?;
    // Marked by an earlier run, or no such organization: a statement of its own tells which.
    if marked.rows_affected() == 0 {
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM tenants WHERE id = $1) AS "exists!""#,
            tenant.as_str(),
        )
        .fetch_one(&mut *connection)
        .await
        .context(QuerySnafu {
            doing: "finding the organization",
        })?;
        if !exists {
            return Ok(None);
        }
    }
    let mut purged = OrganizationPurge::default();
    let (keys, members) = callers(connection, tenant).await?;
    purged.keys = keys;
    purged.members = members;
    let mut ledger = Ledger::new(connection, tenant.clone(), now);
    while let Some(batch) = ledger
        .purge_budgets_batch(PURGE_BATCH)
        .await
        .context(LedgerSnafu)?
    {
        purged.budgets = purged.budgets.plus(batch);
    }
    purged.spend = reservations(&mut ledger).await?;
    let connection = ledger.connection();
    purged.prices = delete_all(
        connection,
        sqlx::query!("DELETE FROM prices WHERE tenant_id = $1", tenant.as_str()),
        "deleting the organization's prices",
    )
    .await?;
    purged.meters = delete_all(
        connection,
        sqlx::query!("DELETE FROM meters WHERE tenant_id = $1", tenant.as_str()),
        "deleting the organization's meters",
    )
    .await?;
    purged.apps = delete_all(
        connection,
        sqlx::query!("DELETE FROM apps WHERE tenant_id = $1", tenant.as_str()),
        "deleting the organization's apps",
    )
    .await?;
    purged.retention = delete_all(
        connection,
        sqlx::query!(
            "DELETE FROM retention WHERE tenant_id = $1",
            tenant.as_str()
        ),
        "deleting the organization's retention",
    )
    .await?;
    purged.alert_address = delete_all(
        connection,
        sqlx::query!(
            "DELETE FROM alert_addresses WHERE tenant_id = $1",
            tenant.as_str()
        ),
        "deleting the organization's alert address",
    )
    .await?;
    purged.mail = delete_all(
        connection,
        sqlx::query!("DELETE FROM outbox WHERE tenant_id = $1", tenant.as_str()),
        "deleting the organization's mail",
    )
    .await?;
    delete_all(
        connection,
        sqlx::query!(
            "DELETE FROM slack_installs WHERE tenant_id = $1",
            tenant.as_str()
        ),
        "deleting the organization's unfinished Slack channel additions",
    )
    .await?;
    purged.slack_channels = delete_all(
        connection,
        sqlx::query!(
            "DELETE FROM slack_channels WHERE tenant_id = $1",
            tenant.as_str()
        ),
        "deleting the organization's Slack channels",
    )
    .await?;
    purged.history = history(connection, tenant).await?;
    sqlx::query!(
        "UPDATE tenants SET name = $2 WHERE id = $1 AND purged_at IS NOT NULL AND name <> $2",
        tenant.as_str(),
        PURGED_ORGANIZATION_NAME,
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "renaming the organization",
    })?;
    Ok(Some(purged))
}

/// Step 1: deletes the organization's keys, then its memberships, again until a round finds
/// neither, and answers how many of each went. A key or member another call added while a round
/// ran (an admin's change already under way) is caught by the next: the membership's deletion
/// waits for every change that holds a share of one, so once a round finds nothing, no change
/// that could add either is still running. A GitHub installation's connection goes with its key,
/// whose foreign key cascades to it, and from it to its jobs, runs, and durations.
async fn callers(
    connection: &mut PgConnection,
    tenant: &TenantId,
) -> Result<(u64, u64), EndingError> {
    let (mut keys, mut members) = (0, 0);
    loop {
        let keys_gone = delete_all(
            connection,
            sqlx::query!("DELETE FROM api_keys WHERE tenant_id = $1", tenant.as_str()),
            "deleting the organization's keys",
        )
        .await?;
        // The memberships are locked in person order, as every change of a membership takes
        // them, and the admin count moves down by the admins among them in the same statement,
        // with no floor: everywhere else it moves down only while it stays above zero, and this
        // is the one place it may reach zero, with no membership left to count, and only in an
        // organization marked purged. Their agents' grants and codes go with them: their foreign
        // keys cascade.
        let members_gone = sqlx::query_scalar!(
            r#"WITH locked AS (
                 SELECT person_id FROM memberships
                 WHERE tenant_id = $1
                   AND EXISTS (SELECT 1 FROM tenants WHERE id = $1 AND purged_at IS NOT NULL)
                 ORDER BY person_id FOR UPDATE
               ), gone AS (
                 DELETE FROM memberships m USING locked l
                 WHERE m.tenant_id = $1 AND m.person_id = l.person_id
                 RETURNING m.role
               ), counted AS (
                 UPDATE tenants
                 SET admins = admins - (SELECT count(*) FROM gone WHERE role = 'admin')::integer
                 WHERE id = $1 AND EXISTS (SELECT 1 FROM gone WHERE role = 'admin')
               )
               SELECT count(*) AS "count!" FROM gone"#,
            tenant.as_str(),
        )
        .fetch_one(&mut *connection)
        .await
        .context(QuerySnafu {
            doing: "deleting the organization's memberships",
        })?;
        let members_gone = members_gone.unsigned_abs();
        keys += keys_gone;
        members += members_gone;
        if keys_gone == 0 && members_gone == 0 {
            return Ok((keys, members));
        }
    }
}

/// Step 3: deletes every denial's record, then every reservation, a batch at a time, with no
/// budget left to pin any. A run passes over a reservation another call holds (a settlement in
/// flight); it runs again from the start until a run finds nothing.
async fn reservations(ledger: &mut Ledger<'_>) -> Result<Purged, EndingError> {
    let mut purged = Purged::default();
    loop {
        let gone = ledger
            .purge_denials_batch(None, PURGE_BATCH)
            .await
            .context(LedgerSnafu)?;
        purged.denials += gone;
        if gone < PURGE_BATCH.unsigned_abs() {
            break;
        }
    }
    loop {
        let mut run = Purged::default();
        let mut after = None;
        loop {
            let batch = ledger
                .purge_spend_batch(None, after.as_ref(), &Pins::none(), PURGE_BATCH)
                .await
                .context(LedgerSnafu)?;
            run = run.plus(batch.purged);
            let Some(next) = batch.next else {
                break;
            };
            after = Some(next);
        }
        purged = purged.plus(run);
        if run.reservations == 0 {
            return Ok(purged);
        }
    }
}

/// Step 5: deletes the organization's history, oldest first, a batch at a time, until none is
/// left, and answers how many changes went.
async fn history(connection: &mut PgConnection, tenant: &TenantId) -> Result<u64, EndingError> {
    let mut gone = 0;
    loop {
        let batch = sqlx::query!(
            "DELETE FROM changes WHERE tenant_id = $1 AND sequence IN (
               SELECT sequence FROM changes WHERE tenant_id = $1 ORDER BY sequence LIMIT $2
             )",
            tenant.as_str(),
            PURGE_BATCH,
        )
        .execute(&mut *connection)
        .await
        .context(QuerySnafu {
            doing: "deleting the organization's history",
        })?
        .rows_affected();
        if batch == 0 {
            return Ok(gone);
        }
        gone += batch;
    }
}

/// Runs a delete of one statement, and answers how many rows it deleted.
async fn delete_all(
    connection: &mut PgConnection,
    statement: sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
    doing: &'static str,
) -> Result<u64, EndingError> {
    Ok(statement
        .execute(&mut *connection)
        .await
        .context(QuerySnafu { doing })?
        .rows_affected())
}

/// What erasing a person came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Erasure {
    /// They are erased.
    Erased(Erased),
    /// No person has the id.
    NoSuchPerson,
    /// They are in these organizations, by name, so nothing changed: they leave, or an admin
    /// removes them, first, since erasing a member would leave an organization with a nameless
    /// person in it, or a nameless admin.
    Member(Vec<Organization>),
}

/// What an erasure changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Erased {
    /// The email they now have, which identifies no one.
    pub email: Email,
    /// How many sessions ended.
    pub sessions: u64,
    /// How many provider accounts they signed in with were unlinked from them.
    pub accounts: u64,
    /// How many mails were deleted from the outbox, sent or not: those to their email, and the
    /// invitations they sent, which name them.
    pub mail: u64,
    /// How many access changes' Slack posts were deleted from the Slack outbox, sent or not:
    /// those that name their email.
    pub posts: u64,
    /// How many places in any organization's history were rewritten: their email where a
    /// change recorded it, and the label they acted under. A change that held them in two
    /// places counts twice.
    pub history: u64,
}

/// Erases `person`, who must be in no organization, in one transaction: replaces their name with
/// "Deleted person", their email with one on a domain that can't receive mail, and their provider
/// subject with one no provider issues ([`tidegate_domain::ending`]), so no sign-in finds the row
/// or links to it by email; ends their sessions; unlinks every provider account they signed in
/// with, and ends their links in progress, so no account finds them; deletes the mail to their
/// email, and the invitations they sent, which name them, from the outbox, sent or not; deletes
/// the access changes' Slack posts that name their email from the Slack outbox, sent or not; and,
/// wherever any organization's history recorded it, replaces their email with the new one and
/// the label they acted under with "Deleted person". Their agents' grants and codes need nothing: each references a membership,
/// and they have none.
///
/// A membership being added as they are erased can't be lost between the two. The update of
/// their row comes first, and changes its unique email, so it takes the row lock that conflicts
/// with the share a membership's foreign key takes: it waits for an addition in flight to commit,
/// and holds off any after it until the erasure ends. Only then, in a statement of its own, with
/// a fresh snapshot, does it look for their memberships, and it rolls back if it finds any. An
/// addition that waited behind it never lands on the erased row: adding a member finds its person
/// again by email in a write of their row, which, once the erasure commits, finds the email no
/// one's and makes a new person; and making an organization, and a person's joining one, add the
/// membership only while they aren't erased, checked under a share of their row.
///
/// Signing in and linking an account are kept off the erased row the same way: a sign-in found
/// by an account, a session started, a link started, and a link finished each check, on the
/// person's row they write or hold, that the person isn't erased, so each waits for an erasure
/// under way and then finds no one ([`crate::accounts`]).
pub async fn erase_person(pool: &PgPool, person: &PersonId) -> Result<Erasure, EndingError> {
    let mut connection = pool.acquire().await.context(QuerySnafu {
        doing: "acquiring a connection for an erasure",
    })?;
    let answer = erase(&mut connection, person).await;
    if answer.is_err() {
        connection.close_on_drop();
    }
    answer
}

/// [`erase_person`], on one connection.
async fn erase(connection: &mut PgConnection, person: &PersonId) -> Result<Erasure, EndingError> {
    let email = erased_email(person);
    let mut transaction = connection.begin().await.context(QuerySnafu {
        doing: "beginning an erasure",
    })?;
    // The email they had comes back from the row the update locks, so it is the one it replaced:
    // an erasure that waited behind another finds the placeholder, and rewrites nothing.
    let was = sqlx::query_scalar!(
        "UPDATE people p SET name = $2, email = $3, google_subject = $4
         FROM (SELECT id, email FROM people WHERE id = $1 FOR UPDATE) was
         WHERE p.id = was.id
         RETURNING was.email",
        person.as_str(),
        ERASED_NAME,
        email.as_str(),
        erased_subject(person),
    )
    .fetch_optional(&mut *transaction)
    .await
    .context(QuerySnafu {
        doing: "replacing a person's name, email, and subject",
    })?;
    let Some(was) = was else {
        transaction.rollback().await.context(QuerySnafu {
            doing: "rolling back an erasure",
        })?;
        return Ok(Erasure::NoSuchPerson);
    };
    // A statement of its own, after the update: under read committed it sees every membership
    // committed before it, including one the update waited for.
    let organizations = sqlx::query!(
        "SELECT t.id, t.name, t.purged_at FROM memberships m JOIN tenants t ON t.id = m.tenant_id
         WHERE m.person_id = $1 ORDER BY t.name, t.id",
        person.as_str(),
    )
    .fetch_all(&mut *transaction)
    .await
    .context(QuerySnafu {
        doing: "finding a person's organizations",
    })?;
    if !organizations.is_empty() {
        transaction.rollback().await.context(QuerySnafu {
            doing: "rolling back an erasure",
        })?;
        let organizations = organizations
            .into_iter()
            .map(|row| Organization::of_row(&row.id, &row.name, row.purged_at))
            .collect::<Result<_, AccountsError>>()
            .context(AccountsSnafu)?;
        return Ok(Erasure::Member(organizations));
    }
    let sessions = sqlx::query!("DELETE FROM sessions WHERE person_id = $1", person.as_str())
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "ending a person's sessions",
        })?
        .rows_affected();
    let accounts = accounts::forget_accounts(&mut transaction, person)
        .await
        .context(AccountsSnafu)?;
    let mail = sqlx::query!(
        "DELETE FROM outbox WHERE recipient = $1 OR requested_by = $2",
        was,
        person.as_str(),
    )
    .execute(&mut *transaction)
    .await
    .context(QuerySnafu {
        doing: "deleting the mail to and from a person",
    })?
    .rows_affected();
    // An access change's post names people by email, escaped as Slack's markup escapes it
    // (`tidegate_domain::rules::slack`); nothing else in a post holds an email in that form.
    let posts = sqlx::query!(
        "DELETE FROM slack_outbox WHERE kind = $1 AND strpos(payload ->> 'text', $2) > 0",
        PostKind::AccessChange.as_str(),
        escape(&was),
    )
    .execute(&mut *transaction)
    .await
    .context(QuerySnafu {
        doing: "deleting the Slack posts that name a person",
    })?
    .rows_affected();
    let history = rewrite_history(&mut transaction, person, &was, &email).await?;
    transaction.commit().await.context(QuerySnafu {
        doing: "committing an erasure",
    })?;
    Ok(Erasure::Erased(Erased {
        email,
        sessions,
        accounts,
        mail,
        posts,
        history,
    }))
}

/// Replaces what identifies `person` wherever any organization's history recorded it, and
/// answers how many places it rewrote: `was`, their email, with `email`, and the label they acted
/// under with "Deleted person". One statement for each kind of place the history keeps one, each
/// guarded by the kind of change or actor, and by the person's id or email, so it rewrites only
/// theirs and, run again, nothing. A kind of change or actor that comes to record anything that
/// identifies a person adds its statement here.
///
/// A deployment's entry keeps its details as they are: they name no one, by its contract
/// ([`tidegate_domain::model::Change::Deployment`]), so its subject is the one place it holds
/// an email.
async fn rewrite_history(
    connection: &mut PgConnection,
    person: &PersonId,
    was: &str,
    email: &Email,
) -> Result<u64, EndingError> {
    // A member added or removed: the membership the change describes.
    let memberships = sqlx::query!(
        r#"UPDATE changes SET change = jsonb_set(change, '{member,email}', to_jsonb($2::text))
           WHERE change->>'_tag' IN ('MemberAdded', 'MemberRemoved')
             AND change->'member'->>'person' = $1
             AND change->'member'->>'email' IS DISTINCT FROM $2"#,
        person.as_str(),
        email.as_str(),
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "rewriting the email a membership's history recorded",
    })?
    .rows_affected();
    // A member's role changed: the email beside their id.
    let roles = sqlx::query!(
        r#"UPDATE changes SET change = jsonb_set(change, '{email}', to_jsonb($2::text))
           WHERE change->>'_tag' = 'MemberRoleChanged'
             AND change->>'person' = $1
             AND change->>'email' IS DISTINCT FROM $2"#,
        person.as_str(),
        email.as_str(),
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "rewriting the email a role change's history recorded",
    })?
    .rows_affected();
    // A deployment's entry about them: its subject, by the email they had. Entries about the
    // placeholder, or anyone else, don't match.
    let subjects = sqlx::query!(
        r#"UPDATE changes SET change = jsonb_set(change, '{subject}', to_jsonb($2::text))
           WHERE change->>'_tag' = 'Deployment'
             AND change->>'subject' = $1
             AND $1 <> $2"#,
        was,
        email.as_str(),
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "rewriting the subject a deployment's entry recorded",
    })?
    .rows_affected();
    // A change they made as someone other than a member, under a label (through an agent, a
    // kind of access the deployment names, or neither): the label. One they made without a
    // label shows them by id alone, and keeps none.
    let labels = sqlx::query!(
        r#"UPDATE changes SET actor = jsonb_set(actor, '{label}', to_jsonb($2::text))
           WHERE actor->>'_tag' = 'Person'
             AND actor->>'user' = $1
             AND actor ? 'label'
             AND actor->>'label' IS DISTINCT FROM $2"#,
        person.as_str(),
        ERASED_NAME,
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "rewriting the label a change's actor recorded",
    })?
    .rows_affected();
    Ok(memberships + roles + subjects + labels)
}
