//! The sign-in policy: what the closed policy answers, and the account every provider reports to
//! it. What an answer does to a sign-in is `store_accounts`'s.

use tidegate_domain::google::GoogleAccount;
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::{Closed, Joining, ProviderAccount, SignInPolicy, Unmatched};

fn account(hosted_domain: Option<&str>) -> ProviderAccount {
    ProviderAccount {
        provider: SignInProvider::Google,
        subject: "1234567890".to_owned(),
        email: "ada@example.com".to_owned(),
        name: None,
        hosted_domain: hosted_domain.map(str::to_owned),
    }
}

#[test]
fn the_closed_policy_refuses_an_unmatched_account_and_adds_members_at_once() {
    for hosted_domain in [None, Some("example.com")] {
        assert_eq!(
            Closed.unmatched(&account(hosted_domain)),
            Unmatched::NotInvited
        );
    }
    assert_eq!(Closed.joining(), Joining::WhenAdded);
    // What adding a member is refused with, unless a policy that waits for acceptance words it.
    assert_eq!(
        Closed.add_member_refusal(),
        "This Tidegate adds a person to an organization only once they accept."
    );
}

#[test]
fn a_google_account_is_a_provider_account_with_its_hosted_domain() {
    let google = GoogleAccount {
        subject: "1234567890".to_owned(),
        email: "ada@example.com".to_owned(),
        name: Some("Ada Lovelace".to_owned()),
        hosted_domain: Some("example.com".to_owned()),
    };
    assert_eq!(
        ProviderAccount::from(google),
        ProviderAccount {
            name: Some("Ada Lovelace".to_owned()),
            ..account(Some("example.com"))
        }
    );
}
