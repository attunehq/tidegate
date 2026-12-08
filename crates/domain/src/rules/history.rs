//! Paging through the change history.

use crate::model::{HISTORY_PAGE, HistoryEntry, HistoryPage};

/// How many changes the ledger reads for one page: one more than a page holds, so it can tell
/// whether an older page follows.
pub const HISTORY_ROWS: usize = HISTORY_PAGE + 1;

/// A page of the history from up to [`HISTORY_ROWS`] changes, newest first: the first
/// [`HISTORY_PAGE`] of them, and if there were more, `next` pages on from the last one kept.
pub fn history_page(mut rows: Vec<HistoryEntry>) -> HistoryPage {
    let more = rows.len() > HISTORY_PAGE;
    rows.truncate(HISTORY_PAGE);
    let next = if more {
        rows.last().map(|entry| entry.sequence)
    } else {
        None
    };
    HistoryPage {
        entries: rows,
        next,
    }
}
