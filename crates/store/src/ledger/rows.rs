//! Rows as the ledger reads them, decoded through today's value rules: a row that
//! breaks one fails the call with [`LedgerError::InvalidRow`], a 500, rather than reaching an
//! answer.

use std::fmt;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use tidegate_domain::InvalidValue;
use tidegate_domain::ids::{AppId, BudgetId, BudgetName, EnvironmentId, MeterId};
use tidegate_domain::maps::{Labels, Split, SplitKeys};
use tidegate_domain::model::{
    AlertSet, BudgetDefinition, BudgetMeters, BudgetStatus, BudgetWindow, EffectivePrice, KeyRole,
    MeterSet, PersonRole, Price, Step, Steps, TierMeters, Tiers, Window, WindowLength,
};
use tidegate_domain::num::{Microdollars, Quantity, Timestamp, Units};
use tidegate_domain::rules::totals::Total;
use tidegate_domain::rules::windows::window_at;

use super::LedgerError;

/// The error for a value read as `what` that breaks its rule.
pub(super) fn invalid<E: fmt::Display>(what: &'static str) -> impl FnOnce(E) -> LedgerError {
    move |error| LedgerError::InvalidRow {
        what,
        message: error.to_string(),
    }
}

/// A `jsonb` value decoded as `T`, which runs `T`'s value rules.
pub(super) fn json<T: DeserializeOwned>(
    what: &'static str,
    value: serde_json::Value,
) -> Result<T, LedgerError> {
    serde_json::from_value(value).map_err(invalid(what))
}

/// A stored split, as a `jsonb` object of the split labels' values.
pub(super) fn split(value: serde_json::Value) -> Result<Split, LedgerError> {
    json("a split", value)
}

/// A total Postgres wrote as text: a `bigint` or a `numeric` sum, which may pass 2^64.
pub(super) fn total(what: &'static str, text: &str) -> Result<Total, LedgerError> {
    Total::parse(text).map_err(invalid(what))
}

/// A key's role, as the tables spell it.
pub(super) fn key_role(text: &str) -> Result<KeyRole, LedgerError> {
    match text {
        "spender" => Ok(KeyRole::Spender),
        "manager" => Ok(KeyRole::Manager),
        other => Err(LedgerError::InvalidRow {
            what: "a key's role",
            message: format!("{other:?} is not a key role"),
        }),
    }
}

/// A person's role, as the tables spell it.
pub(super) fn person_role(text: &str) -> Result<PersonRole, LedgerError> {
    match text {
        "admin" => Ok(PersonRole::Admin),
        "member" => Ok(PersonRole::Member),
        other => Err(LedgerError::InvalidRow {
            what: "a person's role",
            message: format!("{other:?} is not a person role"),
        }),
    }
}

/// A budget, as the ledger works with it: its definition, its effective anchor (the
/// definition's, else its first reservation's, else none yet), and its status.
#[derive(Clone, Debug)]
pub(crate) struct Budget {
    pub(crate) definition: BudgetDefinition,
    pub(crate) anchor: Option<Timestamp>,
    pub(crate) status: BudgetStatus,
}

impl Budget {
    /// The window a charge at `at` counts in, or none before the budget's first charge. Windows
    /// repeat both ways from a definition's anchor; one anchored at its first charge has none
    /// before it, so a charge timed earlier counts in the first. With no lock ordering calls, a
    /// call can read the time, then find the budget anchored by one that read it later.
    pub(crate) fn window_at(&self, at: Timestamp) -> Option<Window> {
        let anchor = self.anchor?;
        let at = match self.definition.window.anchor {
            Some(_) => at,
            None => at.max(anchor),
        };
        Some(window_at(self.definition.window.length, anchor, at))
    }
}

/// A row of `budgets`, as every query of whole budgets selects it, with `meters`: a budget in
/// units has its one meter in `meter_id`, and `meters` is it; one in micro-dollars has none
/// there, and `meters` is its rows in `budget_meters`, by id. Also read from JSON, with the
/// columns' names, where one statement reads budgets beside other rows.
#[derive(Deserialize)]
pub(super) struct BudgetRow {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) meter_id: Option<String>,
    pub(super) meters: Vec<String>,
    pub(super) limit_quantity: i64,
    pub(super) app_id: Option<String>,
    pub(super) environment: Option<String>,
    pub(super) labels: serde_json::Value,
    pub(super) split_by: serde_json::Value,
    pub(super) window_length: serde_json::Value,
    pub(super) anchor: Option<i64>,
    pub(super) first_charged_at: Option<i64>,
    pub(super) status: String,
}

impl BudgetRow {
    /// The budget the row holds.
    pub(super) fn decode(self) -> Result<Budget, LedgerError> {
        let anchor = self
            .anchor
            .map(Timestamp::try_from)
            .transpose()
            .map_err(invalid("a budget's anchor"))?;
        let first_charged_at = self
            .first_charged_at
            .map(Timestamp::try_from)
            .transpose()
            .map_err(invalid("a budget's first charge"))?;
        let definition = BudgetDefinition {
            id: BudgetId::parse(&self.id).map_err(invalid("a budget's id"))?,
            name: BudgetName::parse(&self.name).map_err(invalid("a budget's name"))?,
            meters: match self.meter_id {
                Some(meter) => BudgetMeters::Units(
                    MeterId::parse(&meter).map_err(invalid("a budget's meter"))?,
                ),
                None => BudgetMeters::Microdollars(
                    MeterSet::new(
                        self.meters
                            .iter()
                            .map(|meter| MeterId::parse(meter))
                            .collect::<Result<_, _>>()
                            .map_err(invalid("a budget's meters"))?,
                    )
                    .map_err(invalid("a budget's meters"))?,
                ),
            },
            limit: Quantity::try_from(self.limit_quantity).map_err(invalid("a budget's limit"))?,
            app: self
                .app_id
                .as_deref()
                .map(AppId::parse)
                .transpose()
                .map_err(invalid("a budget's app"))?,
            environment: self
                .environment
                .as_deref()
                .map(EnvironmentId::parse)
                .transpose()
                .map_err(invalid("a budget's environment"))?,
            labels: json::<Labels>("a budget's labels", self.labels)?,
            split_by: json::<SplitKeys>("a budget's split keys", self.split_by)?,
            window: BudgetWindow {
                length: json::<WindowLength>("a budget's window length", self.window_length)?,
                anchor,
            },
        };
        let status = BudgetStatus::parse(&self.status).ok_or_else(|| LedgerError::InvalidRow {
            what: "a budget's status",
            message: format!("{:?} is not a budget status", self.status),
        })?;
        Ok(Budget {
            definition,
            anchor: anchor.or(first_charged_at),
            status,
        })
    }
}

/// A budget, as its state is read: the budget, and its alerts. Only reads of whole budgets for
/// their states and the alerts job read the alerts; a reservation never does.
#[derive(Clone, Debug)]
pub(crate) struct Stated {
    pub(crate) budget: Budget,
    pub(crate) alerts: AlertSet,
}

/// A row of `budgets` as [`BudgetRow`], with its alerts, as `jsonb`: an array of
/// `{"kind", "percent"}`.
#[derive(Deserialize)]
pub(super) struct StateRow {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) meter_id: Option<String>,
    pub(super) meters: Vec<String>,
    pub(super) limit_quantity: i64,
    pub(super) app_id: Option<String>,
    pub(super) environment: Option<String>,
    pub(super) labels: serde_json::Value,
    pub(super) split_by: serde_json::Value,
    pub(super) window_length: serde_json::Value,
    pub(super) anchor: Option<i64>,
    pub(super) first_charged_at: Option<i64>,
    pub(super) status: String,
    pub(super) alerts: serde_json::Value,
}

impl StateRow {
    /// The budget the row holds, with its alerts.
    pub(super) fn decode(self) -> Result<Stated, LedgerError> {
        let alerts = json::<AlertSet>("a budget's alerts", self.alerts)?;
        let budget = BudgetRow {
            id: self.id,
            name: self.name,
            meter_id: self.meter_id,
            meters: self.meters,
            limit_quantity: self.limit_quantity,
            app_id: self.app_id,
            environment: self.environment,
            labels: self.labels,
            split_by: self.split_by,
            window_length: self.window_length,
            anchor: self.anchor,
            first_charged_at: self.first_charged_at,
            status: self.status,
        }
        .decode()?;
        Ok(Stated { budget, alerts })
    }
}

/// A row of `tenant_prices`, also read from JSON with the columns' names. The tier columns are
/// all null for a price without tiers.
#[derive(Debug, Deserialize)]
pub(super) struct PriceRow {
    pub(super) meter_id: String,
    pub(super) starts_at: i64,
    pub(super) microdollars: i64,
    pub(super) units: i64,
    /// Whether it is a list price, the deployment's, rather than the tenant's own. Read from
    /// JSON, which prices only need, as false.
    #[serde(default)]
    pub(super) listed: bool,
    #[serde(default)]
    pub(super) tier_meters: Option<Vec<String>>,
    #[serde(default)]
    pub(super) tier_from: Option<Vec<i64>>,
    #[serde(default)]
    pub(super) tier_microdollars: Option<Vec<i64>>,
    #[serde(default)]
    pub(super) tier_units: Option<Vec<i64>>,
}

impl PriceRow {
    /// The price the row holds.
    pub(super) fn decode(self) -> Result<Price, LedgerError> {
        Ok(Price {
            meter: MeterId::parse(&self.meter_id).map_err(invalid("a price's meter"))?,
            starts_at: Timestamp::try_from(self.starts_at).map_err(invalid("a price's start"))?,
            microdollars: Microdollars::try_from(self.microdollars)
                .map_err(invalid("a price's micro-dollars"))?,
            units: Units::try_from(self.units).map_err(invalid("a price's units"))?,
            tiers: tiers_of(
                self.tier_meters,
                self.tier_from,
                self.tier_microdollars,
                self.tier_units,
            )?,
        })
    }

    /// The price the row holds, and whether it is a list price.
    pub(super) fn effective(self) -> Result<EffectivePrice, LedgerError> {
        let list_price = self.listed;
        let price = self.decode()?;
        Ok(EffectivePrice {
            meter: price.meter,
            starts_at: price.starts_at,
            microdollars: price.microdollars,
            units: price.units,
            tiers: price.tiers,
            list_price,
        })
    }
}

/// A price's tiers as its row's columns hold them: none if every column is null, else the meters
/// and, step by step, each one's start and rate, in order.
fn tiers_of(
    meters: Option<Vec<String>>,
    from: Option<Vec<i64>>,
    microdollars: Option<Vec<i64>>,
    units: Option<Vec<i64>>,
) -> Result<Option<Tiers>, LedgerError> {
    let (meters, from, microdollars, units) = match (meters, from, microdollars, units) {
        (None, None, None, None) => return Ok(None),
        (Some(meters), Some(from), Some(microdollars), Some(units))
            if from.len() == microdollars.len() && from.len() == units.len() =>
        {
            (meters, from, microdollars, units)
        }
        _ => {
            return Err(LedgerError::InvalidRow {
                what: "a price's tiers",
                message: "its columns are not all null, or all set with a value for each step"
                    .to_owned(),
            });
        }
    };
    let over = meters
        .iter()
        .map(|meter| MeterId::parse(meter))
        .collect::<Result<Vec<_>, _>>()
        .and_then(TierMeters::new)
        .map_err(invalid("a price's tier meters"))?;
    let steps = from
        .into_iter()
        .zip(microdollars)
        .zip(units)
        .map(|((from, microdollars), units)| {
            Ok(Step {
                from: Quantity::try_from(from)?,
                microdollars: Microdollars::try_from(microdollars)?,
                units: Units::try_from(units)?,
            })
        })
        .collect::<Result<Vec<_>, InvalidValue>>()
        .and_then(Steps::new)
        .map_err(invalid("a price's steps"))?;
    Ok(Some(Tiers { over, steps }))
}

/// A price's tiers as its row's columns take them: each null for a price without tiers.
pub(crate) struct TierColumns<'a> {
    pub(crate) meters: Option<Vec<&'a str>>,
    pub(crate) from: Option<Vec<i64>>,
    pub(crate) microdollars: Option<Vec<i64>>,
    pub(crate) units: Option<Vec<i64>>,
}

impl<'a> TierColumns<'a> {
    /// The columns of `price`'s tiers.
    pub(crate) fn of(price: &'a Price) -> Self {
        let Some(tiers) = &price.tiers else {
            return Self {
                meters: None,
                from: None,
                microdollars: None,
                units: None,
            };
        };
        let steps = tiers.steps.as_slice();
        Self {
            meters: Some(tiers.over.as_slice().iter().map(MeterId::as_str).collect()),
            from: Some(steps.iter().map(|step| step.from.as_i64()).collect()),
            microdollars: Some(
                steps
                    .iter()
                    .map(|step| step.microdollars.as_i64())
                    .collect(),
            ),
            units: Some(steps.iter().map(|step| step.units.as_i64()).collect()),
        }
    }
}
