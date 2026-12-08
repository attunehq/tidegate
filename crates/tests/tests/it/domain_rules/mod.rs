//! The ledger's pure rules: windows, prices and costs, splits, budget state and spend
//! report arithmetic, calendar periods, and history pages.
//!
//! The vectors come from the TypeScript tests (`src/windows.test.ts`, `src/prices.test.ts`,
//! `src/calendar.test.ts`, and the deleted TypeScript server's ledger tests). The files under
//! `tests/data/rules/` were made by running the TypeScript `windowAt`, `cost`, and `boundaries`
//! over seeded random inputs (a throwaway script, outside the repository), so the Rust rules are
//! checked against the very functions they replace.

mod alerts;
mod budget;
mod calendar;
mod history;
mod invitations;
mod prices;
mod prose;
mod retention;
mod slack;
mod spend;
mod splits;
mod windows;

use tidegate_domain::ids::MeterId;
use tidegate_domain::model::Price;
use tidegate_domain::num::{Microdollars, Timestamp, Units};

/// An hour, in milliseconds.
pub const HOUR: i64 = 3_600_000;

/// An ISO 8601 UTC time, such as `2026-10-01T03:00Z`, in epoch milliseconds, read by `jiff`
/// rather than by the code under test.
pub fn utc(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>()
        .unwrap_or_else(|error| panic!("{iso} is not an ISO 8601 time: {error}"))
        .as_millisecond()
}

/// The timestamp `ms` milliseconds after the epoch.
pub fn at(ms: i64) -> Timestamp {
    Timestamp::new(ms).unwrap()
}

/// The ISO 8601 UTC time `ms` names, for readable failures.
pub fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| ms.to_string(), |time| time.to_string())
}

/// A price of `meter`: `microdollars` for every `units`, from `starts_at` on.
pub fn price(meter: &str, starts_at: i64, microdollars: u64, units: u64) -> Price {
    Price {
        meter: MeterId::parse(meter).unwrap(),
        starts_at: at(starts_at),
        microdollars: Microdollars::new(microdollars).unwrap(),
        units: Units::new(units).unwrap(),
        tiers: None,
    }
}
