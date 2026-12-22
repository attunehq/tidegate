//! An organization's GitHub connections (DESIGN.md, "GitHub Actions"): connecting an installation
//! of the GitHub App, which makes the key its jobs spend through; changing how it meters; and
//! disconnecting it, which revokes the key. Each is in the history. What the App records of each
//! job, and the worker's steps, are the deployment's, across organizations
//! (`crate::github_app`).

use std::collections::BTreeMap;

use snafu::ResultExt;
use sqlx::types::Json;
use tidegate_domain::access::{Audit, Define, Grant, Keys};
use tidegate_domain::errors::{
    ConnectGitHubError, DisconnectGitHubError, GitHubConnectionNotFound, InstallationConnected,
    SetGitHubSettingsError, UnknownMeter,
};
use tidegate_domain::github_app::FAILING_TRIES;
use tidegate_domain::ids::{EnvironmentId, KeyHash, KeyId, KeyName};
use tidegate_domain::model::{
    Change, ConnectGitHub, GitHubAccount, GitHubAccountKind, GitHubConnection, GitHubInstallation,
    GitHubJobCounts, GitHubSettings, KeyRequest, KeyRole, UnpricedRunner,
};
use tidegate_domain::num::{GitHubId, SafeInt, Timestamp};

use super::rows::{invalid, json};
use super::{Ledger, LedgerError, MissingRowSnafu, QuerySnafu, app_of};
use tidegate_domain::errors::CreateKeyError;

/// How far back the page's counts and unpriced labels look: a week, in milliseconds.
pub const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// How many unpriced labels the page lists for a connection, the most used first.
const UNPRICED_LISTED: i64 = 20;

impl Ledger<'_> {
    /// The organization's GitHub connections, by account login, each with what came of its jobs
    /// and the labels it couldn't price, over the last week.
    pub async fn github_connections(
        &mut self,
        _grant: &Grant<Audit>,
    ) -> Result<Vec<GitHubConnection>, LedgerError> {
        let since = self.now.get() - WEEK_MS;
        let rows = sqlx::query!(
            r#"SELECT i.id, i.key_id, i.account_id, i.account_login, i.account_kind, i.settings,
                      i.connected_at, i.uninstalled_at, k.app_id, k.environment
               FROM github_installations i
               JOIN api_keys k ON k.tenant_id = i.tenant_id AND k.id = i.key_id
               WHERE i.tenant_id = $1
               ORDER BY i.account_login, i.id"#,
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing GitHub connections",
        })?;
        let counts = sqlx::query!(
            r#"SELECT installation_id,
                      count(*) FILTER (WHERE outcome = 'granted') AS "granted!",
                      count(*) FILTER (WHERE outcome = 'denied') AS "denied!",
                      count(*) FILTER (WHERE outcome = 'covered') AS "covered!",
                      count(*) FILTER (WHERE outcome = 'skipped') AS "skipped!",
                      count(*) FILTER (WHERE last_error IS NOT NULL
                                         AND (due_at IS NULL OR tries >= $3)) AS "failed!"
               FROM github_jobs
               WHERE tenant_id = $1 AND seen_at >= $2
               GROUP BY installation_id"#,
            self.tenant.as_str(),
            since,
            FAILING_TRIES,
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "counting GitHub jobs",
        })?;
        let unpriced = sqlx::query!(
            r#"SELECT installation_id, label AS "label!", jobs AS "jobs!" FROM (
                 SELECT installation_id, label, count(*) AS jobs,
                        row_number() OVER (PARTITION BY installation_id
                                           ORDER BY count(*) DESC, label) AS rank
                 FROM github_jobs, jsonb_array_elements_text(labels) AS label
                 WHERE tenant_id = $1 AND seen_at >= $2 AND reason = 'unpriced'
                 GROUP BY installation_id, label
               ) ranked
               WHERE rank <= $3
               ORDER BY installation_id, jobs DESC, label"#,
            self.tenant.as_str(),
            since,
            UNPRICED_LISTED,
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing unpriced runner labels",
        })?;

        let safe = |what: &'static str, count: i64| SafeInt::new(count).map_err(invalid(what));
        let mut weeks = BTreeMap::new();
        for row in counts {
            weeks.insert(
                row.installation_id,
                GitHubJobCounts {
                    granted: safe("a count of jobs", row.granted)?,
                    denied: safe("a count of jobs", row.denied)?,
                    covered: safe("a count of jobs", row.covered)?,
                    skipped: safe("a count of jobs", row.skipped)?,
                    failed: safe("a count of jobs", row.failed)?,
                },
            );
        }
        let mut labels: BTreeMap<i64, Vec<UnpricedRunner>> = BTreeMap::new();
        for row in unpriced {
            labels
                .entry(row.installation_id)
                .or_default()
                .push(UnpricedRunner {
                    label: row.label,
                    jobs: safe("a count of jobs", row.jobs)?,
                });
        }
        let none = SafeInt::new(0).map_err(invalid("a count of jobs"))?;
        rows.into_iter()
            .map(|row| {
                Ok(GitHubConnection {
                    installation: GitHubId::try_from(row.id)
                        .map_err(invalid("an installation's id"))?,
                    account: account_of(row.account_id, row.account_login, &row.account_kind)?,
                    key: KeyId::parse(&row.key_id).map_err(invalid("a key's id"))?,
                    app: app_of(row.app_id.as_deref(), "a key's app")?,
                    environment: EnvironmentId::parse(&row.environment)
                        .map_err(invalid("a key's environment"))?,
                    settings: json("a GitHub connection's settings", row.settings)?,
                    connected_at: Timestamp::try_from(row.connected_at)
                        .map_err(invalid("a connection's time"))?,
                    uninstalled_at: row
                        .uninstalled_at
                        .map(Timestamp::try_from)
                        .transpose()
                        .map_err(invalid("an uninstallation's time"))?,
                    week: weeks.remove(&row.id).unwrap_or(GitHubJobCounts {
                        granted: none,
                        denied: none,
                        covered: none,
                        skipped: none,
                        failed: none,
                    }),
                    unpriced: labels.remove(&row.id).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Connects an installation on `account`, which the server has checked the caller's GitHub
    /// account owns: makes a spender key (`id`, `hash`) for the request's app and environment,
    /// then the connection, with the default settings. An installation another connection has,
    /// in this organization or any, refuses it, and the runner rolls the key back.
    pub async fn connect_github(
        &mut self,
        grant: &Grant<Keys>,
        request: &ConnectGitHub,
        account: &GitHubAccount,
        id: &KeyId,
        hash: &KeyHash,
    ) -> Result<Result<GitHubConnection, ConnectGitHubError>, LedgerError> {
        let name = format!("GitHub: {}", account.login);
        let name: String = name.chars().take(64).collect();
        let key = KeyRequest {
            name: KeyName::parse(&name).map_err(invalid("a GitHub key's name"))?,
            role: KeyRole::Spender,
            app: request.app.clone(),
            environment: request.environment.clone(),
        };
        let created = match self.create_key(grant, id, hash, &key).await? {
            Ok(created) => created,
            Err(CreateKeyError::UnknownApp(unknown)) => {
                return Ok(Err(ConnectGitHubError::UnknownApp(unknown)));
            }
        };
        let settings = GitHubSettings::default();
        let inserted = sqlx::query_scalar!(
            r#"INSERT INTO github_installations
                 (tenant_id, id, key_id, account_id, account_login, account_kind, settings,
                  connected_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               ON CONFLICT DO NOTHING
               RETURNING id"#,
            self.tenant.as_str(),
            request.installation.as_i64(),
            id.as_str(),
            account.id.as_i64(),
            account.login,
            account.kind.as_str(),
            Json(&settings) as _,
            self.now.get(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "connecting a GitHub installation",
        })?;
        if inserted.is_none() {
            return Ok(Err(ConnectGitHubError::InstallationConnected(
                InstallationConnected {
                    installation: request.installation,
                },
            )));
        }
        let installation = GitHubInstallation {
            installation: request.installation,
            account: account.clone(),
        };
        self.record(
            grant,
            Change::GitHubConnected {
                installation,
                key: id.clone(),
            },
        );
        let none = SafeInt::new(0).map_err(invalid("a count of jobs"))?;
        Ok(Ok(GitHubConnection {
            installation: request.installation,
            account: account.clone(),
            key: created.id,
            app: created.app,
            environment: created.environment,
            settings,
            connected_at: self.now,
            uninstalled_at: None,
            week: GitHubJobCounts {
                granted: none,
                denied: none,
                covered: none,
                skipped: none,
                failed: none,
            },
            unpriced: Vec::new(),
        }))
    }

    /// Sets how a connection meters. Every meter it names must be the organization's. Recorded
    /// only when the settings differ from what they were.
    pub async fn set_github_settings(
        &mut self,
        grant: &Grant<Define>,
        installation: GitHubId,
        settings: &GitHubSettings,
    ) -> Result<Result<GitHubSettings, SetGitHubSettingsError>, LedgerError> {
        let named: Vec<String> = settings
            .runner_meters
            .iter()
            .map(|(_, meter)| meter.as_str().to_owned())
            .collect();
        let missing = sqlx::query_scalar!(
            r#"SELECT named AS "named!" FROM unnest($2::text[]) AS named
               WHERE NOT EXISTS (SELECT 1 FROM meters WHERE tenant_id = $1 AND id = named)
               ORDER BY named LIMIT 1"#,
            self.tenant.as_str(),
            &named,
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "checking a GitHub connection's meters",
        })?;
        if let Some(meter) = missing {
            return Ok(Err(SetGitHubSettingsError::UnknownMeter(UnknownMeter {
                meter: tidegate_domain::ids::MeterId::parse(&meter)
                    .map_err(invalid("a meter's id"))?,
            })));
        }
        // The row is locked by the update, and the settings before are read from the same row
        // before it, so two changes at once each record what they replaced.
        let row = sqlx::query!(
            r#"WITH before AS (
                 SELECT id, settings FROM github_installations
                 WHERE tenant_id = $1 AND id = $2
                 FOR UPDATE
               )
               UPDATE github_installations i SET settings = $3
               FROM before WHERE i.tenant_id = $1 AND i.id = before.id
               RETURNING before.settings AS before, i.account_id, i.account_login, i.account_kind"#,
            self.tenant.as_str(),
            installation.as_i64(),
            Json(settings) as _,
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "setting a GitHub connection's settings",
        })?;
        let Some(row) = row else {
            return Ok(Err(SetGitHubSettingsError::GitHubConnectionNotFound(
                GitHubConnectionNotFound { installation },
            )));
        };
        let before: GitHubSettings = json("a GitHub connection's settings", row.before)?;
        if before != *settings {
            self.record(
                grant,
                Change::GitHubSettingsChanged {
                    installation: GitHubInstallation {
                        installation,
                        account: account_of(row.account_id, row.account_login, &row.account_kind)?,
                    },
                    before,
                    after: settings.clone(),
                },
            );
        }
        Ok(Ok(settings.clone()))
    }

    /// Disconnects an installation: revokes its key, which deletes the connection, its jobs,
    /// runs, and durations with it.
    pub async fn disconnect_github(
        &mut self,
        grant: &Grant<Keys>,
        installation: GitHubId,
    ) -> Result<Result<(), DisconnectGitHubError>, LedgerError> {
        let row = sqlx::query!(
            "SELECT key_id, account_id, account_login, account_kind FROM github_installations
             WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
            self.tenant.as_str(),
            installation.as_i64(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a GitHub connection",
        })?;
        let Some(row) = row else {
            return Ok(Err(DisconnectGitHubError::GitHubConnectionNotFound(
                GitHubConnectionNotFound { installation },
            )));
        };
        let key = KeyId::parse(&row.key_id).map_err(invalid("a key's id"))?;
        if self.revoke_key(grant, &key).await?.is_err() {
            // The connection's foreign key holds its key while the row is locked.
            return MissingRowSnafu {
                what: "GitHub connection's key",
            }
            .fail();
        }
        self.record(
            grant,
            Change::GitHubDisconnected {
                installation: GitHubInstallation {
                    installation,
                    account: account_of(row.account_id, row.account_login, &row.account_kind)?,
                },
            },
        );
        Ok(Ok(()))
    }
}

/// An installation's account, as its row holds it.
fn account_of(id: i64, login: String, kind: &str) -> Result<GitHubAccount, LedgerError> {
    Ok(GitHubAccount {
        id: GitHubId::try_from(id).map_err(invalid("a GitHub account's id"))?,
        login,
        kind: GitHubAccountKind::parse(kind).ok_or_else(|| LedgerError::InvalidRow {
            what: "a GitHub account's kind",
            message: format!("{kind:?} is not a kind of GitHub account"),
        })?,
    })
}
