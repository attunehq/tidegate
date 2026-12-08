//! Reads across organizations, outside any call to one: every organization with its name, an
//! organization's admins and how many people are in it, how many requests it made over a
//! range, and whether its people's sign-ins vouched for a hosted domain. They serve the operator's
//! `show-organization`, the retention purge, and any code of a deployment's that shows its
//! organizations, so no code outside this crate writes SQL against these tables.
//! One organization is read by its id, and whether one is purged, the same way.
//!
//! Each is one statement on its own, on any free connection of the pool: a snapshot that waits on
//! nothing and locks nothing, so what it reads may be a moment old by the time it is shown, which
//! is fine wherever these are shown.

use snafu::ResultExt;
use sqlx::PgPool;
use tidegate_domain::ids::{OrganizationName, TenantId};
use tidegate_domain::num::Timestamp;

use crate::accounts::{AccountsError, Person, QuerySnafu, parse_row, parse_time, person_of};

/// An organization, by its id and name, and when its purge began, if it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Organization {
    /// Its id.
    pub id: TenantId,
    /// Its name.
    pub name: OrganizationName,
    /// When its purge began ([`crate::ending::purge_organization`]): from then on its rows are
    /// being deleted, or are gone. This, not its name, is what marks an organization purged:
    /// a live one may be named anything, "Deleted organization" included.
    pub purged_at: Option<Timestamp>,
}

impl Organization {
    /// The organization from its row's columns, each parsed by its value rule.
    pub(crate) fn of_row(
        id: &str,
        name: &str,
        purged_at: Option<i64>,
    ) -> Result<Self, AccountsError> {
        Ok(Self {
            id: parse_row(id, TenantId::parse, "an organization's id")?,
            name: parse_row(name, OrganizationName::parse, "an organization's name")?,
            purged_at: purged_at
                .map(|at| parse_time(at, "when an organization's purge began"))
                .transpose()?,
        })
    }
}

/// Every organization, purged ones too, by name as the database's collation orders names (as
/// people read them), then by id.
pub async fn organizations(pool: &PgPool) -> Result<Vec<Organization>, AccountsError> {
    let rows = sqlx::query!("SELECT id, name, purged_at FROM tenants ORDER BY name, id")
        .fetch_all(pool)
        .await
        .context(QuerySnafu {
            doing: "listing the organizations",
        })?;
    rows.into_iter()
        .map(|row| Organization::of_row(&row.id, &row.name, row.purged_at))
        .collect()
}

/// The organization with this id, if there is one.
pub async fn organization(
    pool: &PgPool,
    tenant: &TenantId,
) -> Result<Option<Organization>, AccountsError> {
    let row = sqlx::query!(
        "SELECT id, name, purged_at FROM tenants WHERE id = $1",
        tenant.as_str()
    )
    .fetch_optional(pool)
    .await
    .context(QuerySnafu {
        doing: "finding an organization",
    })?;
    row.map(|row| Organization::of_row(&row.id, &row.name, row.purged_at))
        .transpose()
}

/// Whether the organization's purge has begun: its rows are being deleted, or are gone. False
/// for an organization that doesn't exist.
pub async fn is_purged(pool: &PgPool, tenant: &TenantId) -> Result<bool, AccountsError> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
             SELECT 1 FROM tenants WHERE id = $1 AND purged_at IS NOT NULL
           ) AS "purged!""#,
        tenant.as_str(),
    )
    .fetch_one(pool)
    .await
    .context(QuerySnafu {
        doing: "finding whether an organization is purged",
    })
}

/// An organization's admins, by email. None for an organization that doesn't exist.
pub async fn admins(pool: &PgPool, tenant: &TenantId) -> Result<Vec<Person>, AccountsError> {
    let rows = sqlx::query!(
        "SELECT p.id, p.email, p.name FROM memberships m JOIN people p ON p.id = m.person_id
         WHERE m.tenant_id = $1 AND m.role = 'admin' ORDER BY p.email",
        tenant.as_str(),
    )
    .fetch_all(pool)
    .await
    .context(QuerySnafu {
        doing: "finding an organization's admins",
    })?;
    rows.into_iter()
        .map(|row| person_of(&row.id, &row.email, row.name))
        .collect()
}

/// How many people are in an organization, admins and members together. 0 for an organization
/// that doesn't exist.
pub async fn member_count(pool: &PgPool, tenant: &TenantId) -> Result<u64, AccountsError> {
    let count = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM memberships WHERE tenant_id = $1"#,
        tenant.as_str(),
    )
    .fetch_one(pool)
    .await
    .context(QuerySnafu {
        doing: "counting an organization's people",
    })?;
    Ok(count.unsigned_abs())
}

/// How many requests an organization made from `from` up to, not including, `to`: each
/// reservation granted, settled or not, by when it was made, and each one denied, by when
/// (DESIGN.md, "Request"). A retried reservation that found its first grant made neither, so it
/// counts once. One scan of each table's index by time (`reservations_by_time`, and `denials`'s
/// key), over the range alone.
pub async fn request_count(
    pool: &PgPool,
    tenant: &TenantId,
    from: Timestamp,
    to: Timestamp,
) -> Result<u64, AccountsError> {
    let count = sqlx::query_scalar!(
        r#"SELECT (SELECT count(*) FROM reservations
                   WHERE tenant_id = $1 AND reserved_at >= $2 AND reserved_at < $3)
                + (SELECT count(*) FROM denials
                   WHERE tenant_id = $1 AND denied_at >= $2 AND denied_at < $3) AS "count!""#,
        tenant.as_str(),
        from.get(),
        to.get(),
    )
    .fetch_one(pool)
    .await
    .context(QuerySnafu {
        doing: "counting an organization's requests",
    })?;
    Ok(count.unsigned_abs())
}

/// Whether a person in the organization holds a session, live at `now`, whose sign-in named
/// `domain` as the hosted domain that manages their account (Google's `hd`): evidence that the
/// provider vouches for that domain's addresses. Only the organization's own people count, so
/// the answer says nothing about who signs in to other organizations. `domain` is compared in
/// lower case, as sessions record it. False for an organization that doesn't exist.
pub async fn hosted_domain_signed_in(
    pool: &PgPool,
    tenant: &TenantId,
    domain: &str,
    now: Timestamp,
) -> Result<bool, AccountsError> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
             SELECT 1 FROM memberships m JOIN sessions s ON s.person_id = m.person_id
             WHERE m.tenant_id = $1 AND s.hosted_domain = $2 AND s.expires_at > $3
           ) AS "signed_in!""#,
        tenant.as_str(),
        domain.to_ascii_lowercase(),
        now.get(),
    )
    .fetch_one(pool)
    .await
    .context(QuerySnafu {
        doing: "finding whether an organization's people signed in with a hosted domain",
    })
}
