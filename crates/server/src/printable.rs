//! Text for a terminal: what an operator's command prints and the log's lines, with every
//! character that a terminal acts on rather than shows escaped. Names and emails come from
//! people, so one could otherwise move the cursor, change colors, start another line or field, or
//! reorder the text around it.

use std::fmt::Write as _;

/// Whether a terminal acts on `c` rather than showing it: a control character (tab, line break,
/// and escape among them), a line or paragraph separator, or a mark that sets the direction of
/// the text after it.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}')
        || ('\u{2028}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// `text` with its hidden characters escaped as Rust writes them (`\t`, `\u{1b}`), so it prints
/// on one line, as one field of a tab-separated one.
pub fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden(c) {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

/// `text`, which may be several lines, with the hidden characters in each escaped.
pub fn printable_lines(text: &str) -> String {
    text.split('\n')
        .map(printable)
        .collect::<Vec<_>>()
        .join("\n")
}

/// One line of a table a command prints: `values`, each [`printable`], apart by tabs, and a line
/// break. Every table is made of these, so no value can add a field or a line to one.
pub fn table_row(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| printable(value))
        .collect::<Vec<_>>()
        .join("\t")
        + "\n"
}

/// `json`, one encoded JSON value, with its hidden characters written as JSON escapes
/// (`\u009b`), which decode to the same value. The encoder escapes only those below U+0020, and
/// outside a string there are none.
pub fn printable_json(json: String) -> String {
    if !json.contains(is_hidden) {
        return json;
    }
    let mut shown = String::with_capacity(json.len() + 16);
    for c in json.chars() {
        if is_hidden(c) {
            // Each hidden character is one UTF-16 unit. Writing to a string never fails.
            match write!(shown, "\\u{:04x}", u32::from(c)) {
                Ok(()) | Err(_) => {}
            }
        } else {
            shown.push(c);
        }
    }
    shown
}
