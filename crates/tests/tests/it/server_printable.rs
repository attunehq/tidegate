//! What an operator's terminal shows of text people chose: a command's tables and errors, and the
//! log's lines.

use std::sync::{Arc, Mutex};

use tidegate_domain::ids::TenantId;
use tidegate_server::cli;
use tidegate_server::log::{Log, RawLog, fields};
use tidegate_server::printable::{printable, table_row};
use tidegate_server::retention::{PurgeTenantError, TenantPurge, purge_table};
use tidegate_store::clock::Clock;

/// A name holding what a terminal acts on: an escape sequence, in both its forms, a tab, a line
/// break, and marks that reorder or break the text after them.
const NAME: &str = "Bel\u{1b}[2K\u{9b}uga\t\r\n\u{202e}\u{2066}\u{200f}\u{2028}";
const SHOWN: &str = r"Bel\u{1b}[2K\u{9b}uga\t\r\n\u{202e}\u{2066}\u{200f}\u{2028}";

#[test]
fn text_prints_with_only_what_a_terminal_acts_on_escaped() {
    assert_eq!(printable(NAME), SHOWN);
    for shown in ["Beluga – Ünïcode 北極", "o'brien \"x\" \\ é e\u{301}", ""] {
        assert_eq!(printable(shown), shown);
    }
}

#[test]
fn no_value_adds_a_field_or_a_line_to_a_table() {
    assert_eq!(table_row(&["name", "a\tb\nc", "d"]), "name\ta\\tb\\nc\td\n");

    let table = purge_table(&[TenantPurge {
        tenant: TenantId::parse("org_a").unwrap(),
        outcome: Err(PurgeTenantError::Policy {
            source: NAME.into(),
        }),
    }]);
    assert_eq!(
        table.lines().nth(1),
        Some(format!("org_a\tERROR: the retention policy failed: {SHOWN}").as_str())
    );
    assert_eq!(table.lines().count(), 2);
}

#[test]
fn a_failed_command_keeps_its_messages_lines_and_escapes_the_rest() {
    let error: Box<dyn std::error::Error> = "2 variables are wrong\n- PORT\u{9b}\n- HOST".into();
    assert_eq!(
        cli::error_text(error.as_ref()),
        "ERROR: 2 variables are wrong\n- PORT\\u{9b}\n- HOST\n"
    );
}

#[derive(Clone, Default)]
struct Raw(Arc<Mutex<Vec<String>>>);

impl RawLog for Raw {
    fn write(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_owned());
    }
}

#[test]
fn a_log_line_escapes_what_a_terminal_acts_on_and_reads_back_the_same() {
    let raw = Raw::default();

    Log::new(raw.clone(), Clock::system()).warning(NAME, fields([("name", NAME.into())]));

    let lines = raw.0.lock().unwrap();
    assert!(lines[0].is_ascii(), "{:?}", lines[0]);
    assert!(!lines[0].contains(char::is_control), "{:?}", lines[0]);
    let line: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(line["message"], NAME);
    assert_eq!(line["name"], NAME);
}
