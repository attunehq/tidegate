//! Retention: how long an organization keeps its spend, and the purge of what it no longer keeps
//! (DESIGN.md, "Retention"). Each test makes spend in October and November on the reconciling
//! tests' books, then purges in mid-December, when a 30-day window's cutoff is held to 14 hours
//! before November 1: where the previous month starts in the time zone whose midnight comes
//! first, which is earlier than 30 days back.

use serde_json::json;
use tidegate_domain::errors::SettleError;
use tidegate_domain::model::{Keep, Purged, SpendReport};
use tidegate_domain::num::{KeepDays, Timestamp};
use tidegate_domain::rules::retention::cutoff;
use tidegate_store::retention::{self, Mode, Purge};

use crate::store_ledger_fixture::{DAY, HOUR, allowed, decode, october};
use crate::store_reconcile::Books;

/// November 1.
fn november() -> i64 {
    october() + 31 * DAY
}

/// The cutoff of a 30-day window in mid-December: 14 hours before November 1, so the last of
/// October's reservations, at 09:00 on the 31st, is still before it.
fn floor() -> i64 {
    november() - 14 * HOUR
}

/// December 15, at noon.
fn mid_december() -> i64 {
    november() + 30 * DAY + 14 * DAY + 12 * HOUR
}

fn days(days: u16) -> Keep {
    Keep::Days(KeepDays::new(days).unwrap())
}

fn at(at: i64) -> Timestamp {
    Timestamp::try_from(at).unwrap()
}

/// Books with a day-long budget on tokens, and a token reservation a day from October 1 through
/// November 10, each settled at 2: 31 in October and 10 in November. The clock ends at December
/// 15.
async fn books() -> Books {
    let books = Books::new().await;
    books.units("daily", "tokens").await;
    for day in 0..41 {
        books.org.clock.set(october() + day * DAY + 9 * HOUR);
        let id = format!("r{day}");
        books.reserve(&id, "tokens", 1).await;
        books.settle(&id, "tokens", 2).await;
    }
    books.org.clock.set(mid_december());
    books
}

async fn purge(books: &Books, keep: Keep, mode: Mode) -> Option<Purge> {
    let now = at(mid_december());
    retention::purge(
        books.pool(),
        &books.org.id,
        cutoff(keep, now),
        now,
        mode,
        &|| false,
    )
    .await
    .unwrap()
}

/// Records `count` denials of the organization's reservations, all `when`.
async fn deny(books: &Books, count: i64, when: i64) {
    sqlx::query(
        "INSERT INTO denials (tenant_id, denied_at) SELECT $1, $2 FROM generate_series(1, $3)",
    )
    .bind(books.org.id.as_str())
    .bind(when)
    .bind(count)
    .execute(books.pool())
    .await
    .unwrap();
}

/// When each of the organization's denials was recorded, in order.
async fn denials(books: &Books) -> Vec<i64> {
    sqlx::query_scalar("SELECT denied_at FROM denials WHERE tenant_id = $1 ORDER BY denied_at")
        .bind(books.org.id.as_str())
        .fetch_all(books.pool())
        .await
        .unwrap()
}

async fn reservations(books: &Books) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM reservations WHERE tenant_id = $1")
        .bind(books.org.id.as_str())
        .fetch_one(books.pool())
        .await
        .unwrap()
}

async fn spend_rows(books: &Books) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM spend WHERE tenant_id = $1")
        .bind(books.org.id.as_str())
        .fetch_one(books.pool())
        .await
        .unwrap()
}

/// Everything the organization spent from October 1 to now, as one period by meter.
async fn report(books: &Books) -> SpendReport {
    let query = decode(json!({
        "boundaries": [october(), mid_december()],
        "groupBy": [{ "_tag": "Meter" }],
    }));
    allowed(books.tenant().spend(&books.manager, &query).await)
}

#[tokio::test]
async fn keeping_forever_reads_and_deletes_nothing() {
    let books = books().await;
    assert_eq!(
        retention::keep_setting(books.pool(), &books.org.id)
            .await
            .unwrap(),
        Keep::Forever
    );
    assert_eq!(purge(&books, Keep::Forever, Mode::Delete).await, None);
    assert_eq!(purge(&books, Keep::Forever, Mode::DryRun).await, None);
    assert_eq!(reservations(&books).await, 41);
    assert_eq!(report(&books).await.kept_since, None);
}

#[tokio::test]
async fn a_dry_run_counts_what_the_purge_then_deletes() {
    let books = books().await;
    deny(&books, 2, october() + 4 * DAY).await;
    deny(&books, 1, november() + 4 * DAY).await;
    let counted = purge(&books, days(30), Mode::DryRun).await.unwrap();
    // Nothing moved: where the kept spend starts is still unset, and every reservation is there.
    assert_eq!(counted.kept_since, None);
    assert_eq!(reservations(&books).await, 41);
    let deleted = purge(&books, days(30), Mode::Delete).await.unwrap();
    assert_eq!(counted.cutoff, at(floor()));
    assert_eq!(deleted.cutoff, at(floor()));
    assert_eq!(deleted.kept_since, Some(at(floor())));
    // October's 31 reservations, each with its line and its charge, October's 31 days of the
    // daily budget's spend, and October's two denials.
    let october_went = Purged {
        reservations: 31,
        lines: 31,
        charges: 31,
        spend_rows: 31,
        denials: 2,
    };
    assert_eq!(counted.purged, october_went);
    assert_eq!(deleted.purged, october_went);
    assert_eq!(reservations(&books).await, 10);
    assert_eq!(denials(&books).await, [november() + 4 * DAY]);
    assert_eq!(spend_rows(&books).await, 10);
    books.assert_books_agree().await;
    // A second run finds nothing left.
    let again = purge(&books, days(30), Mode::Delete).await.unwrap();
    assert_eq!(again.purged, Purged::default());
}

#[tokio::test]
async fn a_report_counts_nothing_before_the_kept_spend_starts() {
    let books = books().await;
    let before = report(&books).await;
    assert_eq!(before.rows[0].quantity, 82);
    purge(&books, days(30), Mode::Delete).await.unwrap();
    let after = report(&books).await;
    assert_eq!(after.kept_since, Some(at(floor())));
    assert_eq!(after.rows[0].quantity, 20);
    // The organization's own read says the same.
    let retention = allowed(books.tenant().retention(&books.manager).await);
    assert_eq!(retention.kept_since, Some(at(floor())));
}

#[tokio::test]
async fn a_budgets_current_window_keeps_every_reservation_it_counts() {
    let books = books().await;
    // A year-long budget from October 1, defined now: its current window holds every reservation,
    // which its definition's pass charges to it.
    let yearly = decode(json!({
        "id": "yearly",
        "meters": ["tokens"],
        "unit": "units",
        "limit": 1_000_000_000,
        "labels": {},
        "splitBy": [],
        "window": { "length": { "_tag": "Months", "count": 12 }, "anchor": october() },
    }));
    allowed(books.tenant().define_budget(&books.manager, &yearly).await).unwrap();
    assert_eq!(books.spent("yearly").await, 82);
    let deleted = purge(&books, days(30), Mode::Delete).await.unwrap();
    assert_eq!(deleted.purged, Purged::default());
    assert_eq!(reservations(&books).await, 41);
    assert_eq!(books.spent("yearly").await, 82);
    // Reports still start where the kept spend does, though the reservations are there.
    assert_eq!(report(&books).await.rows[0].quantity, 20);
    books.assert_books_agree().await;
}

#[tokio::test]
async fn settling_a_purged_reservation_finds_none() {
    let books = books().await;
    purge(&books, days(30), Mode::Delete).await.unwrap();
    let request = decode(json!({ "id": "r0", "quantities": { "tokens": 3 } }));
    let settled = allowed(books.tenant().settle(&books.manager, &request).await);
    assert!(matches!(settled, Err(SettleError::ReservationNotFound(_))));
}

#[tokio::test]
async fn the_kept_spend_never_moves_back() {
    let books = books().await;
    purge(&books, days(30), Mode::Delete).await.unwrap();
    // A longer window brings nothing back, and leaves where the kept spend starts.
    let longer = purge(&books, days(365), Mode::Delete).await.unwrap();
    assert_eq!(longer.cutoff, at(mid_december() - 365 * DAY));
    assert_eq!(longer.kept_since, Some(at(floor())));
    assert_eq!(longer.purged, Purged::default());
}

#[tokio::test]
async fn a_new_budget_counts_only_from_where_the_kept_spend_starts() {
    let books = books().await;
    // A budget's window can reach back past where the kept spend starts; set it there by hand,
    // with nothing purged, so the lines before it are still there to be passed over.
    sqlx::query("INSERT INTO retention (tenant_id, kept_since) VALUES ($1, $2)")
        .bind(books.org.id.as_str())
        .bind(november())
        .execute(books.pool())
        .await
        .unwrap();
    let yearly = decode(json!({
        "id": "yearly",
        "meters": ["tokens"],
        "unit": "units",
        "limit": 1_000_000_000,
        "labels": {},
        "splitBy": [],
        "window": { "length": { "_tag": "Months", "count": 12 }, "anchor": october() },
    }));
    // Its definition's pass charges November's 10 reservations, at 2 each, and none of October's.
    allowed(books.tenant().define_budget(&books.manager, &yearly).await).unwrap();
    assert_eq!(books.spent("yearly").await, 20);
    books.assert_books_agree().await;
}

#[tokio::test]
async fn the_setting_is_forever_until_set_and_only_for_an_organization() {
    let books = books().await;
    let now = at(mid_december());
    assert!(
        retention::set_keep(books.pool(), &books.org.id, days(30), now)
            .await
            .unwrap()
    );
    assert_eq!(
        retention::keep_setting(books.pool(), &books.org.id)
            .await
            .unwrap(),
        days(30)
    );
    assert!(
        retention::set_keep(books.pool(), &books.org.id, Keep::Forever, now)
            .await
            .unwrap()
    );
    assert_eq!(
        retention::keep_setting(books.pool(), &books.org.id)
            .await
            .unwrap(),
        Keep::Forever
    );
    let nobody = decode(json!("org_nobody"));
    assert!(
        !retention::set_keep(books.pool(), &nobody, days(30), now)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_purge_deletes_batch_after_batch_until_none_is_left() {
    let books = books().await;
    // More reservations, and denials, than two batches hold, all in October, charging no budget.
    books
        .uncharged_lines("bulk", 2_500, october() + 12 * HOUR)
        .await;
    deny(&books, 2_500, october() + 12 * HOUR).await;
    let deleted = purge(&books, days(30), Mode::Delete).await.unwrap();
    const { assert!(retention::PURGE_BATCH < 2_500) };
    assert_eq!(deleted.purged.reservations, 2_531);
    assert_eq!(deleted.purged.lines, 2_531);
    assert_eq!(deleted.purged.denials, 2_500);
    assert_eq!(reservations(&books).await, 10);
    assert_eq!(denials(&books).await, Vec::<i64>::new());
    books.assert_books_agree().await;
}

#[tokio::test]
async fn two_purges_at_once_delete_everything_between_them() {
    let books = books().await;
    books
        .uncharged_lines("bulk", 2_500, october() + 12 * HOUR)
        .await;
    deny(&books, 2_500, october() + 12 * HOUR).await;
    let (first, second) = tokio::join!(
        purge(&books, days(30), Mode::Delete),
        purge(&books, days(30), Mode::Delete),
    );
    let (first, second) = (first.unwrap().purged, second.unwrap().purged);
    assert_eq!(first.reservations + second.reservations, 2_531);
    assert_eq!(first.spend_rows + second.spend_rows, 31);
    assert_eq!(first.denials + second.denials, 2_500);
    assert_eq!(reservations(&books).await, 10);
    assert_eq!(denials(&books).await, Vec::<i64>::new());
    books.assert_books_agree().await;
}
