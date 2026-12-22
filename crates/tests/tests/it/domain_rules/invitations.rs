//! Invitation mail's rules: what the mail to a person an admin adds says, and its day's caps.

use tidegate_domain::ids::{Email, OrganizationName};
use tidegate_domain::model::PersonRole;
use tidegate_domain::policy::Joining;
use tidegate_domain::rules::invitations::{
    InvitationMail, Inviter, invitation_letter, may_mail_invitation,
};
use tidegate_domain::site::Origin;

use crate::support::accept;

fn email(address: &str) -> Email {
    Email::parse(address).unwrap()
}

fn origin() -> Origin {
    Origin::parse("https://tidegate.example.test").unwrap()
}

fn organization() -> OrganizationName {
    accept(r#""Attune""#)
}

fn ana() -> Inviter {
    Inviter {
        name: Some("Ana Lee".to_owned()),
        email: "ana@attune.test".to_owned(),
    }
}

fn mail<'a>(
    organization: &'a OrganizationName,
    inviter: &'a Inviter,
    invitee: &'a Email,
    origin: &'a Origin,
    joining: Joining,
    note: Option<&'a str>,
) -> InvitationMail<'a> {
    InvitationMail {
        organization,
        inviter,
        invitee,
        role: PersonRole::Member,
        joining,
        note,
        origin,
    }
}

#[test]
fn an_invitation_says_who_invited_whom_to_what_and_to_accept_by_signing_in_as_the_address() {
    let (organization, inviter, invitee, origin) =
        (organization(), ana(), email("sam@example.test"), origin());

    let letter = invitation_letter(&mail(
        &organization,
        &inviter,
        &invitee,
        &origin,
        Joining::WhenAccepted,
        None,
    ));

    assert_eq!(letter.subject, "[Tidegate] Ana Lee invited you to Attune");
    assert_eq!(
        letter.body,
        "Ana Lee (ana@attune.test) invited sam@example.test to join Attune on Tidegate, as a \
         member.\n\
         \n\
         To accept, sign in with Google, using the Google account for sam@example.test:\n\
         \n\
         https://tidegate.example.test/\n\
         \n\
         If you didn't expect this, ignore it: the invitation does nothing unless you accept it.\n"
    );
}

#[test]
fn a_person_added_at_once_is_told_they_were_added_and_to_sign_in() {
    let (organization, invitee, origin) = (organization(), email("sam@example.test"), origin());
    let inviter = Inviter {
        name: None,
        email: "ana@attune.test".to_owned(),
    };

    let letter = invitation_letter(&InvitationMail {
        role: PersonRole::Admin,
        ..mail(
            &organization,
            &inviter,
            &invitee,
            &origin,
            Joining::WhenAdded,
            None,
        )
    });

    assert_eq!(
        letter.subject,
        "[Tidegate] ana@attune.test added you to Attune"
    );
    assert_eq!(
        letter.body,
        "ana@attune.test added sam@example.test to Attune on Tidegate, as an admin.\n\
         \n\
         To start, sign in with Google, using the Google account for sam@example.test:\n\
         \n\
         https://tidegate.example.test/\n\
         \n\
         If you haven't signed in to Tidegate before, you'll need a Google Workspace account for \
         sam@example.test. If you don't have one, ask ana@attune.test to add your @gmail.com \
         address instead.\n\
         \n\
         If you didn't expect this, ask ana@attune.test why, or ignore it: Tidegate mails this \
         address nothing more unless someone signs in with it.\n"
    );
}

#[test]
fn only_a_person_added_at_an_address_other_than_gmails_is_told_which_account_works() {
    let (organization, inviter, origin) = (organization(), ana(), origin());
    let says = |address: &str, joining| {
        let invitee = email(address);
        invitation_letter(&mail(
            &organization,
            &inviter,
            &invitee,
            &origin,
            joining,
            None,
        ))
        .body
        .contains("Google Workspace")
    };

    assert!(says("sam@example.test", Joining::WhenAdded));
    assert!(!says("sam@gmail.com", Joining::WhenAdded));
    // A deployment whose invitations wait says which accounts it takes, in its note.
    assert!(!says("sam@example.test", Joining::WhenAccepted));
}

#[test]
fn a_deployments_note_is_a_paragraph_before_the_last() {
    let (organization, inviter, invitee, origin) =
        (organization(), ana(), email("sam@example.test"), origin());

    let letter = invitation_letter(&mail(
        &organization,
        &inviter,
        &invitee,
        &origin,
        Joining::WhenAccepted,
        Some("Accepting takes a Gmail address or a Google Workspace account."),
    ));

    assert!(
        letter.body.contains(
            "https://tidegate.example.test/\n\
             \n\
             Accepting takes a Gmail address or a Google Workspace account.\n\
             \n\
             If you didn't expect this"
        ),
        "{}",
        letter.body
    );
}

#[test]
fn an_invitation_is_mailed_only_while_its_address_and_its_inviter_are_under_the_days_caps() {
    assert!(may_mail_invitation(0, 0));
    assert!(may_mail_invitation(2, 49));
    assert!(!may_mail_invitation(3, 0));
    assert!(!may_mail_invitation(0, 50));
}
