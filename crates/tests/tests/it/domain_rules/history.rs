//! A page of the change history from the rows the ledger reads.

use tidegate_domain::ids::BudgetId;
use tidegate_domain::model::{Actor, BudgetUnit, Change, HISTORY_PAGE, HistoryEntry};
use tidegate_domain::num::Quantity;
use tidegate_domain::rules::history::{HISTORY_ROWS, history_page};

use super::at;

/// `count` changes, newest first, with sequences counting down from 1000.
fn rows(count: i64) -> Vec<HistoryEntry> {
    (0..count)
        .map(|index| HistoryEntry {
            sequence: 1000 - index,
            at: at(1000 - index),
            actor: Actor::person("user_ada"),
            change: Change::LimitChanged {
                budget: BudgetId::parse("daily").unwrap(),
                before: Quantity::new(1).unwrap(),
                after: Quantity::new(2).unwrap(),
                unit: BudgetUnit::Units,
            },
        })
        .collect()
}

#[test]
fn a_page_holds_a_hundred_changes_and_pages_on_from_the_last_when_more_follow() {
    assert_eq!(HISTORY_ROWS, HISTORY_PAGE + 1);
    let page = history_page(rows(101));
    assert_eq!(page.entries.len(), 100);
    assert_eq!(page.entries.first().map(|entry| entry.sequence), Some(1000));
    assert_eq!(page.next, Some(901));
    assert_eq!(page.entries.last().map(|entry| entry.sequence), Some(901));
}

#[test]
fn the_last_page_has_no_next() {
    let full = history_page(rows(100));
    assert_eq!(full.entries.len(), 100);
    assert_eq!(full.next, None);
    let empty = history_page(Vec::new());
    assert_eq!(empty.entries, []);
    assert_eq!(empty.next, None);
}
