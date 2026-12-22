//! Who may sign in, and how an added person joins the organization: one policy, which the server
//! holds and a deployment may replace with its own.
//!
//! The policy is pure: it answers from what it is asked and what it holds, with no I/O, so asking
//! it costs a call nothing. [`Closed`] is the policy the `tidegate` binary runs.

use std::fmt::Debug;

use crate::github::GitHubAccount;
use crate::google::{self, GoogleAccount};
use crate::model::SignInProvider;
use crate::sign_in::CallbackRefusal;

/// The account a person signed in with, as any provider reports it: what the policy judges, and
/// what sign-in finds the person by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderAccount {
    /// The provider that vouched for the account.
    pub provider: SignInProvider,
    /// The account's stable id at the provider.
    pub subject: String,
    /// Its email address, as the provider reports it, in lower case. Only
    /// [`proves_email`](Self::proves_email) says whether the person holds it.
    pub email: String,
    /// The person's name, if the provider gave one.
    pub name: Option<String>,
    /// The domain whose owner manages the account, in lower case, if the provider names one
    /// (Google's `hd`).
    pub hosted_domain: Option<String>,
}

impl ProviderAccount {
    /// Whether the account is proof that the person holds its email. A Google account is where
    /// Google is authoritative for the address ([`google::is_authoritative`]). A GitHub account
    /// always is: its email here is the no-reply address GitHub gives that account alone.
    pub fn proves_email(&self) -> bool {
        match self.provider {
            SignInProvider::Google => {
                google::is_authoritative(&self.email, self.hosted_domain.as_deref())
            }
            SignInProvider::GitHub => true,
        }
    }
}

impl From<GoogleAccount> for ProviderAccount {
    fn from(account: GoogleAccount) -> Self {
        Self {
            provider: SignInProvider::Google,
            subject: account.subject,
            email: account.email,
            name: account.name,
            hosted_domain: account.hosted_domain,
        }
    }
}

impl From<GitHubAccount> for ProviderAccount {
    fn from(account: GitHubAccount) -> Self {
        Self {
            provider: SignInProvider::GitHub,
            email: account.email(),
            subject: account.subject,
            name: account.name,
            hosted_domain: None,
        }
    }
}

/// Whether an account may sign in, or be linked, at all: asked before any person is looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// It may: sign-in goes on to find, link, or make its person.
    Admit,
    /// It may not, for `reason`, which the refusal page shows as it is (escaped as text).
    Refuse {
        /// Why, in a sentence for the person.
        reason: String,
    },
}

/// What becomes of a sign-in whose account matches no person, by its subject at its provider or
/// by its email, and proves the email it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmatched {
    /// It is refused: the person isn't in Tidegate yet.
    NotInvited,
    /// A new person is made from the account, found by its provider and subject from then on,
    /// and signed in.
    NewPerson,
}

/// How a person an admin adds to an organization becomes its member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joining {
    /// At once: adding them makes the membership.
    WhenAdded,
    /// Only once they accept, which this repository has no way to do: `POST …/members` is
    /// refused with [`SignInPolicy::add_member_refusal`], and the deployment gives its own way.
    WhenAccepted,
}

/// The sign-in policy: questions each answered without I/O.
///
/// Sign-in and linking ask [`admit`](Self::admit) first, then sign-in asks
/// [`unmatched`](Self::unmatched) of an account no person has, unless the account doesn't prove
/// its email ([`ProviderAccount::proves_email`]), which is always refused, and every refusal page asks
/// [`refusal_message`](Self::refusal_message), and adding a member asks
/// [`joining`](Self::joining).
pub trait SignInPolicy: Debug + Send + Sync {
    /// Whether `account` may sign in, or be linked to a signed-in person, at all, before any
    /// person is looked up: say, only accounts whose domain a deployment trusts. Everyone, unless
    /// a policy says otherwise.
    fn admit(&self, _account: &ProviderAccount) -> Admission {
        Admission::Admit
    }

    /// What becomes of a sign-in whose account matches no person. Never asked of an account that
    /// doesn't prove its email, since a person made from it would hold an address that may be
    /// someone else's.
    fn unmatched(&self, account: &ProviderAccount) -> Unmatched;

    /// The text a refusal page shows in place of its own, as a deployment words it: say, who to
    /// contact. Shown as text, escaped. `None`, the page's own, unless a policy says otherwise.
    fn refusal_message(&self, _refusal: &CallbackRefusal) -> Option<String> {
        None
    }

    /// How a person an admin adds becomes a member.
    fn joining(&self) -> Joining;

    /// What an admin who adds a person is told under [`Joining::WhenAccepted`], which refuses
    /// it: a sentence shown to them as it is. A deployment with its own way to accept should
    /// say what to do instead.
    fn add_member_refusal(&self) -> String {
        "This Tidegate adds a person to an organization only once they accept.".to_owned()
    }

    /// What the mail to a person an admin adds or invites says besides its own words, as a
    /// paragraph of its own: say, which accounts this deployment's sign-in takes. None, unless a
    /// policy says otherwise.
    fn invitation_note(&self) -> Option<String> {
        None
    }
}

/// The policy of a deployment closed to sign-up: only a person the organization added may sign
/// in, and adding a person makes them a member at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Closed;

impl SignInPolicy for Closed {
    fn unmatched(&self, _account: &ProviderAccount) -> Unmatched {
        Unmatched::NotInvited
    }

    fn joining(&self) -> Joining {
        Joining::WhenAdded
    }
}
