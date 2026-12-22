//! Budget alerts beyond a budget's own: a member's own setting for them, the organization's alert
//! address and its confirmation, and the job that checks every active budget's alerts, records
//! what fired, and queues the mail it sends (DESIGN.md, "Alerts").
//!
//! The job reads across organizations, as the reconciling job does: one statement for every
//! active budget with alerts, then, for each one with a window, one that finds whether any of its
//! alerts fires, and, if one does, a short transaction that records the firings and queues their
//! mail. A budget may have a split for every reservation, so Postgres finds the splits that fire
//! and answers only the ones a mail lists. A firing's key
//! holds it to once per budget, alert, window, split, and limit, so replicas that check the same
//! budget at once record it once, and only the one whose insert wrote it mails it.

use std::collections::BTreeMap;

use snafu::ResultExt;
use sqlx::{PgConnection, PgPool};
use tidegate_domain::access::{Audit, Grant, Leave, Members};
use tidegate_domain::credentials::{Token, sha256_hex};
use tidegate_domain::errors::TooManyConfirmations;
use tidegate_domain::ids::{
    AppId, BudgetId, Email, OrganizationName, PersonId, SlackChannelId, SlackWorkspaceId, TenantId,
};
use tidegate_domain::model::{
    Alert, AlertAddress, AlertKind, AlertPreference, Change, ChannelAlerts, ConfirmedAlertAddress,
    Window,
};
use tidegate_domain::num::{AlertPercent, Timestamp};
use tidegate_domain::rules::alerts::{
    ALERT_COOLDOWN_MS, AddressOnFile, AlertMail, CONFIRMATION_CAP_MS, CONFIRMATION_LIFETIME_MS,
    CONFIRMATION_RESEND_MS, CONFIRMATIONS_PER_MAILBOX, CONFIRMATIONS_PER_ORGANIZATION,
    FIRED_SPLITS, Fired, FiredAlert, Firing, LISTED_SPLITS, Member, alert_letter, allows_alerts,
    check, confirmation_letter, firing_range, recipients,
};
use tidegate_domain::rules::slack::alert_post;
use tidegate_domain::rules::windows::window_at;
use tidegate_domain::site::Origin;

use super::rows::{StateRow, Stated, invalid, person_role, split, total};
use super::slack::alerts_of;
use super::{Ledger, LedgerError, QuerySnafu};
use crate::clock::Clock;
use crate::outbox::{MailKind, Queued, enqueue};
use crate::slack::{PostKind, QueuedPost, enqueue_posts};

impl Ledger<'_> {
    /// Whether budget alerts are mailed to `me`, a member acting as themselves, here: their own
    /// setting, and whether they are mailed now, which needs `mail`, the deployment sending mail.
    /// One statement. `None` if they are no longer a member.
    pub async fn alert_preference(
        &mut self,
        _grant: &Grant<Leave>,
        me: &PersonId,
        mail: bool,
    ) -> Result<Option<AlertPreference>, LedgerError> {
        let row = sqlx::query!(
            r#"SELECT m.role, m.budget_alerts AS setting, p.email,
                      EXISTS (SELECT 1 FROM person_identities i
                              WHERE i.person_id = m.person_id) AS "signed_in!",
                      a.address AS "address?", (a.confirmed_at IS NOT NULL) AS "confirmed!"
               FROM memberships m
               JOIN people p ON p.id = m.person_id
               LEFT JOIN alert_addresses a ON a.tenant_id = m.tenant_id
               WHERE m.tenant_id = $1 AND m.person_id = $2"#,
            self.tenant.as_str(),
            me.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a member's alert setting",
        })?;
        row.map(|row| {
            preference(
                &row.role,
                row.setting,
                &row.email,
                row.signed_in,
                row.address.as_deref(),
                row.confirmed,
                mail,
            )
        })
        .transpose()
    }

    /// Sets `me`'s own setting for budget alerts here: true or false, or `None` for the default.
    /// Answers it, as [`Self::alert_preference`] does. One statement, which updates only their own
    /// membership; not recorded in the history, since it is their own and no one else's concern.
    /// `None` if they are no longer a member.
    pub async fn set_alert_preference(
        &mut self,
        _grant: &Grant<Leave>,
        me: &PersonId,
        setting: Option<bool>,
        mail: bool,
    ) -> Result<Option<AlertPreference>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH updated AS (
                 UPDATE memberships SET budget_alerts = $3
                 WHERE tenant_id = $1 AND person_id = $2
                 RETURNING person_id, role, budget_alerts
               )
               SELECT u.role, u.budget_alerts AS setting, p.email,
                      EXISTS (SELECT 1 FROM person_identities i
                              WHERE i.person_id = u.person_id) AS "signed_in!",
                      a.address AS "address?", (a.confirmed_at IS NOT NULL) AS "confirmed!"
               FROM updated u
               JOIN people p ON p.id = u.person_id
               LEFT JOIN alert_addresses a ON a.tenant_id = $1"#,
            self.tenant.as_str(),
            me.as_str(),
            setting,
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "setting a member's alert setting",
        })?;
        row.map(|row| {
            preference(
                &row.role,
                row.setting,
                &row.email,
                row.signed_in,
                row.address.as_deref(),
                row.confirmed,
                mail,
            )
        })
        .transpose()
    }

    /// The organization's alert address, and whether it is confirmed. None when what is on file
    /// isn't an address ([`on_file`]), so an admin can set another.
    pub async fn alert_address(
        &mut self,
        _grant: &Grant<Audit>,
    ) -> Result<AlertAddress, LedgerError> {
        let row = sqlx::query!(
            r#"SELECT address, (confirmed_at IS NOT NULL) AS "confirmed!"
               FROM alert_addresses WHERE tenant_id = $1"#,
            self.tenant.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading the alert address",
        })?;
        let on_file = row.and_then(|row| on_file(&row.address, row.confirmed));
        Ok(match on_file {
            None => AlertAddress {
                address: None,
                confirmed: false,
            },
            Some(AddressOnFile { address, confirmed }) => AlertAddress {
                address: Some(address),
                confirmed,
            },
        })
    }

    /// Sets the organization's alert address, and queues the mail that asks someone there to
    /// confirm it, with a link carrying `token` to `origin`'s confirmation page, which works for
    /// [`CONFIRMATION_LIFETIME_MS`]. Answers the address, and whether it is confirmed.
    ///
    /// A new address replaces the one before, confirmed or not, and waits for its own
    /// confirmation; it is recorded. The same address again, while unconfirmed, mails a new link,
    /// if the last was mailed over [`CONFIRMATION_RESEND_MS`] ago, and records nothing; the same
    /// address, confirmed, changes nothing. A change that would mail a link, when the address's
    /// mailbox ([`Email::mailbox`]) or the organization has had its day's links ([`CONFIRMATIONS_PER_MAILBOX`],
    /// [`CONFIRMATIONS_PER_ORGANIZATION`]), is refused and changes nothing. Two statements: the
    /// address, under its row's lock, then the mail, if any.
    pub async fn set_alert_address(
        &mut self,
        grant: &Grant<Members>,
        address: &Email,
        token: &Token,
        origin: &Origin,
    ) -> Result<Result<AlertAddress, TooManyConfirmations>, LedgerError> {
        let now = self.now.get();
        let row = sqlx::query!(
            r#"WITH old AS (
                 SELECT address, confirmed_at, token_expires_at FROM alert_addresses
                 WHERE tenant_id = $1
                 FOR UPDATE
               ), wanted AS (
                 SELECT NOT EXISTS (
                   SELECT 1 FROM old WHERE old.address = $2
                     AND (old.confirmed_at IS NOT NULL
                          OR old.token_expires_at > $3 + $5::bigint - $6::bigint)
                 ) AS mails
               ), recent AS (
                 SELECT count(*) FILTER (WHERE coalesce(mailbox = $10, recipient = $2))
                          AS to_mailbox,
                        count(*) FILTER (WHERE tenant_id = $1) AS from_organization
                 FROM outbox
                 WHERE kind = 'alert_address_confirmation' AND created_at > $3 - $7::bigint
               ), allowed AS (
                 SELECT NOT w.mails OR (r.to_mailbox < $8 AND r.from_organization < $9) AS ok
                 FROM wanted w, recent r
               ), set AS (
                 INSERT INTO alert_addresses AS a
                   (tenant_id, address, set_at, confirmed_at, token_hash, token_expires_at)
                 SELECT $1, $2, $3, NULL, $4, $3 + $5::bigint
                 FROM wanted w, allowed l
                 WHERE w.mails AND l.ok
                 ON CONFLICT (tenant_id) DO UPDATE
                 SET address = excluded.address,
                     set_at = CASE WHEN a.address = excluded.address THEN a.set_at
                                   ELSE excluded.set_at END,
                     confirmed_at = NULL,
                     token_hash = excluded.token_hash,
                     token_expires_at = excluded.token_expires_at
                 RETURNING 1
               )
               SELECT (SELECT address FROM old) AS before,
                      coalesce((SELECT confirmed_at IS NOT NULL FROM old), false)
                        AS "before_confirmed!",
                      (SELECT ok FROM allowed) AS "allowed!",
                      EXISTS (SELECT 1 FROM set) AS "sent!",
                      (SELECT name FROM tenants WHERE id = $1) AS "organization!""#,
            self.tenant.as_str(),
            address.as_str(),
            now,
            token.hash(),
            CONFIRMATION_LIFETIME_MS,
            CONFIRMATION_RESEND_MS,
            CONFIRMATION_CAP_MS,
            CONFIRMATIONS_PER_MAILBOX,
            CONFIRMATIONS_PER_ORGANIZATION,
            address.mailbox(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "setting the alert address",
        })?;
        if !row.allowed {
            return Ok(Err(TooManyConfirmations {}));
        }
        let same = row.before.as_deref() == Some(address.as_str());
        if row.sent {
            let organization = OrganizationName::parse(&row.organization)
                .map_err(invalid("an organization's name"))?;
            let letter = confirmation_letter(&organization, address, origin, token.expose());
            let queued = [Queued {
                tenant: &self.tenant,
                recipient: address,
                letter: &letter,
                kind: MailKind::AlertAddressConfirmation,
                requested_by: None,
            }];
            enqueue(&mut *self.conn, now, &queued)
                .await
                .context(QuerySnafu {
                    doing: "queueing an alert address's confirmation",
                })?;
        }
        if !same {
            self.record(
                grant,
                Change::AlertAddressSet {
                    address: address.as_str().to_owned(),
                },
            );
        }
        Ok(Ok(AlertAddress {
            address: Some(address.clone()),
            confirmed: same && row.before_confirmed,
        }))
    }

    /// Removes the organization's alert address, if it has one, and records it. Its link, if it
    /// is still unconfirmed, stops working with it.
    pub async fn remove_alert_address(
        &mut self,
        grant: &Grant<Members>,
    ) -> Result<(), LedgerError> {
        let removed = sqlx::query_scalar!(
            "DELETE FROM alert_addresses WHERE tenant_id = $1 RETURNING address",
            self.tenant.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing the alert address",
        })?;
        if let Some(address) = removed {
            self.record(grant, Change::AlertAddressRemoved { address });
        }
        Ok(())
    }
}

/// An organization's alert address as its row holds it, if it is one. A row older than the rule for
/// an email may break it, and mail to it can't be relied on to reach it, so it counts as no
/// address: the organization's admins get its alerts, and one of them can set another.
fn on_file(address: &str, confirmed: bool) -> Option<AddressOnFile> {
    let address = Email::parse(address).ok()?;
    Some(AddressOnFile { address, confirmed })
}

/// A member's alert setting, as the statements above read it. A member whose email isn't an address
/// is mailed no alerts, as the alert job skips them.
fn preference(
    role: &str,
    setting: Option<bool>,
    email: &str,
    signed_in: bool,
    address: Option<&str>,
    confirmed: bool,
    mail: bool,
) -> Result<AlertPreference, LedgerError> {
    let role = person_role(role)?;
    let address = address.and_then(|address| on_file(address, confirmed));
    let emailed = mail
        && Email::parse(email).is_ok_and(|email| {
            let member = Member {
                email,
                role,
                setting,
                signed_in,
            };
            recipients(address.as_ref(), std::slice::from_ref(&member))
                .iter()
                .any(|recipient| recipient.email == member.email)
        });
    Ok(AlertPreference { setting, emailed })
}

/// Confirms an organization's alert address, from the token its link carried: answers the
/// organization's name and the address, or `None` for a token that is no link's, one already
/// used, one whose week is up, one of an address that isn't one ([`on_file`]), or one of an
/// organization being purged. One statement; not recorded in the history, since no member makes it, and the address's setting was.
pub async fn confirm_alert_address(
    pool: &PgPool,
    clock: &Clock,
    token: &str,
) -> Result<Option<ConfirmedAlertAddress>, LedgerError> {
    let now = clock.now().get();
    let row = sqlx::query!(
        r#"UPDATE alert_addresses a
           SET confirmed_at = $2, token_hash = NULL, token_expires_at = NULL
           FROM tenants t
           WHERE a.token_hash = $1 AND a.token_expires_at > $2
             AND t.id = a.tenant_id AND t.purged_at IS NULL
           RETURNING t.name, a.address"#,
        sha256_hex(token),
        now,
    )
    .fetch_optional(pool)
    .await
    .context(QuerySnafu {
        doing: "confirming an alert address",
    })?;
    let Some((name, on_file)) = row.and_then(|row| Some((row.name, on_file(&row.address, true)?)))
    else {
        return Ok(None);
    };
    Ok(Some(ConfirmedAlertAddress {
        organization: OrganizationName::parse(&name).map_err(invalid("an organization's name"))?,
        address: on_file.address,
    }))
}

/// What one check of every budget's alerts did.
#[derive(Debug, Default)]
pub struct AlertsChecked {
    /// How many active budgets with alerts had a window to check.
    pub budgets: usize,
    /// How many alerts fired, newly recorded, for each split they fired for.
    pub fired: usize,
    /// How many mails it queued.
    pub mailed: usize,
    /// How many Slack posts it queued.
    pub posted: usize,
    /// The members it left out of the mail because their email on file isn't an address, each
    /// by their organization and person id, never the address.
    pub skipped: Vec<(TenantId, PersonId)>,
    /// The organizations whose alert address on file isn't one, so their admins were mailed
    /// instead.
    pub unusable: Vec<TenantId>,
    /// The budgets it couldn't check or record, each by its organization and id, with why. The
    /// next check tries them again.
    pub failures: Vec<(String, String, LedgerError)>,
}

/// An active budget with alerts, as the job reads it.
struct Alerted {
    tenant: TenantId,
    organization: OrganizationName,
    stated: Stated,
}

/// How a replica delivers what fires: by mail, to Slack, or both. A replica that does neither
/// doesn't check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deliveries {
    /// Whether it sends mail.
    pub mail: bool,
    /// Whether it posts to Slack.
    pub slack: bool,
}

/// Checks every active budget's alerts at the clock's now, records each that fires, and queues,
/// as `deliveries` allow, one mail for each of the budget's recipients and one post to each of
/// its Slack channels, listing all that fired for it, linking to `origin`. Only a deployment
/// that delivers checks: what fires is recorded only as it is delivered, so a replica that
/// delivers nothing, during a rollout that turns mail or Slack on, takes nothing from one that
/// does, and alerts past their thresholds when delivery turns on are delivered then. A budget
/// whose windows are shorter than a day, or with no window yet, is never checked; nor is one of
/// an organization being purged. A budget it can't check is in the answer's failures, and the
/// rest are checked still.
pub async fn check_alerts(
    pool: &PgPool,
    clock: &Clock,
    origin: &Origin,
    deliveries: Deliveries,
) -> Result<AlertsChecked, LedgerError> {
    let now = clock.now();
    let mut checked = AlertsChecked::default();
    let rows = sqlx::query!(
        r#"SELECT b.tenant_id, t.name AS organization, b.id, b.name, b.meter_id,
                  CASE WHEN b.meter_id IS NULL
                    THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                               WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                               ORDER BY bm.meter_id)
                    ELSE ARRAY[b.meter_id]
                  END AS "meters!",
                  b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                  b.window_length, b.anchor, b.first_charged_at, b.status,
                  (SELECT jsonb_agg(jsonb_build_object('kind', a.kind, 'percent', a.percent))
                   FROM budget_alerts a
                   WHERE a.tenant_id = b.tenant_id AND a.budget_id = b.id) AS "alerts!"
           FROM budgets b JOIN tenants t ON t.id = b.tenant_id
           WHERE b.status = 'active' AND t.purged_at IS NULL
             AND EXISTS (SELECT 1 FROM budget_alerts a
                         WHERE a.tenant_id = b.tenant_id AND a.budget_id = b.id)
           ORDER BY b.tenant_id, b.id"#,
    )
    .fetch_all(pool)
    .await
    .context(QuerySnafu {
        doing: "reading the budgets with alerts",
    })?;
    let mut budgets = Vec::new();
    for row in rows {
        let decoded = (|| {
            let stated = StateRow {
                id: row.id.clone(),
                name: row.name,
                meter_id: row.meter_id,
                meters: row.meters,
                limit_quantity: row.limit_quantity,
                app_id: row.app_id,
                environment: row.environment,
                labels: row.labels,
                split_by: row.split_by,
                window_length: row.window_length,
                anchor: row.anchor,
                first_charged_at: row.first_charged_at,
                status: row.status,
                alerts: row.alerts,
            }
            .decode()?;
            Ok::<_, LedgerError>(Alerted {
                tenant: TenantId::parse(&row.tenant_id).map_err(invalid("a budget's tenant"))?,
                organization: OrganizationName::parse(&row.organization)
                    .map_err(invalid("an organization's name"))?,
                stated,
            })
        })();
        match decoded {
            Ok(alerted) => budgets.push(alerted),
            Err(error) => checked.failures.push((row.tenant_id, row.id, error)),
        }
    }
    // Each budget's current window, for those that allow alerts and have one.
    let budgets = budgets
        .into_iter()
        .filter(|alerted| allows_alerts(alerted.stated.budget.definition.window.length))
        .filter_map(|alerted| {
            let window = alerted.stated.budget.window_at(now)?;
            Some((alerted, window))
        })
        .collect::<Vec<_>>();
    checked.budgets = budgets.len();
    if budgets.is_empty() {
        return Ok(checked);
    }

    for (alerted, window) in &budgets {
        let recorded = match check_budget(pool, now, alerted, *window, origin, deliveries).await {
            Ok(Some(recorded)) => recorded,
            Ok(None) => continue,
            Err(error) => {
                checked.failures.push((
                    alerted.tenant.as_str().to_owned(),
                    alerted.stated.budget.definition.id.as_str().to_owned(),
                    error,
                ));
                continue;
            }
        };
        checked.fired += recorded.fired;
        checked.mailed += recorded.mailed;
        checked.posted += recorded.posted;
        checked.skipped.extend(
            recorded
                .skipped
                .into_iter()
                .map(|person| (alerted.tenant.clone(), person)),
        );
        if recorded.unusable {
            checked.unusable.push(alerted.tenant.clone());
        }
    }
    Ok(checked)
}

/// A budget's alerts, each with the spend it fires for now, as the statements bind them.
struct Ranges {
    kinds: Vec<&'static str>,
    percents: Vec<i32>,
    least: Vec<i64>,
    below: Vec<Option<i64>>,
}

impl Ranges {
    /// The ranges of the budget's alerts that can fire at `now`.
    fn of(stated: &Stated, window: Window, now: Timestamp) -> Self {
        let mut ranges = Self {
            kinds: Vec::new(),
            percents: Vec::new(),
            least: Vec::new(),
            below: Vec::new(),
        };
        let limit = stated.budget.definition.limit;
        for alert in stated.alerts.as_slice() {
            if let Some(range) = firing_range(*alert, window, now.get(), limit) {
                ranges.kinds.push(alert.kind.as_str());
                ranges.percents.push(i32::from(alert.percent.get()));
                ranges.least.push(range.least);
                ranges.below.push(range.below);
            }
        }
        ranges
    }
}

/// Checks one budget's alerts, and records and delivers those that fire; `None` if none does.
/// Most checks find nothing, so the first statement only reads: a budget long past its
/// thresholds takes no transaction a minute, and one whose alerts fired within the cooldown
/// waits. What fires meanwhile is found again, and recorded together, after it.
async fn check_budget(
    pool: &PgPool,
    now: Timestamp,
    alerted: &Alerted,
    window: Window,
    origin: &Origin,
    deliveries: Deliveries,
) -> Result<Option<RecordedFirings>, LedgerError> {
    let definition = &alerted.stated.budget.definition;
    let ranges = Ranges::of(&alerted.stated, window, now);
    let fires = sqlx::query_scalar!(
        r#"WITH recorded AS MATERIALIZED (
             SELECT kind, percent, split FROM alert_firings
             WHERE tenant_id = $1 AND budget_id = $2 AND window_start = $3 AND limit_quantity = $4
           )
           SELECT CASE
             WHEN EXISTS (
               SELECT 1 FROM alert_firings
               WHERE tenant_id = $1 AND budget_id = $2 AND fired_at > $5 - $6::bigint
             ) THEN false
             ELSE EXISTS (
               SELECT 1
               FROM unnest($7::text[], $8::integer[], $9::bigint[], $10::bigint[])
                 AS a (kind, percent, least, below)
               WHERE (
                 SELECT count(*) FROM recorded r WHERE r.kind = a.kind AND r.percent = a.percent
               ) < $11
               AND EXISTS (
                 SELECT 1 FROM spend s
                 WHERE s.tenant_id = $1 AND s.budget_id = $2 AND s.window_start = $3
                   AND s.quantity >= a.least AND (a.below IS NULL OR s.quantity < a.below)
                   AND (a.kind, a.percent, s.split)
                       NOT IN (SELECT r.kind, r.percent, r.split FROM recorded r)
               )
             )
           END AS "fires!""#,
        alerted.tenant.as_str(),
        definition.id.as_str(),
        window.start,
        definition.limit.as_i64(),
        now.get(),
        ALERT_COOLDOWN_MS,
        &ranges.kinds as &[&str],
        &ranges.percents,
        &ranges.least,
        &ranges.below as &[Option<i64>],
        FIRED_SPLITS,
    )
    .fetch_one(pool)
    .await
    .context(QuerySnafu {
        doing: "checking a budget's alerts",
    })?;
    if !fires {
        return Ok(None);
    }
    record_firings(pool, now, alerted, window, &ranges, origin, deliveries)
        .await
        .map(Some)
}

/// An alert, from a firing's row.
fn alert_of(kind: &str, percent: i32) -> Result<Alert, LedgerError> {
    let kind = AlertKind::parse(kind).ok_or_else(|| LedgerError::InvalidRow {
        what: "an alert's kind",
        message: format!("{kind:?} is not an alert kind"),
    })?;
    let percent = AlertPercent::try_from(i64::from(percent))
        .ok()
        .ok_or_else(|| LedgerError::InvalidRow {
            what: "an alert's percent",
            message: format!("{percent} is not an alert percent"),
        })?;
    Ok(Alert { kind, percent })
}

/// What one budget's record did.
struct RecordedFirings {
    /// How many firings it recorded.
    fired: usize,
    /// How many mails it queued.
    mailed: usize,
    /// How many Slack posts it queued.
    posted: usize,
    /// The members it left out, whose email on file isn't an address.
    skipped: Vec<PersonId>,
    /// Whether the organization's alert address on file isn't one, so it was left out.
    unusable: bool,
}

/// Records a budget's alerts that fire, in one short transaction of its own, and queues what
/// `deliveries` allow: a mail to each recipient and a post to each of the budget's Slack
/// channels, listing those this call recorded.
///
/// The insert finds the splits each alert fires for anew, and re-asserts what the check read: the
/// budget still active, at the limit checked, with each alert still its own, and out of its
/// cooldown, which another replica's record may have just begun. It records at most
/// [`FIRED_SPLITS`] of an alert's splits, those that spent the most, and answers how many the
/// alert fired for and the ones a mail lists. It also deletes the budget's firings from before
/// its previous window, which no check can record again. Recording comes before reading the
/// recipients, so a replica that lost the insert to another reads nothing more.
///
/// Splits are looked up among the firings with `IN` and `NOT IN`, which hash the firings once: a
/// join or an `EXISTS`, planned from statistics that say a budget has next to none, compares every
/// split with every firing.
async fn record_firings(
    pool: &PgPool,
    now: Timestamp,
    alerted: &Alerted,
    window: Window,
    ranges: &Ranges,
    origin: &Origin,
    deliveries: Deliveries,
) -> Result<RecordedFirings, LedgerError> {
    let budget = &alerted.stated.budget;
    let definition = &budget.definition;
    // The previous window's start: the windows before it hold no firing a check can make.
    let kept_from = budget
        .anchor
        .zip(Timestamp::try_from(window.start - 1).ok())
        .map_or(window.start, |(anchor, before)| {
            window_at(definition.window.length, anchor, before).start
        });
    let listed = i64::try_from(LISTED_SPLITS).unwrap_or(i64::MAX);
    let mut transaction = pool.begin().await.context(QuerySnafu {
        doing: "beginning to record alerts",
    })?;
    let rows = sqlx::query!(
        r#"WITH pruned AS (
             DELETE FROM alert_firings
             WHERE tenant_id = $1 AND budget_id = $2 AND window_start < $3
           ), recorded AS MATERIALIZED (
             SELECT kind, percent, split FROM alert_firings
             WHERE tenant_id = $1 AND budget_id = $2 AND window_start = $4 AND limit_quantity = $5
           ), open AS (
             SELECT w.kind, w.percent, w.least, w.below
             FROM unnest($7::text[], $8::integer[], $9::bigint[], $10::bigint[])
               AS w (kind, percent, least, below)
             JOIN budgets b
               ON b.tenant_id = $1 AND b.id = $2 AND b.status = 'active'
               AND b.limit_quantity = $5
             JOIN budget_alerts a
               ON a.tenant_id = $1 AND a.budget_id = $2 AND a.kind = w.kind
               AND a.percent = w.percent
             WHERE NOT EXISTS (
               SELECT 1 FROM alert_firings r
               WHERE r.tenant_id = $1 AND r.budget_id = $2 AND r.fired_at > $6 - $11::bigint
             ) AND (
               SELECT count(*) FROM recorded r WHERE r.kind = w.kind AND r.percent = w.percent
             ) < $12
           ), fired AS (
             SELECT o.kind, o.percent, counted.splits, top.split, top.quantity
             FROM open o
             CROSS JOIN LATERAL (
               SELECT count(*) AS splits FROM spend s
               WHERE s.tenant_id = $1 AND s.budget_id = $2 AND s.window_start = $4
                 AND s.quantity >= o.least AND (o.below IS NULL OR s.quantity < o.below)
                 AND (o.kind, o.percent, s.split)
                     NOT IN (SELECT r.kind, r.percent, r.split FROM recorded r)
             ) counted
             CROSS JOIN LATERAL (
               SELECT s.split, s.quantity FROM spend s
               WHERE s.tenant_id = $1 AND s.budget_id = $2 AND s.window_start = $4
                 AND s.quantity >= o.least AND (o.below IS NULL OR s.quantity < o.below)
                 AND (o.kind, o.percent, s.split)
                     NOT IN (SELECT r.kind, r.percent, r.split FROM recorded r)
               ORDER BY s.quantity DESC, s.split
               LIMIT $12
             ) top
           ), inserted AS (
             INSERT INTO alert_firings
               (tenant_id, budget_id, kind, percent, window_start, split, limit_quantity,
                fired_at)
             SELECT $1, $2, f.kind, f.percent, $4, f.split, $5, $6 FROM fired f
             ON CONFLICT DO NOTHING
             RETURNING kind, percent, split
           ), checked AS (
             SELECT f.*, (f.kind, f.percent, f.split)
                         IN (SELECT i.kind, i.percent, i.split FROM inserted i) AS inserted
             FROM fired f
           ), placed AS (
             SELECT c.*, count(*) OVER (PARTITION BY c.kind, c.percent) AS recorded,
                    row_number() OVER (PARTITION BY c.kind, c.percent
                                       ORDER BY c.quantity DESC, c.split) AS place
             FROM checked c WHERE c.inserted
           )
           SELECT kind AS "kind!", percent AS "percent!", splits AS "splits!",
                  recorded AS "recorded!", split, quantity::text AS "quantity!"
           FROM placed WHERE place <= $13"#,
        alerted.tenant.as_str(),
        definition.id.as_str(),
        kept_from,
        window.start,
        definition.limit.as_i64(),
        now.get(),
        &ranges.kinds as &[&str],
        &ranges.percents,
        &ranges.least,
        &ranges.below as &[Option<i64>],
        ALERT_COOLDOWN_MS,
        FIRED_SPLITS,
        listed,
    )
    .fetch_all(&mut *transaction)
    .await
    .context(QuerySnafu {
        doing: "recording alerts that fired",
    })?;
    // By alert: the splits listed, how many it fired for, and how many of them this recorded.
    let mut alerts: BTreeMap<Alert, (FiredAlert, usize)> = BTreeMap::new();
    for row in rows {
        let alert = alert_of(&row.kind, row.percent)?;
        let spent = total("a budget's spend", &row.quantity)?;
        let (fired, _) = alerts.entry(alert).or_insert_with(|| {
            let count = |splits: i64| usize::try_from(splits).unwrap_or(0);
            (
                FiredAlert {
                    alert,
                    splits: count(row.splits),
                    firings: Vec::new(),
                },
                count(row.recorded),
            )
        });
        fired.firings.push(Firing {
            split: split(row.split)?,
            spent,
            reaches_at: match check(alert, window, now.get(), spent, definition.limit) {
                Some(Fired::Pace { reaches_at }) => Some(reaches_at),
                Some(Fired::Spent) | None => None,
            },
        });
    }
    let recorded = alerts.values().map(|(_, recorded)| recorded).sum();
    let fired = alerts
        .into_values()
        .map(|(fired, _)| fired)
        .collect::<Vec<_>>();
    let mut mailed = 0;
    let mut posted = 0;
    let mut skipped = Vec::new();
    let mut unusable = false;
    if !fired.is_empty() {
        let message = AlertMail {
            tenant: &alerted.tenant,
            organization: &alerted.organization,
            budget: definition,
            window,
            fired: &fired,
            origin,
        };
        if deliveries.mail {
            let members = recipients_of(&mut transaction, &alerted.tenant).await?;
            skipped = members.skipped;
            unusable = members.unusable;
            let letters = recipients(members.address.as_ref(), &members.members)
                .into_iter()
                .map(|recipient| {
                    (
                        recipient.email.clone(),
                        alert_letter(&message, recipient.reason),
                    )
                })
                .collect::<Vec<_>>();
            let queued = letters
                .iter()
                .map(|(recipient, letter)| Queued {
                    tenant: &alerted.tenant,
                    recipient,
                    letter,
                    kind: MailKind::BudgetAlert,
                    requested_by: None,
                })
                .collect::<Vec<_>>();
            enqueue(&mut transaction, now.get(), &queued)
                .await
                .context(QuerySnafu {
                    doing: "queueing alerts' mail",
                })?;
            mailed = queued.len();
        }
        let channels = if deliveries.slack {
            channels_of(
                &mut transaction,
                &alerted.tenant,
                &definition.id,
                definition.app.as_ref(),
            )
            .await?
        } else {
            Vec::new()
        };
        let payloads = channels
            .iter()
            .map(|(_, _, alerts)| alert_post(&message, alerts))
            .collect::<Vec<_>>();
        let queued = channels
            .iter()
            .zip(&payloads)
            .map(|((workspace, channel, _), payload)| QueuedPost {
                tenant: &alerted.tenant,
                workspace,
                channel,
                payload,
                kind: PostKind::BudgetAlert,
            })
            .collect::<Vec<_>>();
        enqueue_posts(&mut transaction, now.get(), &queued)
            .await
            .context(QuerySnafu {
                doing: "queueing alerts' Slack posts",
            })?;
        posted = queued.len();
    }
    transaction.commit().await.context(QuerySnafu {
        doing: "committing alerts that fired",
    })?;
    Ok(RecordedFirings {
        fired: recorded,
        mailed,
        posted,
        skipped,
        unusable,
    })
}

/// The Slack channels a budget's alerts are posted to, each by its workspace and id, with which
/// budgets' alerts it gets: those that get every budget's, the budget's own, or its app's, and
/// that Slack hasn't stopped taking posts for. One statement.
async fn channels_of(
    connection: &mut PgConnection,
    tenant: &TenantId,
    budget: &BudgetId,
    app: Option<&AppId>,
) -> Result<Vec<(SlackWorkspaceId, SlackChannelId, ChannelAlerts)>, LedgerError> {
    let rows = sqlx::query!(
        r#"SELECT c.workspace_id, c.channel_id, c.all_budgets, c.no_budgets,
                  ARRAY(SELECT b.budget_id FROM slack_channel_budgets b
                        WHERE b.tenant_id = c.tenant_id AND b.workspace_id = c.workspace_id
                          AND b.channel_id = c.channel_id
                        ORDER BY b.budget_id) AS "budgets!",
                  ARRAY(SELECT a.app_id FROM slack_channel_apps a
                        WHERE a.tenant_id = c.tenant_id AND a.workspace_id = c.workspace_id
                          AND a.channel_id = c.channel_id
                        ORDER BY a.app_id) AS "apps!"
           FROM slack_channels c
           WHERE c.tenant_id = $1 AND c.problem IS NULL
             AND (c.all_budgets
                  OR EXISTS (SELECT 1 FROM slack_channel_budgets b
                             WHERE b.tenant_id = c.tenant_id AND b.workspace_id = c.workspace_id
                               AND b.channel_id = c.channel_id AND b.budget_id = $2)
                  OR EXISTS (SELECT 1 FROM slack_channel_apps a
                             WHERE a.tenant_id = c.tenant_id AND a.workspace_id = c.workspace_id
                               AND a.channel_id = c.channel_id AND a.app_id = $3))
           ORDER BY c.workspace_id, c.channel_id"#,
        tenant.as_str(),
        budget.as_str(),
        app.map(AppId::as_str),
    )
    .fetch_all(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "reading the Slack channels a budget's alerts go to",
    })?;
    rows.into_iter()
        .map(|row| {
            Ok((
                SlackWorkspaceId::parse(&row.workspace_id)
                    .map_err(invalid("a Slack workspace's id"))?,
                SlackChannelId::parse(&row.channel_id).map_err(invalid("a Slack channel's id"))?,
                alerts_of(row.all_budgets, row.no_budgets, &row.budgets, &row.apps)?,
            ))
        })
        .collect()
}

/// What an organization's recipients are worked out from.
struct RecipientsOf {
    /// Its alert address, if it has one.
    address: Option<AddressOnFile>,
    /// Whether it has one on file that isn't an address, so it is as if it had none.
    unusable: bool,
    /// Its members.
    members: Vec<Member>,
    /// The members left out, whose email on file isn't an address: one bad row leaves its member
    /// unmailed rather than every recipient of the organization.
    skipped: Vec<PersonId>,
}

/// What an organization's recipients are worked out from: its alert address, if it has one, and
/// its members. One statement.
async fn recipients_of(
    connection: &mut PgConnection,
    tenant: &TenantId,
) -> Result<RecipientsOf, LedgerError> {
    let rows = sqlx::query!(
        r#"SELECT m.person_id AS "person?", p.email AS "email?", m.role AS "role?",
                  m.budget_alerts AS setting,
                  EXISTS (SELECT 1 FROM person_identities i
                          WHERE i.person_id = m.person_id) AS "signed_in!",
                  a.address AS "address?", (a.confirmed_at IS NOT NULL) AS "confirmed!"
           FROM tenants t
           LEFT JOIN memberships m ON m.tenant_id = t.id
           LEFT JOIN people p ON p.id = m.person_id
           LEFT JOIN alert_addresses a ON a.tenant_id = t.id
           WHERE t.id = $1
           ORDER BY p.email"#,
        tenant.as_str(),
    )
    .fetch_all(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "reading an organization's alert recipients",
    })?;
    // Every row carries the organization's one alert address, if it has one.
    let stored = rows
        .first()
        .and_then(|row| Some((row.address.clone()?, row.confirmed)));
    let address = stored
        .as_ref()
        .and_then(|(address, confirmed)| on_file(address, *confirmed));
    let unusable = stored.is_some() && address.is_none();
    let mut members = Vec::new();
    let mut skipped = Vec::new();
    for row in rows {
        if let (Some(person), Some(email), Some(role)) = (row.person, row.email, row.role) {
            match Email::parse(&email) {
                Ok(email) => members.push(Member {
                    email,
                    role: person_role(&role)?,
                    setting: row.setting,
                    signed_in: row.signed_in,
                }),
                Err(_) => skipped
                    .push(PersonId::parse(&person).map_err(invalid("a membership's person"))?),
            }
        }
    }
    Ok(RecipientsOf {
        address,
        unusable,
        members,
        skipped,
    })
}
