//! The Slack channels an organization's budget alerts and access changes are posted to: listing
//! them, the start and finish of adding one through Slack, changing what one gets, and removing
//! one (DESIGN.md, "Slack"). Which channels a firing posts to is the alert job's
//! (`super::alerts`); which an access change posts to, the history's (`super::Ledger::write_history`).
//!
//! A channel is its workspace's and its own Slack ids, so adding one again replaces it, its
//! webhook, and its choices, and clears its problem: the way back for a channel Slack stopped
//! taking posts for.
//!
//! Every change that locks a channel's row takes the organization's row first
//! ([`Ledger::lock_tenant_for_slack`]): an access change's posts lock the channels they go to,
//! and a change of an admin's membership has locked the organization by then, so a channel's
//! change taking them the other way round could deadlock with it.

use snafu::ResultExt;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use tidegate_domain::access::{Audit, Grant, Members};
use tidegate_domain::credentials::{Token, sha256_hex};
use tidegate_domain::errors::{
    RemoveSlackChannelError, SetChannelAlertsError, SlackChannelNotFound, StartSlackInstallError,
    UnknownApp, UnknownBudget,
};
use tidegate_domain::ids::{AppId, BudgetId, PersonId, SlackChannelId, SlackWorkspaceId, TenantId};
use tidegate_domain::model::{Change, ChannelAlerts, ChannelPosts, SlackChannel, SlackProblem};
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::slack::welcome_post;
use tidegate_domain::site::Origin;
use tidegate_domain::slack::{INSTALL_LIFETIME_MS, Installed};

use super::rows::{invalid, json};
use super::{Ledger, LedgerError, QuerySnafu};
use crate::clock::Clock;
use crate::slack::{PostKind, QueuedPost, enqueue_posts};

impl Ledger<'_> {
    /// Every Slack channel the organization's alerts are posted to, by workspace name, then
    /// channel name. One statement.
    pub async fn slack_channels(
        &mut self,
        _grant: &Grant<Audit>,
    ) -> Result<Vec<SlackChannel>, LedgerError> {
        let rows = sqlx::query!(
            r#"SELECT c.workspace_id, c.workspace, c.channel_id, c.channel, c.all_budgets,
                      c.no_budgets, c.access_changes, c.added_at, c.problem,
                      ARRAY(SELECT b.budget_id FROM slack_channel_budgets b
                            WHERE b.tenant_id = c.tenant_id AND b.workspace_id = c.workspace_id
                              AND b.channel_id = c.channel_id
                            ORDER BY b.budget_id) AS "budgets!",
                      ARRAY(SELECT a.app_id FROM slack_channel_apps a
                            WHERE a.tenant_id = c.tenant_id AND a.workspace_id = c.workspace_id
                              AND a.channel_id = c.channel_id
                            ORDER BY a.app_id) AS "apps!"
               FROM slack_channels c
               WHERE c.tenant_id = $1
               ORDER BY c.workspace, c.channel, c.workspace_id, c.channel_id"#,
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading the Slack channels",
        })?;
        rows.into_iter()
            .map(|row| {
                channel(ChannelRow {
                    workspace_id: row.workspace_id,
                    workspace: row.workspace,
                    channel_id: row.channel_id,
                    channel: row.channel,
                    all_budgets: row.all_budgets,
                    no_budgets: row.no_budgets,
                    access_changes: row.access_changes,
                    added_at: row.added_at,
                    problem: row.problem,
                    budgets: row.budgets,
                    apps: row.apps,
                })
            })
            .collect()
    }

    /// Starts adding a Slack channel that is to get `posts`, as the caller's session (by its
    /// hash): records it under `state`'s hash, good for [`INSTALL_LIFETIME_MS`], for Slack's
    /// callback to finish. Refused, changing nothing, if `posts` names a budget or app the
    /// organization doesn't have. One statement; nothing is recorded in the history until the
    /// channel is added.
    pub async fn start_slack_install(
        &mut self,
        _grant: &Grant<Members>,
        session_hash: &str,
        posts: &ChannelPosts,
        state: &Token,
    ) -> Result<Result<(), StartSlackInstallError>, LedgerError> {
        let Choices { budgets, apps, .. } = choices(posts.alerts());
        let row = sqlx::query!(
            r#"WITH unknown AS (
                 SELECT (SELECT b FROM unnest($2::text[]) b
                         WHERE NOT EXISTS (SELECT 1 FROM budgets
                                           WHERE tenant_id = $1 AND id = b)
                         ORDER BY b LIMIT 1) AS budget,
                        (SELECT a FROM unnest($3::text[]) a
                         WHERE NOT EXISTS (SELECT 1 FROM apps WHERE tenant_id = $1 AND id = a)
                         ORDER BY a LIMIT 1) AS app
               ), started AS (
                 INSERT INTO slack_installs
                   (state_hash, tenant_id, session_hash, alerts, access_changes, expires_at)
                 SELECT $4, $1, $5, $6, $8, $7 FROM unknown
                 WHERE unknown.budget IS NULL AND unknown.app IS NULL
               )
               SELECT budget, app FROM unknown"#,
            self.tenant.as_str(),
            &budgets as &[&str],
            &apps as &[&str],
            state.hash(),
            session_hash,
            Json(posts.alerts()) as _,
            self.now.get() + INSTALL_LIFETIME_MS,
            posts.access_changes(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "starting to add a Slack channel",
        })?;
        unknown(row.budget, row.app).map(|refused| match refused {
            Some(Unknown::Budget(budget)) => Err(StartSlackInstallError::UnknownBudget(budget)),
            Some(Unknown::App(app)) => Err(StartSlackInstallError::UnknownApp(app)),
            None => Ok(()),
        })
    }

    /// Adds the channel Slack answered, getting `posts`, as `person`, whom its welcome post
    /// names: a new channel, or one added before, whose webhook, names, and choices this
    /// replaces, clearing its problem. A chosen budget or app removed since the addition started
    /// is left out. Queues the post that greets the channel, and records the addition. Answers
    /// the channel. Four statements: the organization's lock
    /// ([`Ledger::lock_tenant_for_slack`]), the channel, its choices, then reading it back.
    pub async fn add_slack_channel(
        &mut self,
        grant: &Grant<Members>,
        person: &PersonId,
        installed: &Installed,
        posts: &ChannelPosts,
        origin: &Origin,
    ) -> Result<SlackChannel, LedgerError> {
        self.lock_tenant_for_slack().await?;
        let Choices { all, none, .. } = choices(posts.alerts());
        let names = sqlx::query!(
            r#"WITH added AS (
                 INSERT INTO slack_channels AS c
                   (tenant_id, workspace_id, channel_id, workspace, channel, webhook,
                    all_budgets, no_budgets, access_changes, added_at, problem)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $10, $11, $8, NULL)
                 ON CONFLICT (tenant_id, workspace_id, channel_id) DO UPDATE
                 SET workspace = excluded.workspace, channel = excluded.channel,
                     webhook = excluded.webhook, all_budgets = excluded.all_budgets,
                     no_budgets = excluded.no_budgets, access_changes = excluded.access_changes,
                     added_at = excluded.added_at, problem = NULL
               )
               SELECT (SELECT name FROM tenants WHERE id = $1) AS "organization!",
                      (SELECT coalesce(name, email) FROM people WHERE id = $9) AS "person!""#,
            self.tenant.as_str(),
            installed.workspace_id.as_str(),
            installed.channel_id.as_str(),
            installed.workspace,
            installed.channel,
            installed.webhook.expose(),
            all,
            self.now.get(),
            person.as_str(),
            none,
            posts.access_changes(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "adding a Slack channel",
        })?;
        set_choices(
            &mut *self.conn,
            &self.tenant,
            &installed.workspace_id,
            &installed.channel_id,
            posts,
        )
        .await?;
        let added = self
            .slack_channel(&installed.workspace_id, &installed.channel_id)
            .await?
            .ok_or(LedgerError::MissingRow {
                what: "Slack channel just added",
            })?;
        let welcome = welcome_post(
            &names.organization,
            &names.person,
            &added.alerts,
            added.access_changes,
            origin,
            &self.tenant,
        );
        let queued = [QueuedPost {
            tenant: &self.tenant,
            workspace: &added.workspace_id,
            channel: &added.channel_id,
            payload: &welcome,
            kind: PostKind::ChannelAdded,
        }];
        enqueue_posts(&mut *self.conn, self.now.get(), &queued)
            .await
            .context(QuerySnafu {
                doing: "queueing a Slack channel's welcome",
            })?;
        self.record(
            grant,
            Change::SlackChannelAdded {
                workspace: added.workspace.clone(),
                channel: added.channel.clone(),
                alerts: added.alerts.clone(),
                access_changes: added.access_changes,
            },
        );
        Ok(added)
    }

    /// Changes what a channel gets, to `posts`, and records it if that differs. Refused, changing
    /// nothing, for a channel the organization's alerts don't go to, or `posts` naming a budget or
    /// app it doesn't have. Answers the channel. Four statements: the organization's lock
    /// ([`Ledger::lock_tenant_for_slack`]); the channel, under its row's lock; the budgets and apps
    /// named; its choices.
    pub async fn set_slack_channel_alerts(
        &mut self,
        grant: &Grant<Members>,
        workspace: &SlackWorkspaceId,
        channel: &SlackChannelId,
        posts: &ChannelPosts,
    ) -> Result<Result<SlackChannel, SetChannelAlertsError>, LedgerError> {
        self.lock_tenant_for_slack().await?;
        let Some(before) = self.slack_channel(workspace, channel).await? else {
            return Ok(Err(SetChannelAlertsError::SlackChannelNotFound(
                SlackChannelNotFound {
                    workspace: workspace.clone(),
                    channel: channel.clone(),
                },
            )));
        };
        let Choices { budgets, apps, .. } = choices(posts.alerts());
        let row = sqlx::query!(
            r#"SELECT (SELECT b FROM unnest($2::text[]) b
                       WHERE NOT EXISTS (SELECT 1 FROM budgets WHERE tenant_id = $1 AND id = b)
                       ORDER BY b LIMIT 1) AS budget,
                      (SELECT a FROM unnest($3::text[]) a
                       WHERE NOT EXISTS (SELECT 1 FROM apps WHERE tenant_id = $1 AND id = a)
                       ORDER BY a LIMIT 1) AS app"#,
            self.tenant.as_str(),
            &budgets as &[&str],
            &apps as &[&str],
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading the budgets and apps a Slack channel is to get",
        })?;
        match unknown(row.budget, row.app)? {
            Some(Unknown::Budget(budget)) => {
                return Ok(Err(SetChannelAlertsError::UnknownBudget(budget)));
            }
            Some(Unknown::App(app)) => return Ok(Err(SetChannelAlertsError::UnknownApp(app))),
            None => {}
        }
        set_choices(&mut *self.conn, &self.tenant, workspace, channel, posts).await?;
        if before.alerts != *posts.alerts() || before.access_changes != posts.access_changes() {
            self.record(
                grant,
                Change::SlackChannelAlertsChanged {
                    workspace: before.workspace.clone(),
                    channel: before.channel.clone(),
                    before: before.alerts.clone(),
                    after: posts.alerts().clone(),
                    access_changes_before: before.access_changes,
                    access_changes_after: posts.access_changes(),
                },
            );
        }
        Ok(Ok(SlackChannel {
            alerts: posts.alerts().clone(),
            access_changes: posts.access_changes(),
            ..before
        }))
    }

    /// Removes a channel from the organization's alerts, with its choices and its posts, sent or
    /// not, and records it. Its webhook stays at Slack until the workspace's admins remove it
    /// there, but nothing posts to it. Two statements: the organization's lock
    /// ([`Ledger::lock_tenant_for_slack`]), then the channel.
    pub async fn remove_slack_channel(
        &mut self,
        grant: &Grant<Members>,
        workspace: &SlackWorkspaceId,
        channel: &SlackChannelId,
    ) -> Result<Result<(), RemoveSlackChannelError>, LedgerError> {
        self.lock_tenant_for_slack().await?;
        let removed = sqlx::query!(
            "DELETE FROM slack_channels
             WHERE tenant_id = $1 AND workspace_id = $2 AND channel_id = $3
             RETURNING workspace, channel",
            self.tenant.as_str(),
            workspace.as_str(),
            channel.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing a Slack channel",
        })?;
        let Some(removed) = removed else {
            return Ok(Err(RemoveSlackChannelError::SlackChannelNotFound(
                SlackChannelNotFound {
                    workspace: workspace.clone(),
                    channel: channel.clone(),
                },
            )));
        };
        self.record(
            grant,
            Change::SlackChannelRemoved {
                workspace: removed.workspace,
                channel: removed.channel,
            },
        );
        Ok(Ok(()))
    }

    /// One channel, under its row's lock until the change commits, or `None` if the
    /// organization's alerts don't go to it. One statement.
    async fn slack_channel(
        &mut self,
        workspace: &SlackWorkspaceId,
        channel_id: &SlackChannelId,
    ) -> Result<Option<SlackChannel>, LedgerError> {
        let row = sqlx::query!(
            r#"SELECT c.workspace_id, c.workspace, c.channel_id, c.channel, c.all_budgets,
                      c.no_budgets, c.access_changes, c.added_at, c.problem,
                      ARRAY(SELECT b.budget_id FROM slack_channel_budgets b
                            WHERE b.tenant_id = c.tenant_id AND b.workspace_id = c.workspace_id
                              AND b.channel_id = c.channel_id
                            ORDER BY b.budget_id) AS "budgets!",
                      ARRAY(SELECT a.app_id FROM slack_channel_apps a
                            WHERE a.tenant_id = c.tenant_id AND a.workspace_id = c.workspace_id
                              AND a.channel_id = c.channel_id
                            ORDER BY a.app_id) AS "apps!"
               FROM slack_channels c
               WHERE c.tenant_id = $1 AND c.workspace_id = $2 AND c.channel_id = $3
               FOR UPDATE OF c"#,
            self.tenant.as_str(),
            workspace.as_str(),
            channel_id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a Slack channel",
        })?;
        row.map(|row| {
            channel(ChannelRow {
                workspace_id: row.workspace_id,
                workspace: row.workspace,
                channel_id: row.channel_id,
                channel: row.channel,
                all_budgets: row.all_budgets,
                no_budgets: row.no_budgets,
                access_changes: row.access_changes,
                added_at: row.added_at,
                problem: row.problem,
                budgets: row.budgets,
                apps: row.apps,
            })
        })
        .transpose()
    }
}

/// A channel addition Slack's callback finishes: the organization, the session that started it,
/// by its hash, and what the channel is to get.
#[derive(Clone, Debug)]
pub struct StartedInstall {
    /// The organization.
    pub tenant: TenantId,
    /// The session that started it, by its SHA-256, which the callback acts as.
    pub session_hash: String,
    /// What the channel is to get.
    pub posts: ChannelPosts,
}

/// Takes the channel addition `state` started, once: deletes it, and answers it if its ten
/// minutes aren't up and its organization isn't being purged. `None` for a `state` that is no
/// addition's, one already taken, or one too old. One statement.
pub async fn take_slack_install(
    pool: &PgPool,
    clock: &Clock,
    state: &str,
) -> Result<Option<StartedInstall>, LedgerError> {
    let now = clock.now().get();
    let row = sqlx::query!(
        r#"DELETE FROM slack_installs i
           USING tenants t
           WHERE i.state_hash = $1 AND t.id = i.tenant_id
           RETURNING i.tenant_id, i.session_hash, i.alerts, i.access_changes, i.expires_at,
                     t.purged_at IS NOT NULL AS "purged!""#,
        sha256_hex(state),
    )
    .fetch_optional(pool)
    .await
    .context(QuerySnafu {
        doing: "finishing a Slack channel's addition",
    })?;
    let Some(row) = row.filter(|row| row.expires_at > now && !row.purged) else {
        return Ok(None);
    };
    Ok(Some(StartedInstall {
        tenant: TenantId::parse(&row.tenant_id).map_err(invalid("a channel addition's tenant"))?,
        session_hash: row.session_hash,
        posts: ChannelPosts::new(
            json("a channel addition's alerts", row.alerts)?,
            row.access_changes,
        )
        .map_err(invalid("what a channel addition is to get"))?,
    }))
}

/// A channel's row, as the statements above read it.
struct ChannelRow {
    workspace_id: String,
    workspace: String,
    channel_id: String,
    channel: String,
    all_budgets: bool,
    no_budgets: bool,
    access_changes: bool,
    added_at: i64,
    problem: Option<String>,
    budgets: Vec<String>,
    apps: Vec<String>,
}

/// A channel, from its row.
fn channel(row: ChannelRow) -> Result<SlackChannel, LedgerError> {
    let alerts = alerts_of(row.all_budgets, row.no_budgets, &row.budgets, &row.apps)?;
    let problem = row
        .problem
        .map(|problem| {
            SlackProblem::parse(&problem).ok_or_else(|| LedgerError::InvalidRow {
                what: "a Slack channel's problem",
                message: format!("{problem:?} is not a problem"),
            })
        })
        .transpose()?;
    Ok(SlackChannel {
        workspace_id: SlackWorkspaceId::parse(&row.workspace_id)
            .map_err(invalid("a Slack workspace's id"))?,
        workspace: row.workspace,
        channel_id: SlackChannelId::parse(&row.channel_id)
            .map_err(invalid("a Slack channel's id"))?,
        channel: row.channel,
        alerts,
        access_changes: row.access_changes,
        added_at: Timestamp::try_from(row.added_at)
            .map_err(invalid("when a Slack channel was added"))?,
        problem,
    })
}

/// Which budgets' alerts a channel gets, from its row (`all_budgets`, `no_budgets`) and its
/// choices' rows, each in id order. Every budget's when `all`; the chosen budgets and apps when
/// any are left; none when `none`; else the chosen ones, all removed. Choices outrank `none`, so
/// a channel the build before schema 23 set to chosen budgets after this build set it to none
/// reads as what it set last.
pub(super) fn alerts_of(
    all: bool,
    none: bool,
    budgets: &[String],
    apps: &[String],
) -> Result<ChannelAlerts, LedgerError> {
    if all {
        return Ok(ChannelAlerts::All {});
    }
    if none && budgets.is_empty() && apps.is_empty() {
        return Ok(ChannelAlerts::None {});
    }
    Ok(ChannelAlerts::Chosen {
        budgets: budgets
            .iter()
            .map(|id| BudgetId::parse(id).map_err(invalid("a Slack channel's budget")))
            .collect::<Result<_, _>>()?,
        apps: apps
            .iter()
            .map(|id| AppId::parse(id).map_err(invalid("a Slack channel's app")))
            .collect::<Result<_, _>>()?,
    })
}

/// Which budgets' alerts a channel gets, as the tables hold it.
struct Choices<'a> {
    /// Every budget's (`slack_channels.all_budgets`).
    all: bool,
    /// No budget's (`slack_channels.no_budgets`).
    none: bool,
    /// The budgets chosen.
    budgets: Vec<&'a str>,
    /// The apps chosen.
    apps: Vec<&'a str>,
}

/// `alerts` as the tables hold it.
fn choices(alerts: &ChannelAlerts) -> Choices<'_> {
    match alerts {
        ChannelAlerts::All {} => Choices {
            all: true,
            none: false,
            budgets: Vec::new(),
            apps: Vec::new(),
        },
        ChannelAlerts::Chosen { budgets, apps } => Choices {
            all: false,
            none: false,
            budgets: budgets.iter().map(BudgetId::as_str).collect(),
            apps: apps.iter().map(AppId::as_str).collect(),
        },
        ChannelAlerts::None {} => Choices {
            all: false,
            none: true,
            budgets: Vec::new(),
            apps: Vec::new(),
        },
    }
}

/// Makes a channel's row and choices hold `posts`: whether it gets every budget's alerts or
/// none, and access changes, then its chosen budgets and apps, each that exists, dropping the
/// rest. One statement.
async fn set_choices(
    connection: &mut PgConnection,
    tenant: &TenantId,
    workspace: &SlackWorkspaceId,
    channel: &SlackChannelId,
    posts: &ChannelPosts,
) -> Result<(), LedgerError> {
    let Choices {
        all,
        none,
        budgets,
        apps,
    } = choices(posts.alerts());
    sqlx::query!(
        r#"WITH channel AS (
             UPDATE slack_channels
             SET all_budgets = $4, no_budgets = $7, access_changes = $8
             WHERE tenant_id = $1 AND workspace_id = $2 AND channel_id = $3
           ), dropped_budgets AS (
             DELETE FROM slack_channel_budgets
             WHERE tenant_id = $1 AND workspace_id = $2 AND channel_id = $3
               AND budget_id <> ALL ($5::text[])
           ), dropped_apps AS (
             DELETE FROM slack_channel_apps
             WHERE tenant_id = $1 AND workspace_id = $2 AND channel_id = $3
               AND app_id <> ALL ($6::text[])
           ), chosen_budgets AS (
             INSERT INTO slack_channel_budgets (tenant_id, workspace_id, channel_id, budget_id)
             SELECT $1, $2, $3, b.id FROM budgets b
             WHERE b.tenant_id = $1 AND b.id = ANY ($5::text[])
             ON CONFLICT DO NOTHING
           )
           INSERT INTO slack_channel_apps (tenant_id, workspace_id, channel_id, app_id)
           SELECT $1, $2, $3, a.id FROM apps a
           WHERE a.tenant_id = $1 AND a.id = ANY ($6::text[])
           ON CONFLICT DO NOTHING"#,
        tenant.as_str(),
        workspace.as_str(),
        channel.as_str(),
        all,
        &budgets as &[&str],
        &apps as &[&str],
        none,
        posts.access_changes(),
    )
    .execute(connection)
    .await
    .context(QuerySnafu {
        doing: "setting what a Slack channel gets",
    })?;
    Ok(())
}

/// A budget or app a request named that the organization doesn't have.
enum Unknown {
    Budget(UnknownBudget),
    App(UnknownApp),
}

/// The first budget, else app, a request named that the organization doesn't have, from the
/// statements above.
fn unknown(budget: Option<String>, app: Option<String>) -> Result<Option<Unknown>, LedgerError> {
    if let Some(budget) = budget {
        return Ok(Some(Unknown::Budget(UnknownBudget {
            budget: BudgetId::parse(&budget).map_err(invalid("a budget named"))?,
        })));
    }
    if let Some(app) = app {
        return Ok(Some(Unknown::App(UnknownApp {
            app: AppId::parse(&app).map_err(invalid("an app named"))?,
        })));
    }
    Ok(None)
}
