//! Invitation mail: what Tidegate mails a person an admin adds to an organization, and how many
//! such mails it sends, so that an admin can't make Tidegate mail strangers at will.
//!
//! An invitation mails an address no one has proven, at an admin's word, and anyone may sign up
//! and become an admin. So the mail carries no secret (accepting is signing in with an account
//! for the address, never a link), and it is capped: a day's invitation mail to one mailbox, from
//! every organization together, and from one inviter, across every organization they are in.
//! Past either cap the invitation still stands, unmailed, and the admin is told to tell them.

use crate::google::is_authoritative;
use crate::ids::{Email, OrganizationName};
use crate::model::PersonRole;
use crate::policy::Joining;
use crate::rules::alerts::{Letter, text};
use crate::rules::civil::DAY_MS;
use crate::site::Origin;

/// The span over which invitation mail is counted against the caps below: a day.
pub const INVITATION_CAP_MS: i64 = DAY_MS;

/// How many invitations may be mailed to one mailbox ([`Email::mailbox`]) in a day, from every
/// organization together: enough for an admin to invite someone again, with another role, too few
/// for organizations made for the purpose to flood one inbox.
pub const INVITATIONS_PER_MAILBOX: i64 = 3;

/// How many invitations one person may have mailed in a day, from every organization they are an
/// admin of together: a team's worth, and too few to make Tidegate a relay, however many
/// organizations they make.
pub const INVITATIONS_PER_INVITER: i64 = 50;

/// Whether an invitation may be mailed, given the invitation mail of the last
/// [`INVITATION_CAP_MS`]: how many went to its mailbox, and how many its inviter sent.
pub fn may_mail_invitation(to_mailbox: i64, from_inviter: i64) -> bool {
    to_mailbox < INVITATIONS_PER_MAILBOX && from_inviter < INVITATIONS_PER_INVITER
}

/// The admin who invited someone, as the mail names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inviter {
    /// Their name, if a sign-in gave one.
    pub name: Option<String>,
    /// Their email, as it is on file.
    pub email: String,
}

impl Inviter {
    /// How a subject names them: their name, or else their email.
    fn short(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.email)
    }

    /// How a body names them: their name and email, or their email alone.
    fn long(&self) -> String {
        match &self.name {
            Some(name) => format!("{name} ({})", self.email),
            None => self.email.clone(),
        }
    }
}

/// An invitation to mail.
#[derive(Clone, Debug)]
pub struct InvitationMail<'a> {
    /// The organization.
    pub organization: &'a OrganizationName,
    /// Who invited them.
    pub inviter: &'a Inviter,
    /// The address invited, which the mail goes to.
    pub invitee: &'a Email,
    /// The role they join, or joined, with.
    pub role: PersonRole,
    /// Whether adding them made them a member, or they join once they accept.
    pub joining: Joining,
    /// What the deployment adds, as its own paragraph before the closing one: say, which
    /// accounts its sign-in takes.
    pub note: Option<&'a str>,
    /// Tidegate's public origin, where they sign in.
    pub origin: &'a Origin,
}

/// The mail to an invited address: who invited it, to which organization, with what role, and
/// how to join, which is signing in with Google as the address, at Tidegate's origin. It carries
/// no token: whoever it is forwarded to can do nothing with it that its recipient couldn't
/// without it.
///
/// A person added at once at an address that isn't Gmail's is told which account signs in with it
/// ([`is_authoritative`]). A deployment whose invitations wait to be accepted says which of its
/// own accounts do, in its note.
pub fn invitation_letter(mail: &InvitationMail<'_>) -> Letter {
    let InvitationMail {
        organization,
        inviter,
        invitee,
        role,
        joining,
        note,
        origin,
    } = mail;
    let role = match role {
        PersonRole::Admin => "an admin",
        PersonRole::Member => "a member",
    };
    let (subject, opening, next, closing) = match joining {
        Joining::WhenAdded => (
            format!("[Tidegate] {} added you to {organization}", inviter.short()),
            format!(
                "{} added {invitee} to {organization} on Tidegate, as {role}.",
                inviter.long()
            ),
            format!("To start, sign in with Google, using the Google account for {invitee}:"),
            format!(
                "If you didn't expect this, ask {} why, or ignore it: Tidegate mails this \
                 address nothing more unless someone signs in with it.",
                inviter.short()
            ),
        ),
        Joining::WhenAccepted => (
            format!(
                "[Tidegate] {} invited you to {organization}",
                inviter.short()
            ),
            format!(
                "{} invited {invitee} to join {organization} on Tidegate, as {role}.",
                inviter.long()
            ),
            format!("To accept, sign in with Google, using the Google account for {invitee}:"),
            "If you didn't expect this, ignore it: the invitation does nothing unless you \
             accept it."
                .to_owned(),
        ),
    };
    let mut lines = vec![
        opening,
        String::new(),
        next,
        String::new(),
        format!("{origin}/"),
    ];
    if *joining == Joining::WhenAdded && !is_authoritative(invitee.as_str(), None) {
        lines.extend([
            String::new(),
            format!(
                "If you haven't signed in to Tidegate before, you'll need a Google Workspace \
                 account for {invitee}. If you don't have one, ask {} to add your @gmail.com \
                 address instead.",
                inviter.short()
            ),
        ]);
    }
    if let Some(note) = note {
        lines.extend([String::new(), (*note).to_owned()]);
    }
    lines.extend([String::new(), closing]);
    Letter {
        subject,
        body: text(&lines),
    }
}
