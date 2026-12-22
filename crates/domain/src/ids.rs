//! Identifiers and other checked strings. Each is a newtype with a private field, made only by
//! `parse`, which checks the rule from `src/model.ts`; decoding goes through `parse`, so a value
//! that breaks its rule fails to decode with a message naming the rule. Lengths count characters
//! (Unicode scalar values).

use std::borrow::Borrow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};
use utoipa::{PartialSchema, ToSchema};

use crate::value::{InvalidValue, deserialize_parsed, is_js_whitespace, length, quote};

/// Defines a checked string: a newtype over `String`, made by `parse` with `$check`, with its
/// `OpenAPI` schema from `$schema`.
macro_rules! checked_string {
    (
        $(#[$meta:meta])*
        $name:ident, expecting: $expecting:expr, check: $check:expr, schema: $schema:expr
    ) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// The value, if it keeps the rule; else the rule it breaks.
            pub fn parse(value: &str) -> Result<Self, InvalidValue> {
                let check: fn(&str) -> Result<(), InvalidValue> = $check;
                check(value)?;
                Ok(Self(value.to_owned()))
            }

            /// The value.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The value, owned.
            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&self.0, f)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                deserialize_parsed(deserializer, $expecting, Self::parse)
            }
        }

        impl PartialSchema for $name {
            fn schema() -> RefOr<Schema> {
                let schema: ObjectBuilder = $schema;
                schema.schema_type(Type::String).into()
            }
        }

        impl ToSchema for $name {}
    };
}

/// The characters a key may hold: letters, digits, `.`, `_`, `:`, and `-`.
const KEY_PATTERN: &str = "^[A-Za-z0-9._:-]+$";

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-')
}

/// The rule for a caller-chosen key (`Key(max)` in `src/model.ts`): 1 to `max` characters, each
/// a letter, digit, `.`, `_`, `:`, or `-`.
fn check_key(value: &str, max: usize, noun: &str) -> Result<(), InvalidValue> {
    if (1..=max).contains(&length(value)) && value.chars().all(is_key_char) {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not {noun}: use 1 to {max} letters, digits, '.', '_', ':' or '-'",
            quote(value)
        )))
    }
}

fn key_schema(max: usize) -> ObjectBuilder {
    ObjectBuilder::new()
        .pattern(Some(KEY_PATTERN))
        .min_length(Some(1))
        .max_length(Some(max))
}

/// The rule for an id with a prefix (`org_`, `user_`): the prefix, then one or more letters or
/// digits, at most 64 characters in all.
fn check_prefixed(value: &str, prefix: &str, noun: &str) -> Result<(), InvalidValue> {
    let valid = value
        .strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()))
        && length(value) <= 64;
    if valid {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not {noun}: use {prefix} and then letters and digits, at most 64 characters",
            quote(value)
        )))
    }
}

/// The rule for text bounded only by its length, `min..=max` characters.
fn check_length(value: &str, min: usize, max: usize, noun: &str) -> Result<(), InvalidValue> {
    if (min..=max).contains(&length(value)) {
        Ok(())
    } else if min == 0 {
        Err(InvalidValue::new(format!(
            "{} is not {noun}: use at most {max} characters",
            quote(value)
        )))
    } else {
        Err(InvalidValue::new(format!(
            "{} is not {noun}: use {min} to {max} characters",
            quote(value)
        )))
    }
}

fn length_schema(min: usize, max: usize) -> ObjectBuilder {
    ObjectBuilder::new()
        .min_length(Some(min))
        .max_length(Some(max))
}

/// Defines an id that is a caller-chosen key of at most `$max` characters.
macro_rules! key_id {
    ($(#[$meta:meta])* $name:ident, $max:literal, $noun:literal) => {
        checked_string! {
            $(#[$meta])*
            $name,
            expecting: concat!(
                $noun, ": 1 to ", stringify!($max),
                " letters, digits, '.', '_', ':' or '-'"
            ),
            check: |value| check_key(value, $max, $noun),
            schema: key_schema($max)
        }

        impl $name {
            /// The most characters it may hold.
            pub const MAX_LENGTH: usize = $max;
        }
    };
}

key_id! {
    /// A budget's id: what every path, refusal, alert, and history entry names it by, fixed for
    /// its life. Tidegate chooses one (`bgt_` and 10 lowercase letters and digits) for a budget
    /// defined by its name alone; a caller may choose its own instead, as callers did before
    /// budgets had names.
    BudgetId, 128, "a budget id"
}

impl BudgetId {
    /// A new id Tidegate chooses for a budget: `bgt_` and 10 random lowercase letters and digits.
    pub fn generate(rng: &mut impl rand::CryptoRng) -> Self {
        const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
        let mut bytes = [0u8; 8];
        rng.fill_bytes(&mut bytes);
        // 64 random bits, read as 10 base-36 digits: 36^10 is about 2^51.7, so the remainder
        // leaves each id about as likely as any other.
        let mut rest = u64::from_le_bytes(bytes);
        let mut random = String::with_capacity(14);
        random.push_str("bgt_");
        for _ in 0..10 {
            random.push(char::from(ALPHABET[(rest % 36) as usize]));
            rest /= 36;
        }
        Self(random)
    }
}

/// The rule for a budget's name: 1 to 128 characters, on one line, neither starting nor ending
/// with whitespace.
fn check_budget_name(value: &str) -> Result<(), InvalidValue> {
    let trimmed = value
        .chars()
        .next()
        .zip(value.chars().next_back())
        .is_some_and(|(first, last)| !is_js_whitespace(first) && !is_js_whitespace(last));
    if trimmed && length(value) <= BudgetName::MAX_LENGTH && !value.chars().any(is_line_break) {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not a budget name: use 1 to {} characters, on one line, with no space at \
             either end",
            quote(value),
            BudgetName::MAX_LENGTH
        )))
    }
}

checked_string! {
    /// A budget's name, as people see it, such as `OpenAI – monthly`: 1 to 128 characters, on
    /// one line, with no whitespace at either end. No two budgets in effect (not archived) share
    /// one, ignoring case ([`BudgetName::key`]). Unlike its id, it can change.
    BudgetName,
    expecting: "a budget name: 1 to 128 characters, on one line, with no space at either end",
    check: check_budget_name,
    schema: length_schema(1, BudgetName::MAX_LENGTH)
        .pattern(Some(r"^\S(?:[^\n\r  ]*\S)?$"))
}

impl BudgetName {
    /// The most characters it may hold: as many as an id, so every id is a name.
    pub const MAX_LENGTH: usize = 128;

    /// The name of a budget named by its id, as every budget was before budgets had names. An
    /// id is always a name: it is at most as long, and has no whitespace.
    pub fn of_id(id: &BudgetId) -> Self {
        Self(id.as_str().to_owned())
    }

    /// What two names must not share for both budgets to be in effect: the name in lower case.
    /// For an id, which is ASCII, it is what Postgres's `lower` makes of it, which the schema's
    /// migration filled in for every budget then.
    pub fn key(&self) -> String {
        self.0.to_lowercase()
    }
}

key_id! {
    /// A meter's id, chosen by whoever defines it, such as `openai.gpt-5.input`.
    MeterId, 128, "a meter id"
}

key_id! {
    /// An app's id: a service or product whose spend is counted apart.
    AppId, 128, "an app id"
}

key_id! {
    /// An API key's id. Tidegate chooses it when the key is created (a lowercase UUID).
    KeyId, 128, "a key id"
}

key_id! {
    /// A reservation's id, chosen by the caller, so a retried reserve finds the reservation it
    /// already made.
    ReservationId, 128, "a reservation id"
}

key_id! {
    /// Where a service runs, such as `production`, `staging`, or `development`. A key spends in
    /// one, fixed when it is created. An environment is only its name.
    EnvironmentId, 64, "an environment"
}

key_id! {
    /// A label's key, such as `member` or `job`, on a reservation, a budget, or a spend filter.
    LabelKey, 64, "a label key"
}

impl EnvironmentId {
    /// The environment of a key created without one, and of every person: `production`.
    pub fn production() -> Self {
        Self("production".to_owned())
    }
}

checked_string! {
    /// An organization's id; each organization is one tenant: `org_` and then letters and
    /// digits, at most 64 characters. Those made before Tidegate kept its own were Clerk's, and
    /// kept their ids, which have the same form.
    TenantId,
    expecting: "an organization id: org_ and then letters and digits",
    check: |value| check_prefixed(value, "org_", "an organization id"),
    schema: ObjectBuilder::new().pattern(Some("^org_[A-Za-z0-9]+$")).max_length(Some(64))
}

checked_string! {
    /// A person's id: `user_` and then letters and digits, at most 64 characters. Those who
    /// signed in before Tidegate kept its own people kept their Clerk user ids, which have the
    /// same form.
    PersonId,
    expecting: "a person id: user_ and then letters and digits",
    check: |value| check_prefixed(value, "user_", "a person id"),
    schema: ObjectBuilder::new().pattern(Some("^user_[A-Za-z0-9]+$")).max_length(Some(64))
}

checked_string! {
    /// An agent's grant's id: `grant_` and then letters and digits, at most 64 characters.
    /// Tidegate chooses it when a person lets an agent in.
    GrantId,
    expecting: "a grant id: grant_ and then letters and digits",
    check: |value| check_prefixed(value, "grant_", "a grant id"),
    schema: ObjectBuilder::new().pattern(Some("^grant_[A-Za-z0-9]+$")).max_length(Some(64))
}

/// The form of an email address as a pattern, which `check_email` keeps and `src/model.ts`
/// repeats: a dot-atom, `@`, and a domain of letter-digit-hyphen labels with at least one dot. The
/// schema says the most characters before the `@` in words: a pattern takes a lookahead for it,
/// which the regular expressions of Go and others that read the schema lack.
const EMAIL_PATTERN: &str = concat!(
    r"^[a-z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[a-z0-9!#$%&'*+/=?^_`{|}~-]+)*",
    r"@(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$"
);

/// The most characters an email address may hold, as SMTP bounds a path (RFC 5321).
const MAX_EMAIL_LENGTH: usize = 254;

/// The most characters an email address may hold before its `@`, as SMTP bounds a local part (RFC
/// 5321): mail servers and the mailer refuse a longer one.
const MAX_LOCAL_LENGTH: usize = 64;

/// Whether `c` may appear in the local part of an email address between its dots: RFC 5322's
/// `atext`, without its capitals.
fn is_atom_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || "!#$%&'*+/=?^_`{|}~-".contains(c)
}

/// Whether `label` is one label of a host name: 1 to 63 lower-case letters, digits, and hyphens,
/// with no hyphen at either end.
fn is_host_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn check_email(value: &str) -> Result<(), InvalidValue> {
    let valid = value.split_once('@').is_some_and(|(local, domain)| {
        local
            .split('.')
            .all(|atom| !atom.is_empty() && atom.chars().all(is_atom_char))
            && length(local) <= MAX_LOCAL_LENGTH
            && domain.contains('.')
            && domain.split('.').all(is_host_label)
    }) && length(value) <= MAX_EMAIL_LENGTH;
    if valid {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not an email address: use one in lower case, such as ada@example.com, with no \
             name or brackets around it, at most {MAX_EMAIL_LENGTH} characters, and at most \
             {MAX_LOCAL_LENGTH} before the @",
            quote(value)
        )))
    }
}

checked_string! {
    /// An email address, in lower case, as people are added by and Google names them: the plain
    /// ASCII address alone, with no name, brackets, quotes, or comments, so what is stored,
    /// shown, and mailed is one and the same. Only its form is checked: Google says whether a
    /// person holds it, when they sign in.
    ///
    /// It is the rule for an address someone gives now. One already on file, which may be older
    /// than the rule, is read as a string, so it can't keep the rows around it from being read,
    /// and is parsed only to mail it.
    Email,
    expecting: "an email address in lower case",
    check: check_email,
    schema: ObjectBuilder::new()
        .description(Some(format!(
            "An email address in lower case, such as ada@example.com, with at most \
             {MAX_LOCAL_LENGTH} characters before the @."
        )))
        .pattern(Some(EMAIL_PATTERN))
        .max_length(Some(MAX_EMAIL_LENGTH))
}

impl Email {
    /// The mailbox the address delivers to, as far as Tidegate can tell, for counting what one
    /// mailbox is sent under all its names: the address without a tag (`ada+x@` is `ada@`), and,
    /// at Gmail, without its dots and under one domain (`a.da@googlemail.com` is
    /// `ada@gmail.com`). Never an address to mail or to find a person by: it need not be an
    /// address at all, and at a host with other rules it may be another person's.
    pub fn mailbox(&self) -> String {
        // The rule every address keeps gives it one `@`.
        let (local, domain) = self.0.split_once('@').unwrap_or((&self.0, ""));
        let untagged = local.split_once('+').map_or(local, |(name, _)| name);
        match domain {
            "gmail.com" | "googlemail.com" => format!("{}@gmail.com", untagged.replace('.', "")),
            _ => format!("{untagged}@{domain}"),
        }
    }
}

fn check_github_login(value: &str) -> Result<(), InvalidValue> {
    if crate::github::is_login(value) && !value.chars().any(|c| c.is_ascii_uppercase()) {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not a GitHub login: use its 1 to 39 letters, digits, and hyphens, in lower case",
            quote(value)
        )))
    }
}

checked_string! {
    /// A GitHub login, in lower case, as an admin names the account of a person to add. Only its
    /// form is checked: GitHub says whose account it is, and Tidegate keeps the account by its
    /// id, which no rename changes, never by its login.
    GitHubLogin,
    expecting: "a GitHub login in lower case",
    check: check_github_login,
    schema: ObjectBuilder::new().pattern(Some("^[a-z0-9-]{1,39}$"))
}

fn check_organization_name(value: &str) -> Result<(), InvalidValue> {
    if (1..=100).contains(&length(value)) && value.chars().any(|c| !is_js_whitespace(c)) {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not an organization name: use 1 to 100 characters, not all spaces",
            quote(value)
        )))
    }
}

checked_string! {
    /// An organization's name, as people see it: 1 to 100 characters, not all whitespace.
    OrganizationName,
    expecting: "an organization name",
    check: check_organization_name,
    schema: ObjectBuilder::new().pattern(Some(r"\S")).min_length(Some(1)).max_length(Some(100))
}

checked_string! {
    /// A label's value on a reservation or in a spend filter: 1 to 256 characters of any kind.
    LabelValue,
    expecting: "a label value: 1 to 256 characters",
    check: |value| check_length(value, 1, 256, "a label value"),
    schema: length_schema(1, 256)
}

checked_string! {
    /// A GitHub Actions runner's label, as a job's `runs-on` names it, such as `ubuntu-latest` or
    /// a larger runner's own name: 1 to 128 characters, with no whitespace.
    RunnerLabel,
    expecting: "a runner label: 1 to 128 characters, with no spaces",
    check: check_runner_label,
    schema: length_schema(1, 128).pattern(Some(r"^\S+$"))
}

fn check_runner_label(value: &str) -> Result<(), InvalidValue> {
    if (1..=128).contains(&length(value)) && !value.chars().any(is_js_whitespace) {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not a runner label: use 1 to 128 characters, with no spaces",
            quote(value)
        )))
    }
}

checked_string! {
    /// The vendor that charges for a meter, such as `openai`: 1 to 64 characters.
    Vendor,
    expecting: "a vendor: 1 to 64 characters",
    check: |value| check_length(value, 1, 64, "a vendor"),
    schema: length_schema(1, 64)
}

checked_string! {
    /// The vendor's own name for what a meter counts, used to match the vendor's usage reports:
    /// 1 to 128 characters.
    VendorMeter,
    expecting: "a vendor's meter name: 1 to 128 characters",
    check: |value| check_length(value, 1, 128, "a vendor's meter name"),
    schema: length_schema(1, 128)
}

checked_string! {
    /// Who holds an API key, such as the service that sends it: 1 to 64 characters.
    KeyName,
    expecting: "a key name: 1 to 64 characters",
    check: |value| check_length(value, 1, 64, "a key name"),
    schema: length_schema(1, 64)
}

/// The rule for one of Slack's ids: 1 to 32 capital letters and digits, as Slack writes them
/// (`T0123ABCD` a workspace, `C0123ABCD` a channel).
fn check_slack_id(value: &str, noun: &str) -> Result<(), InvalidValue> {
    if (1..=32).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not {noun}: use 1 to 32 capital letters and digits",
            quote(value)
        )))
    }
}

fn slack_id_schema() -> ObjectBuilder {
    ObjectBuilder::new()
        .pattern(Some("^[A-Z0-9]+$"))
        .min_length(Some(1))
        .max_length(Some(32))
}

checked_string! {
    /// A Slack workspace's id, as Slack names it, such as `T0123ABCD`.
    SlackWorkspaceId,
    expecting: "a Slack workspace id: 1 to 32 capital letters and digits",
    check: |value| check_slack_id(value, "a Slack workspace id"),
    schema: slack_id_schema()
}

checked_string! {
    /// A Slack channel's id, as Slack names it, such as `C0123ABCD`: fixed for the channel's
    /// life, though its name may change.
    SlackChannelId,
    expecting: "a Slack channel id: 1 to 32 capital letters and digits",
    check: |value| check_slack_id(value, "a Slack channel id"),
    schema: slack_id_schema()
}

key_id! {
    /// What a deployment calls a kind of thing it records in a tenant's history: an entry of its
    /// own, such as `access.granted`, or what a person acted through, such as `staff`.
    Kind, 64, "a kind"
}

/// Whether a character ends a line: a line feed, a carriage return, or Unicode's line or
/// paragraph separator.
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// The rule for one line of text, 1 to `max` characters, with no line break.
fn check_line(value: &str, max: usize, noun: &str) -> Result<(), InvalidValue> {
    if (1..=max).contains(&length(value)) && !value.chars().any(is_line_break) {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not {noun}: use 1 to {max} characters, on one line",
            quote(value)
        )))
    }
}

fn line_schema(max: usize) -> ObjectBuilder {
    length_schema(1, max).pattern(Some("^[^\\n\\r\\u2028\\u2029]+$"))
}

checked_string! {
    /// What the history shows for who acted, recorded with the change: for a person, in place of
    /// looking them up among the organization's members, such as `Sam Lee (Example staff)`, as
    /// they were named then; for the deployment acting itself, what it calls itself, such as
    /// `Maintenance job`. 1 to 200 characters, on one line.
    ActorLabel,
    expecting: "an actor's label: 1 to 200 characters, on one line",
    check: |value| check_line(value, 200, "an actor's label"),
    schema: line_schema(200)
}

impl ActorLabel {
    /// What the history shows for Tidegate itself, which defines a new organization's default
    /// meters as it makes the organization: `Tidegate`.
    pub fn tidegate() -> Self {
        Self("Tidegate".to_owned())
    }
}

checked_string! {
    /// One line the history shows for an entry a deployment recorded, beside who made it, such
    /// as `granted access until Dec 3 at 22:00 UTC`: 1 to 500 characters, on one line. It names
    /// no one; an entry about a person holds their email as its subject, which the summary
    /// places with `{subject}`.
    Summary,
    expecting: "a summary: 1 to 500 characters, on one line",
    check: |value| check_line(value, 500, "a summary"),
    schema: line_schema(500)
}

checked_string! {
    /// One parameter of an agent's OAuth authorization request, as the consent page hands it on:
    /// at most 4096 characters, possibly empty.
    Param,
    expecting: "an authorization parameter: at most 4096 characters",
    check: |value| check_length(value, 0, 4096, "an authorization parameter"),
    schema: length_schema(0, 4096)
}

fn check_key_hash(value: &str) -> Result<(), InvalidValue> {
    if value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(InvalidValue::new(format!(
            "{} is not a key hash: use 64 lowercase hexadecimal digits",
            quote(value)
        )))
    }
}

checked_string! {
    /// The SHA-256 of an API key's secret, in lowercase hex: the only form of the secret a tenant
    /// keeps. [`crate::credentials::hash_key`] makes one from a secret. It never goes on the wire.
    KeyHash,
    expecting: "a key hash: 64 lowercase hexadecimal digits",
    check: check_key_hash,
    schema: ObjectBuilder::new().pattern(Some("^[0-9a-f]{64}$"))
}

impl PersonId {
    /// An id [`crate::credentials::new_person_id`] made, which keeps the rule by construction.
    pub(crate) fn from_generated(value: String) -> Self {
        Self(value)
    }
}

impl TenantId {
    /// The id of the one organization a Tidegate of the `tidegate` binary holds: `org_default`.
    /// Its `create-organization` makes the organization with this id, so the key on `tenants`
    /// refuses a second, and its other commands act on it. A deployment that holds more makes
    /// their ids itself ([`crate::credentials::new_organization_id`]).
    pub fn default_organization() -> Self {
        Self("org_default".to_owned())
    }

    /// An id [`crate::credentials::new_organization_id`] made, which keeps the rule by
    /// construction.
    pub(crate) fn from_generated(value: String) -> Self {
        Self(value)
    }
}

impl GrantId {
    /// An id [`crate::credentials::new_grant_id`] made, which keeps the rule by construction.
    pub(crate) fn from_generated(value: String) -> Self {
        Self(value)
    }
}

impl KeyId {
    /// An id [`crate::credentials::new_key_id`] made, which keeps the rule by construction.
    pub(crate) fn from_generated(value: String) -> Self {
        Self(value)
    }
}

impl KeyHash {
    /// A hash [`crate::credentials::hash_key`] made, which keeps the rule by construction.
    pub(crate) fn from_generated(value: String) -> Self {
        Self(value)
    }
}
