//! Amounts, splits, and moments as a sentence reads them: in the messages a service logs and the
//! mail a person reads. None rounds: an amount reads as finely as it needs, and a moment as finely
//! as it falls, to the second.

use crate::maps::Split;
use crate::rules::civil::Moment;

/// The months as a date names them, January first.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Digits grouped in threes with commas, as `1,234,567`.
pub fn grouped(value: u128) -> String {
    let digits = value.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Micro-dollars in dollars: to the cent, or as finely as a smaller amount needs, as `$1,234.50`
/// or `$0.0015`. The web app's `dollars` says the same, so a log and a page agree. A positive
/// amount never reads as `$0.00`.
pub fn dollars(microdollars: u64) -> String {
    let fraction = format!("{:06}", microdollars % 1_000_000);
    // Six places, less the trailing zeros past the cents.
    let places = fraction.trim_end_matches('0').len().max(2);
    format!(
        "${}.{}",
        grouped(u128::from(microdollars / 1_000_000)),
        fraction.get(..places).unwrap_or(&fraction)
    )
}

/// A split's values, as `team=search, region=us`, as a person reads them in mail.
pub fn split(split: &Split) -> String {
    split
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A split's values for a log, where each must read as one: a value plain enough to stand alone
/// as it is, and any other quoted, with its escapes, so `member="ada, region=west"` can't read as
/// two values, and a line break can't break the line.
pub fn split_quoted(split: &Split) -> String {
    split
        .iter()
        .map(|(key, value)| format!("{key}={}", quoted(value.as_str())))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A value as a log's sentence names it, where it must read as one: as it is, if it is plain
/// enough to stand alone, as an id is (`daily`), or else quoted, with its escapes, as a name with
/// spaces is (`"OpenAI – monthly"`).
pub fn quoted(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-:@/+".contains(c));
    if plain {
        value.to_owned()
    } else {
        format!("{value:?}")
    }
}

/// A moment in UTC, as finely as it falls: to the minute, as `Dec 5, 2026, 00:00 UTC`; to the
/// second, `09:30:15 UTC`; or to the millisecond, `09:30:15.900 UTC`; so it never reads as
/// earlier than it is.
pub fn date_time(at: i64) -> String {
    let moment = Moment::of(at);
    let date = moment.date;
    let month = usize::try_from(date.month - 1)
        .ok()
        .and_then(|index| MONTHS.get(index))
        .copied()
        .unwrap_or("?");
    let millis = moment.time % 1000;
    let seconds = moment.time / 1000;
    let clock = if millis != 0 {
        format!(
            "{:02}:{:02}:{:02}.{millis:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else if seconds % 60 == 0 {
        format!("{:02}:{:02}", seconds / 3600, seconds / 60 % 60)
    } else {
        format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    };
    format!("{month} {}, {}, {clock} UTC", date.day, date.year)
}
