//! What every value rule shares: the error a broken rule gives, and the serde plumbing that runs
//! each rule as a value is decoded, so a request can't hold a value that broke one.

use std::fmt;

use serde::de::{self, Deserializer, Visitor};

/// A value that broke one of the model's value rules, with a sentence saying which and how.
///
/// The message names the value (shortened if long) and the rule, such as
/// `"bad id" is not an app id: use 1 to 128 letters, digits, '.', '_', ':' or '-'`, so a caller can
/// fix their request from it alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidValue {
    message: String,
}

impl InvalidValue {
    /// A broken rule, described by `message`: one plain sentence, lower case, no full stop.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The sentence saying which rule the value broke.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for InvalidValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InvalidValue {}

/// The most characters of a refused value an error message repeats.
const QUOTED_CHARS: usize = 64;

/// A value as an error message repeats it: quoted and escaped, and cut short past 64 characters,
/// so a 4096-character value doesn't fill the message.
pub(crate) fn quote(value: &str) -> String {
    match value.char_indices().nth(QUOTED_CHARS) {
        None => format!("{value:?}"),
        Some((end, _)) => format!("{:?}…", &value[..end]),
    }
}

/// Whether a character is whitespace as JavaScript's `\s` defines it, which the model's patterns
/// were written with. It differs from Rust's `char::is_whitespace` on U+0085 (not JS whitespace)
/// and U+FEFF (JS whitespace), so it is spelled out.
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// A string's length as the model's rules count it: in Unicode scalar values.
pub(crate) fn length(value: &str) -> usize {
    value.chars().count()
}

/// Decodes a string through `parse`, so a value that breaks its rule fails decoding with the
/// rule's message.
pub(crate) fn deserialize_parsed<'de, D, T>(
    deserializer: D,
    expecting: &'static str,
    parse: fn(&str) -> Result<T, InvalidValue>,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
{
    struct Parsed<T> {
        expecting: &'static str,
        parse: fn(&str) -> Result<T, InvalidValue>,
    }

    impl<T> Visitor<'_> for Parsed<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.expecting)
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<T, E> {
            (self.parse)(value).map_err(E::custom)
        }
    }

    deserializer.deserialize_str(Parsed { expecting, parse })
}

/// Decodes a JSON integer within `min..=max`. Integers are JSON integers: `1.0` and `1e3` are
/// refused, as is any number past the bounds (every bound is within 2^53 − 1, since the web app
/// reads these numbers as JavaScript numbers).
pub(crate) fn deserialize_integer<'de, D>(
    deserializer: D,
    min: i64,
    max: i64,
) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_i64(Integer { min, max })
}

/// The message for an integer outside its bounds.
pub(crate) fn out_of_range(value: impl fmt::Display, min: i64, max: i64) -> InvalidValue {
    InvalidValue::new(format!("{value} is not a whole number from {min} to {max}"))
}

struct Integer {
    min: i64,
    max: i64,
}

impl Integer {
    fn check<E: de::Error>(&self, value: i128) -> Result<i64, E> {
        match i64::try_from(value) {
            Ok(value) if (self.min..=self.max).contains(&value) => Ok(value),
            Ok(_) | Err(_) => Err(E::custom(out_of_range(value, self.min, self.max))),
        }
    }
}

impl Visitor<'_> for Integer {
    type Value = i64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a whole number from {} to {}", self.min, self.max)
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<i64, E> {
        self.check(i128::from(value))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<i64, E> {
        self.check(i128::from(value))
    }

    fn visit_i128<E: de::Error>(self, value: i128) -> Result<i64, E> {
        self.check(value)
    }

    fn visit_u128<E: de::Error>(self, value: u128) -> Result<i64, E> {
        match i128::try_from(value) {
            Ok(value) => self.check(value),
            Err(_) => Err(E::custom(out_of_range(value, self.min, self.max))),
        }
    }

    /// A number with a fraction or an exponent, or an integer too large for `u64`, which
    /// `serde_json` reads as a float.
    fn visit_f64<E: de::Error>(self, value: f64) -> Result<i64, E> {
        Err(E::custom(format_args!(
            "{value:?} is not a whole number from {} to {}",
            self.min, self.max
        )))
    }
}
