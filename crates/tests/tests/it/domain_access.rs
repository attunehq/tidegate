//! Who may do what: the capability table, how a caller is identified, and grants as proofs.

use tidegate_domain::access::{
    Audit, Caller, Capability, CapabilityKind, Define, Found, Grant, Identity, Keys, Leave,
    Members, RECENT_SIGN_IN_MS, Read, Refused, SignedIn, Spend, UsedKey, authorize, identify,
};
use tidegate_domain::ids::{AppId, EnvironmentId, KeyHash, KeyId, PersonId};
use tidegate_domain::model::{Actor, KeyRole, PersonRole};
use tidegate_domain::num::Timestamp;

fn person() -> Caller {
    crate::support::session_caller(PersonId::parse("user_a").unwrap())
}

fn key() -> Caller {
    Caller::Key(KeyHash::parse(&"0".repeat(64)).unwrap())
}

fn used_key(role: KeyRole) -> UsedKey {
    UsedKey {
        id: KeyId::parse("k1").unwrap(),
        role,
        app: Some(AppId::parse("web").unwrap()),
        environment: EnvironmentId::parse("staging").unwrap(),
    }
}

/// The identity of a person with `role`.
fn as_person(role: PersonRole) -> Result<Identity, Refused> {
    identify(&person(), Found::Person(Some(role)))
}

/// The identity of a key with `role`.
fn as_key(role: KeyRole) -> Result<Identity, Refused> {
    identify(&key(), Found::Key(Some(used_key(role))))
}

/// Whether `identity` is granted capability `C`: true, or refused as forbidden.
fn allowed<C: Capability>(identity: &Result<Identity, Refused>) -> bool {
    match authorize::<C>(identity) {
        Ok(_) => true,
        Err(Refused::Forbidden) => false,
        Err(Refused::Unauthenticated) => panic!("an identified caller is never unauthenticated"),
        Err(Refused::NotAdmitted(refusal)) => panic!("authorizing admits nothing: {refusal:?}"),
    }
}

/// What a role may do: read, spend, define, audit, keys, members, leave.
fn row(identity: &Result<Identity, Refused>) -> [bool; 7] {
    [
        allowed::<Read>(identity),
        allowed::<Spend>(identity),
        allowed::<Define>(identity),
        allowed::<Audit>(identity),
        allowed::<Keys>(identity),
        allowed::<Members>(identity),
        allowed::<Leave>(identity),
    ]
}

#[test]
fn each_role_is_allowed_exactly_its_capabilities() {
    // Not a hierarchy. People never spend, and any of them may leave; keys never audit, manage
    // keys, or manage members, and have no membership to leave.
    //                                        read   spend  define audit  keys   members leave
    assert_eq!(
        row(&as_person(PersonRole::Admin)),
        [true, false, true, true, true, true, true]
    );
    assert_eq!(
        row(&as_person(PersonRole::Member)),
        [true, false, false, true, false, false, true]
    );
    assert_eq!(
        row(&as_key(KeyRole::Manager)),
        [true, true, true, false, false, false, false]
    );
    assert_eq!(
        row(&as_key(KeyRole::Spender)),
        [true, true, false, false, false, false, false]
    );
}

#[test]
fn reports_exactly_the_capabilities_authorize_grants_in_one_order() {
    let identities = [
        as_person(PersonRole::Admin),
        as_person(PersonRole::Member),
        as_key(KeyRole::Manager),
        as_key(KeyRole::Spender),
    ];
    for identity in identities {
        let granted = row(&identity);
        let reported = identity.as_ref().unwrap().capabilities();
        let expected: Vec<CapabilityKind> = CapabilityKind::ALL
            .into_iter()
            .zip(granted)
            .filter_map(|(capability, granted)| granted.then_some(capability))
            .collect();
        assert_eq!(reported, expected);
    }
    assert_eq!(
        serde_json::to_value(CapabilityKind::ALL).unwrap(),
        serde_json::json!([
            "read", "spend", "define", "audit", "keys", "members", "leave"
        ])
    );
}

#[test]
fn a_person_who_is_not_a_member_is_forbidden() {
    assert_eq!(
        identify(&person(), Found::Person(None)),
        Err(Refused::Forbidden)
    );
}

#[test]
fn an_unknown_key_is_unauthenticated() {
    assert_eq!(
        identify(&key(), Found::Key(None)),
        Err(Refused::Unauthenticated)
    );
}

#[test]
fn a_record_of_the_other_kind_of_caller_identifies_no_one() {
    assert_eq!(
        identify(&person(), Found::Key(Some(used_key(KeyRole::Manager)))),
        Err(Refused::Unauthenticated)
    );
    assert_eq!(
        identify(&key(), Found::Person(Some(PersonRole::Admin))),
        Err(Refused::Unauthenticated)
    );
}

#[test]
fn a_refusal_passes_through_authorization_unchanged() {
    let unauthenticated = Err(Refused::Unauthenticated);
    assert_eq!(
        authorize::<Read>(&unauthenticated).err(),
        Some(Refused::Unauthenticated)
    );
    let forbidden = Err(Refused::Forbidden);
    assert_eq!(
        authorize::<Read>(&forbidden).err(),
        Some(Refused::Forbidden)
    );
}

#[test]
fn a_keys_grant_carries_its_app_and_environment_and_a_persons_carries_production() {
    let grant: Grant<Spend> = authorize(&as_key(KeyRole::Spender)).unwrap();
    assert_eq!(
        grant.actor(),
        &Actor::Key {
            key: KeyId::parse("k1").unwrap()
        }
    );
    assert_eq!(grant.app().map(AppId::as_str), Some("web"));
    assert_eq!(grant.environment().as_str(), "staging");

    let grant: Grant<Read> = authorize(&as_person(PersonRole::Member)).unwrap();
    assert_eq!(grant.actor(), &Actor::person("user_a"));
    assert_eq!(grant.app(), None);
    assert_eq!(grant.environment(), &EnvironmentId::production());
}

/// The compiler refuses each way to get a grant without the access rules: a look-alike grant,
/// a grant that may be absent, a grant of the wrong capability, and a capability made outside
/// the access module.
#[test]
fn grants_are_proofs_the_compiler_checks() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/compile_fail/*.rs");
}

#[test]
fn a_session_is_a_recent_sign_in_for_ten_minutes_and_an_agent_never_is() {
    let at = 1_790_000_000_000;
    let session = SignedIn::Session {
        created_at: Timestamp::try_from(at).unwrap(),
        provider: None,
        email: None,
        hosted_domain: None,
    };
    let when = |ms: i64| Timestamp::try_from(ms).unwrap();
    assert!(session.is_recent(when(at)));
    assert!(session.is_recent(when(at + RECENT_SIGN_IN_MS)));
    assert!(!session.is_recent(when(at + RECENT_SIGN_IN_MS + 1)));
    // A clock a little behind the one that made it.
    assert!(session.is_recent(when(at - 5)));
    let agent = SignedIn::Agent {
        client: "client".to_owned(),
        name: "Claude Code".to_owned(),
    };
    assert!(!agent.is_recent(when(at)));
}
