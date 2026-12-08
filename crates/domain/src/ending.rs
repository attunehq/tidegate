//! What ending leaves behind: the values a purged organization and an erased person keep in place
//! of their own, which the schema and its value rules still accept, so every row that names them
//! still reads.
//!
//! An organization's purge keeps its row, renamed, as a tombstone other rows may still reference.
//! A person's erasure keeps their row, since the history names them by id, with a name, an email,
//! and a provider subject that are theirs alone and identify no one: the email is on a domain
//! that can't receive mail (`.invalid`, RFC 2606), and the subject is one no provider issues, so
//! no sign-in finds the row or links to it by email again.

use crate::credentials::sha256_hex;
use crate::ids::{Email, PersonId};

/// A purged organization's name, which keeps the organization name's rule. It is only a name:
/// a live organization may be called this too, so what marks one purged is when its purge began
/// (`tenants.purged_at`), never this.
pub const PURGED_ORGANIZATION_NAME: &str = "Deleted organization";

/// An erased person's name.
pub const ERASED_NAME: &str = "Deleted person";

/// An erased person's email: `deleted-`, the SHA-256 of their id in lowercase hex, then
/// `@deleted.invalid`. Lowercase whatever the id's case, as every stored email is; unique, as the
/// id is; and 88 characters, within the email's 254.
pub fn erased_email(person: &PersonId) -> Email {
    Email::parse(&format!(
        "deleted-{}@deleted.invalid",
        sha256_hex(person.as_str())
    ))
    .unwrap_or_else(|_| unreachable!("an erased person's email keeps the email's rule"))
}

/// What an erased person's provider subject starts with, before their id: no provider issues
/// such a subject. A statement that finds a person whose id it doesn't know yet checks for
/// `ERASED_SUBJECT_PREFIX || id`.
pub const ERASED_SUBJECT_PREFIX: &str = "deleted:";

/// An erased person's provider subject in `people.google_subject`: [`ERASED_SUBJECT_PREFIX`] and
/// their id.
pub fn erased_subject(person: &PersonId) -> String {
    format!("{ERASED_SUBJECT_PREFIX}{}", person.as_str())
}
