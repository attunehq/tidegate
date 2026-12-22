//! Ids and checked strings: each accepts exactly its pattern and length (in chars), decodes from a
//! JSON string, encodes as one, and words its refusals usefully.

use tidegate_domain::ids::{
    AppId, BudgetId, BudgetName, Email, EnvironmentId, GrantId, KeyHash, KeyId, KeyName, LabelKey,
    LabelValue, MeterId, OrganizationName, Param, PersonId, ReservationId, TenantId, Vendor,
    VendorMeter,
};

use crate::support::{accept, encode, refuse};

/// Asserts a parser accepts each of `good` and refuses each of `bad`.
fn check<T, E: std::fmt::Display>(
    parse: impl Fn(&str) -> Result<T, E>,
    good: &[&str],
    bad: &[&str],
) {
    for value in good {
        assert!(parse(value).is_ok(), "expected {value:?} to be accepted");
    }
    for value in bad {
        assert!(parse(value).is_err(), "expected {value:?} to be refused");
    }
}

#[test]
fn key_ids_take_letters_digits_and_punctuation_up_to_their_length() {
    let longest = "a".repeat(128);
    let too_long = "a".repeat(129);
    let good = ["a", "A.b_c:d-9", longest.as_str()];
    let bad = ["", "bad id", "a/b", "é", "a\n", too_long.as_str()];
    check(AppId::parse, &good, &bad);
    check(BudgetId::parse, &good, &bad);
    check(MeterId::parse, &good, &bad);
    check(KeyId::parse, &good, &bad);
    check(ReservationId::parse, &good, &bad);

    let short = "a".repeat(64);
    let over = "a".repeat(65);
    check(
        EnvironmentId::parse,
        &["staging", short.as_str()],
        &["", over.as_str()],
    );
    check(
        LabelKey::parse,
        &["team", "__proto__", short.as_str()],
        &["bad key", over.as_str()],
    );
}

#[test]
fn a_refused_id_names_the_value_and_the_rule() {
    let message = AppId::parse("bad id").unwrap_err().to_string();
    assert!(message.contains("\"bad id\""), "{message}");
    assert!(message.contains("app id"), "{message}");
    assert!(message.contains("128"), "{message}");
}

#[test]
fn tenant_person_and_grant_ids_have_their_prefix_and_letters_or_digits() {
    let longest = format!("org_{}", "a".repeat(60));
    let too_long = format!("org_{}", "a".repeat(61));
    check(
        TenantId::parse,
        &["org_abc123", "org_ABC", longest.as_str()],
        &["org_", "org_a-b", "user_abc", "ORG_abc", too_long.as_str()],
    );
    let longest = format!("user_{}", "a".repeat(59));
    let too_long = format!("user_{}", "a".repeat(60));
    check(
        PersonId::parse,
        &["user_abc123", longest.as_str()],
        &["user_", "user_a_b", "org_abc", too_long.as_str()],
    );
    let longest = format!("grant_{}", "a".repeat(58));
    let too_long = format!("grant_{}", "a".repeat(59));
    check(
        GrantId::parse,
        &["grant_0123abcdef", longest.as_str()],
        &["grant_", "grant_a-b", "client_abc", too_long.as_str()],
    );
}

#[test]
fn an_email_is_a_plain_ascii_address_in_lower_case() {
    // The cases `src/model.test.ts` checks the TypeScript rule and the published pattern by.
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../../../src/email-cases.json")).unwrap();
    let listed = |name: &str| -> Vec<String> {
        cases[name]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| case.as_str().unwrap().to_owned())
            .collect()
    };
    let good = listed("addresses");
    let bad = [listed("longLocals"), listed("others")].concat();
    assert!(good.len() > 5 && bad.len() > 20, "the cases are missing");
    check(
        Email::parse,
        &good.iter().map(String::as_str).collect::<Vec<_>>(),
        &bad.iter().map(String::as_str).collect::<Vec<_>>(),
    );

    let longest = format!("a@{}co", "a.".repeat(125));
    assert_eq!(longest.len(), 254);
    let too_long = format!("a{longest}");
    check(Email::parse, &[longest.as_str()], &[too_long.as_str()]);
}

#[test]
fn an_emails_mailbox_drops_its_tag_and_gmails_dots() {
    for (email, mailbox) in [
        ("ada@example.test", "ada@example.test"),
        ("ada+1@example.test", "ada@example.test"),
        ("ada+1+2@example.test", "ada@example.test"),
        // A dot tells mailboxes apart everywhere but Gmail.
        ("a.da@example.test", "a.da@example.test"),
        ("a.d.a+x.y@gmail.com", "ada@gmail.com"),
        ("a.da@googlemail.com", "ada@gmail.com"),
        ("a.da@mail.gmail.com", "a.da@mail.gmail.com"),
        // Not an address, but still one mailbox to count.
        ("+1@example.test", "@example.test"),
    ] {
        assert_eq!(Email::parse(email).unwrap().mailbox(), mailbox, "{email}");
    }
}

#[test]
fn whitespace_is_javascripts_class_spelled_out() {
    // JavaScript's \s includes U+FEFF and U+3000, and not U+0085 (NEL), unlike Rust's
    // char::is_whitespace; the rules are the TypeScript model's.
    check(
        OrganizationName::parse,
        &["\u{85}"],
        &["\u{feff}", "\u{3000}", " \t\n\u{2028}"],
    );
}

#[test]
fn an_organization_name_has_a_visible_char_and_at_most_100_and_is_kept_as_given() {
    let longest = "a".repeat(100);
    let too_long = "a".repeat(101);
    check(
        OrganizationName::parse,
        &["Attune", " padded ", longest.as_str()],
        &["", "   ", too_long.as_str()],
    );
    assert_eq!(
        OrganizationName::parse(" padded ").unwrap().as_str(),
        " padded "
    );
}

#[test]
fn a_budget_name_is_one_line_of_at_most_128_with_no_space_at_either_end() {
    let longest = "é".repeat(128);
    let too_long = "é".repeat(129);
    check(
        BudgetName::parse,
        &[
            "OpenAI – monthly",
            "a",
            "two  spaces\tand a tab",
            longest.as_str(),
        ],
        &[
            "",
            " ",
            " padded",
            "padded ",
            "\u{a0}padded",
            "padded\u{feff}",
            "two\nlines",
            "two\u{2028}lines",
            too_long.as_str(),
        ],
    );
    let refused = BudgetName::parse(" padded").unwrap_err().to_string();
    assert!(refused.contains("not a budget name"), "{refused}");
    // Every id is a name, so a budget defined by its id alone can be named by it.
    let longest_id = BudgetId::parse(&"a".repeat(BudgetId::MAX_LENGTH)).unwrap();
    assert_eq!(BudgetName::of_id(&longest_id).as_str(), longest_id.as_str());
    assert!(BudgetName::parse(longest_id.as_str()).is_ok());
}

#[test]
fn an_id_tidegate_chooses_for_a_budget_is_bgt_and_10_lowercase_letters_and_digits() {
    let mut rng = rand::rng();
    let ids = (0..100)
        .map(|_| BudgetId::generate(&mut rng))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), 100, "each is new");
    for id in &ids {
        let random = id.as_str().strip_prefix("bgt_").expect("bgt_ first");
        assert_eq!(random.len(), 10, "{id:?}");
        assert!(
            random
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "{id:?}"
        );
        assert_eq!(BudgetId::parse(id.as_str()).as_ref(), Ok(id));
    }
}

#[test]
fn lengths_count_chars_not_utf16_units() {
    // 256 emoji are 512 UTF-16 units; Rust counts chars.
    let longest = "😀".repeat(256);
    let too_long = "😀".repeat(257);
    check(
        LabelValue::parse,
        &["x", longest.as_str()],
        &["", too_long.as_str()],
    );
    check(KeyName::parse, &[&"é".repeat(64)], &["", &"é".repeat(65)]);
    check(Vendor::parse, &[&"v".repeat(64)], &["", &"v".repeat(65)]);
    check(
        VendorMeter::parse,
        &[&"v".repeat(128)],
        &["", &"v".repeat(129)],
    );
}

#[test]
fn an_oauth_parameter_may_be_empty_and_at_most_4096() {
    check(Param::parse, &["", &"p".repeat(4096)], &[&"p".repeat(4097)]);
}

#[test]
fn a_key_hash_is_64_lower_case_hex_digits() {
    let hash = "0123456789abcdef".repeat(4);
    check(
        KeyHash::parse,
        &[hash.as_str()],
        &[
            &hash.to_uppercase(),
            &hash[1..],
            &format!("{hash}0"),
            &"g".repeat(64),
        ],
    );
}

#[test]
fn ids_are_json_strings_both_ways() {
    let id: MeterId = accept("\"tokens\"");
    assert_eq!(id.as_str(), "tokens");
    assert_eq!(encode(&id), "\"tokens\"");

    let message = refuse::<MeterId>("\"bad id\"");
    assert!(message.contains("\"bad id\""), "{message}");
    let message = refuse::<MeterId>("5");
    assert!(message.contains("integer"), "{message}");
}
