//! Accounts: people and their sessions, sign-in linking, agents' OAuth clients, codes, and
//! grants (and a person's own list of them, to disconnect any), and making an organization.
//!
//! No tenant lock here: each statement runs on any free connection of the pool, on its own,
//! except the free functions, [`find_or_make_person`] and [`create_organization`], which run on
//! their caller's connection, in its transaction. Each method reads the clock once, at its
//! start. Expiry: a row is good while `expires_at > now`, which every statement that uses one
//! checks; one past it is only waiting to be cleared ([`crate::clearing`]).

use snafu::{ResultExt, Snafu};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use tidegate_domain::InvalidValue;
use tidegate_domain::credentials::{
    ACCESS_LIFETIME_MS, CODE_LIFETIME_MS, GRANT_LIFETIME_MS, MAX_GRANTS_PER_MEMBER,
    MAX_LISTED_AGENTS, SESSION_LIFETIME_MS, Token, TokenKind, new_client_id, new_grant_id,
    new_person_id, new_token, sha256_hex,
};
use tidegate_domain::defaults::Revision;
use tidegate_domain::ending::{ERASED_SUBJECT_PREFIX, erased_subject};
use tidegate_domain::github::{GitHubAccount, noreply_pattern};
use tidegate_domain::ids::{ActorLabel, Email, GrantId, OrganizationName, PersonId, TenantId};
use tidegate_domain::model::{
    Account, AccountOrganization, AccountPerson, Actor, AgentOrganization, ConnectedAgent,
    PersonRole, SignInProvider,
};
use tidegate_domain::num::Timestamp;
use tidegate_domain::oauth::OAuthClient;
use tidegate_domain::policy::{Admission, ProviderAccount, SignInPolicy, Unmatched};
use tidegate_domain::sign_in::SIGN_IN_SECONDS;

use crate::clock::Clock;
use crate::ledger::{Ledger, LedgerError};

/// Why an accounts call, or a read across organizations, failed. Each is a 500 (or, for the CLI,
/// a failed command).
#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum AccountsError {
    /// A statement failed.
    #[snafu(display("the accounts failed while {doing}"))]
    Query {
        /// What the accounts were doing, such as `finding a session`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// A row broke one of today's value rules.
    #[snafu(display("the accounts read {what} that breaks a value rule: {message}"))]
    InvalidRow {
        /// What was read, such as `a person's email`.
        what: &'static str,
        /// The rule it broke.
        message: String,
    },
    /// The person an organization was to be made with as its admin is erased, or never was.
    #[snafu(display(
        "person {person} is erased, or never was, so can't be an organization's admin"
    ))]
    AdminErased {
        /// The person.
        person: PersonId,
    },
    /// An organization already has the id an organization was to be made with: for the
    /// `tidegate` binary, which makes only [`TenantId::default_organization`], this Tidegate
    /// already has its organization.
    #[snafu(display("there is already an organization {organization}"))]
    OrganizationExists {
        /// The id.
        organization: TenantId,
    },
    /// Giving an organization the defaults' meters and prices, or recording them in its
    /// history, failed.
    #[snafu(display("could not give an organization the defaults"))]
    Defaults {
        /// The failure.
        source: LedgerError,
    },
    /// A GitHub account an admin added a person by was found on no person, and couldn't be
    /// attached to one: a person who signs in with another GitHub account holds its no-reply
    /// address, or other calls attached and detached it as this looked, more than once.
    #[snafu(display(
        "GitHub account {subject} could be neither found on a person nor attached to one"
    ))]
    GitHubAccountUnattached {
        /// The account's id at GitHub.
        subject: String,
    },
    /// A session names a person who no longer exists.
    #[snafu(display("no person {person}, though a session names them"))]
    PersonMissing {
        /// The person the session names.
        person: PersonId,
    },
}

/// A person, as the accounts hold them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// Their id.
    pub id: PersonId,
    /// Their email, which an organization added them by, as it is on file: one recorded under an
    /// older rule still reads.
    pub email: String,
    /// Their name, Google's, from their latest sign-in; `None` until their first.
    pub name: Option<String>,
}

/// A session that lasts: whose it is, and when it was made, which is when its person signed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    /// The person it signs in.
    pub person: PersonId,
    /// When it was made.
    pub created_at: Timestamp,
    /// The provider that signed the person in: `None` for a session made before sessions
    /// recorded it, or by a provider this build doesn't know.
    pub provider: Option<SignInProvider>,
    /// The email the provider reported then, which may differ from the person's own: `None` for
    /// a session made before sessions recorded it. A person may link a Google account whose
    /// email it doesn't prove, so for Google it is theirs only where
    /// [`is_authoritative`](tidegate_domain::google::is_authoritative) says so. Kept as the provider gave it, unchecked
    /// by the email's value rule, so a session whose email breaks it still signs its person in.
    pub email: Option<String>,
    /// The domain whose owner manages the account, as the provider named it then (Google's
    /// `hd`). `None` when the provider named none, and for a session made before sessions
    /// recorded it, which [`Session::provider`] being `None` tells apart.
    pub hosted_domain: Option<String>,
}

/// What signing in with a provider's account came to.
#[derive(Debug)]
pub enum SignIn {
    /// The account is a person's, or the policy made it one: a new session for them.
    SignedIn {
        /// The session token, given to the browser once and kept only as its hash.
        token: Token,
        /// The person signed in.
        person: PersonId,
    },
    /// No person has the account or its email, and the policy refuses to make one.
    NotInvited {
        /// The email the provider reported.
        email: String,
    },
    /// No person has the account, and it doesn't prove its email
    /// ([`ProviderAccount::proves_email`]), so no one was looked for by it and no one made. The
    /// same whether or not a person has the email.
    EmailNotProven {
        /// The email the provider reported.
        email: String,
    },
    /// No person has the account, and the person with its email has an account of their own (or,
    /// for GitHub, is never linked by email), so it can be neither linked to them nor made a
    /// person of its own.
    EmailHeld {
        /// The email the provider reported.
        email: String,
    },
    /// The policy refused the account before anyone was looked up.
    NotAdmitted {
        /// Why, as the policy said it.
        reason: String,
    },
}

/// What finishing a link came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// The account is the person's now.
    Linked {
        /// The person who started the link.
        person: PersonId,
    },
    /// Someone else linked the account already; the person's own links are as they were.
    LinkedElsewhere,
    /// Someone else has the account's email, so it can't be the person's; their links are as
    /// they were.
    EmailHeld,
    /// The policy refused the account; the person's links are as they were.
    NotAdmitted {
        /// Why, as the policy said it.
        reason: String,
    },
    /// No link was started with this state, or it ran out, or it finished already.
    Expired,
}

/// What a code is issued for: a person letting a registered agent into one of their
/// organizations.
#[derive(Clone, Debug)]
pub struct CodeRequest {
    /// The agent's client id.
    pub client: String,
    /// The organization the agent may act in.
    pub tenant: TenantId,
    /// The person letting it in.
    pub person: PersonId,
    /// The redirect URI the authorization request named.
    pub redirect_uri: String,
    /// The PKCE S256 challenge the authorization request carried.
    pub code_challenge: String,
}

/// What a redeemed code was issued for, for the token endpoint to check the exchange against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedeemedCode {
    /// The agent's client id.
    pub client: String,
    /// The organization the agent may act in.
    pub tenant: TenantId,
    /// The person who let it in.
    pub person: PersonId,
    /// The redirect URI the code was issued for.
    pub redirect_uri: String,
    /// The PKCE S256 challenge the code was issued with.
    pub code_challenge: String,
}

/// What a grant is made for: an agent acting as a person in one organization.
#[derive(Clone, Debug)]
pub struct GrantRequest {
    /// The agent's client id.
    pub client: String,
    /// The organization.
    pub tenant: TenantId,
    /// The person.
    pub person: PersonId,
}

/// An agent's tokens, as the token endpoint answers them.
#[derive(Debug)]
pub struct AgentTokens {
    /// The access token, good for an hour.
    pub access_token: Token,
    /// The refresh token, good for 30 days and replaced by each refresh.
    pub refresh_token: Token,
    /// The access token's lifetime, in seconds: 3600.
    pub expires_in: u32,
}

/// Who an access token acts as, and which agent holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    /// The person the agent acts as.
    pub person: PersonId,
    /// The organization it acts in.
    pub tenant: TenantId,
    /// The agent's OAuth client id.
    pub client: String,
    /// The name the agent registered with, which the history records for its changes.
    pub name: String,
}

/// The access token's lifetime in seconds, as the token endpoint reports it.
const ACCESS_LIFETIME_SECONDS: u32 = 3600;
const _: () = assert!(
    ACCESS_LIFETIME_MS == 3_600_000,
    "expires_in must match the lifetime"
);

/// People, sessions, and agents' OAuth state, in this database, with this clock.
#[derive(Clone, Debug)]
pub struct Accounts {
    pool: PgPool,
    clock: Clock,
}

impl Accounts {
    /// The accounts in this database, with this clock.
    pub fn new(pool: PgPool, clock: Clock) -> Self {
        Self { pool, clock }
    }

    /// Signs in with a provider's account: finds its person by the account; or, for Google
    /// alone, links the person with its email who has no Google account yet; or, if no person
    /// matches and `policy` says to, makes a new person from the account; then starts a session
    /// (§6.3). The person's name is refreshed from the account.
    ///
    /// Only an account that proves its email ([`ProviderAccount::proves_email`]) is matched by
    /// it or made a person: any other may belong to someone who no longer has the address. Such an
    /// account signs in only the person it is linked to.
    ///
    /// GitHub is never linked by email: GitHub checks an address once, when it is added, so an
    /// address someone has since lost stays verified on their account. A GitHub account is a
    /// person's only once an admin added them by it ([`find_or_make_github_person`]), once they
    /// link it from a signed-in session ([`Accounts::begin_link`]), or once the policy made them
    /// from it. Under [`Closed`](tidegate_domain::policy::Closed), it makes no one.
    ///
    /// The policy's [`admit`](SignInPolicy::admit) is asked first, and may refuse the account
    /// before anyone is looked up.
    pub async fn sign_in(
        &self,
        account: &ProviderAccount,
        policy: &dyn SignInPolicy,
    ) -> Result<SignIn, AccountsError> {
        if let Admission::Refuse { reason } = policy.admit(account) {
            return Ok(SignIn::NotAdmitted { reason });
        }
        let now = self.clock.now().get();
        let found = match self.find_person(account, now).await? {
            Some(id) => Some(id),
            // A person is made only with an email that passes the value rule every stored email
            // does, so their account can always be read back.
            None => match Email::parse(&account.email) {
                Ok(email)
                    if account.proves_email()
                        && policy.unmatched(account) == Unmatched::NewPerson =>
                {
                    match self.make_person(account, &email, now).await? {
                        Some(id) => Some(id),
                        // A person with the account or the email was made meanwhile: by this
                        // account's own sign-in, or by an admin adding the email. Looking again
                        // finds the first, and, for Google, the second; it finds no one if
                        // another account holds the email.
                        None => self.find_person(account, now).await?,
                    }
                }
                Ok(_) | Err(_) => None,
            },
        };
        let Some(id) = found else {
            let email = account.email.clone();
            return Ok(if !account.proves_email() {
                SignIn::EmailNotProven { email }
            } else if self.email_held(&account.email, None).await? {
                SignIn::EmailHeld { email }
            } else {
                SignIn::NotInvited { email }
            });
        };
        let person = parse_row(&id, PersonId::parse, "a person's id")?;
        let Some(token) = self.start_session(&person, account, now).await? else {
            return Ok(SignIn::NotInvited {
                email: account.email.clone(),
            });
        };
        Ok(SignIn::SignedIn { token, person })
    }

    /// Whether a person other than `except` has `email`.
    async fn email_held(
        &self,
        email: &str,
        except: Option<&PersonId>,
    ) -> Result<bool, AccountsError> {
        sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT FROM people WHERE email = $1 AND id IS DISTINCT FROM $2)
               AS "held!""#,
            email,
            except.map(PersonId::as_str),
        )
        .fetch_one(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding who has an email",
        })
    }

    /// The id of the person `account` signs in, refreshing their name: found by the account in
    /// `person_identities`; or, for Google, by `people.google_subject`, where the build before
    /// schema 8 kept it and still reads it (a person that build linked while the two ran side by
    /// side gets their row here); or, for a Google account that proves its email, a person with
    /// that email who signs in with no account at all yet, linked by it, writing both.
    ///
    /// A person found by a GitHub account whose email is still one of its no-reply addresses gets
    /// the current one, which follows the account's login, unless someone else has it (an admin
    /// may have added a person by it), when they keep the one they have.
    ///
    /// None of them finds an erased person: the account's rows went with the erasure, and the
    /// lookup by account checks, on the person's row it writes, that they aren't erased, so one
    /// that waited for an erasure under way doesn't give the row its name back.
    async fn find_person(
        &self,
        account: &ProviderAccount,
        now: i64,
    ) -> Result<Option<String>, AccountsError> {
        let provider = account.provider.as_str();
        let name = account.name.as_deref();
        // `LIKE NULL` is never true, so only a GitHub account's no-reply address is rewritten.
        let noreply = match account.provider {
            SignInProvider::GitHub => Some(noreply_pattern(&account.subject)),
            SignInProvider::Google => None,
        };
        let known = sqlx::query_scalar!(
            "UPDATE people p SET name = COALESCE($3, p.name),
               email = CASE WHEN p.email LIKE $4
                 AND NOT EXISTS (SELECT FROM people o WHERE o.email = $5 AND o.id <> p.id)
                 THEN $5 ELSE p.email END
             FROM person_identities i
             WHERE i.provider = $1 AND i.subject = $2 AND p.id = i.person_id
               AND p.google_subject IS DISTINCT FROM $6 || p.id
             RETURNING p.id",
            provider,
            account.subject,
            name,
            noreply,
            account.email,
            ERASED_SUBJECT_PREFIX,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person by their account",
        })?;
        if known.is_some() {
            return Ok(known);
        }
        match account.provider {
            SignInProvider::GitHub => return Ok(None),
            SignInProvider::Google => {}
        }
        let healed = sqlx::query_scalar!(
            r#"WITH healed AS (
               UPDATE people SET name = COALESCE($3, name) WHERE google_subject = $2 RETURNING id
             ), recorded AS (
               INSERT INTO person_identities (provider, subject, person_id, created_at)
               SELECT $1, $2, id, $4 FROM healed ON CONFLICT DO NOTHING
             )
             SELECT id AS "id!" FROM healed"#,
            provider,
            account.subject,
            name,
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person by the Google account an older build linked",
        })?;
        if healed.is_some() {
            return Ok(healed);
        }
        if !account.proves_email() {
            return Ok(None);
        }
        // Only a person no account at all has claimed is linked by email, so another account with
        // the same email can't take over a person who signs in with one already.
        sqlx::query_scalar!(
            "WITH linked AS (
               UPDATE people SET google_subject = $2, name = COALESCE($3, name)
               WHERE email = $4 AND google_subject IS NULL
                 AND NOT EXISTS (SELECT FROM person_identities i WHERE i.person_id = people.id)
               RETURNING id
             )
             INSERT INTO person_identities (provider, subject, person_id, created_at)
             SELECT $1, $2, id, $5 FROM linked RETURNING person_id",
            provider,
            account.subject,
            name,
            account.email,
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "linking a person's Google account by their email",
        })
    }

    /// Makes a person from `account`, by `email`, with the account's name, in one transaction:
    /// their id, or `None`, having made no one, when a person already has the email or the
    /// account. Records no history. A Google account is written to `people.google_subject` too,
    /// for the build before schema 8.
    async fn make_person(
        &self,
        account: &ProviderAccount,
        email: &Email,
        now: i64,
    ) -> Result<Option<String>, AccountsError> {
        let google_subject = match account.provider {
            SignInProvider::Google => Some(account.subject.as_str()),
            SignInProvider::GitHub => None,
        };
        // In a statement of its own: the thread's generator isn't `Send`, so it can't be held
        // across an `await`.
        let candidate = new_person_id(&mut rand::rng());
        // Dropping the transaction on an error or a refusal rolls it back.
        let mut transaction = self.pool.begin().await.context(QuerySnafu {
            doing: "starting to make a person",
        })?;
        let made = sqlx::query_scalar!(
            "INSERT INTO people (id, email, name, google_subject, created_at)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING RETURNING id",
            candidate.as_str(),
            email.as_str(),
            account.name,
            google_subject,
            now,
        )
        .fetch_optional(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "making a person from their account",
        })?;
        let Some(id) = made else {
            return Ok(None);
        };
        let recorded = sqlx::query_scalar!(
            "INSERT INTO person_identities (provider, subject, person_id, created_at)
             VALUES ($1, $2, $3, $4) ON CONFLICT (provider, subject) DO NOTHING
             RETURNING person_id",
            account.provider.as_str(),
            account.subject,
            id,
            now,
        )
        .fetch_optional(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "recording a new person's account",
        })?;
        if recorded.is_none() {
            return Ok(None);
        }
        transaction.commit().await.context(QuerySnafu {
            doing: "making a person from their account",
        })?;
        Ok(Some(id))
    }

    /// Starts linking an account of `provider`'s to `person`, who is signed in: keeps them under
    /// the SHA-256 of the sign-in's `state` for [`SIGN_IN_SECONDS`]. [`Accounts::finish_link`]
    /// takes it back once the provider sends the person back.
    /// An erased person starts none, checked under a share of their row in the statement that
    /// writes, so the link they would finish is simply not there.
    pub async fn begin_link(
        &self,
        person: &PersonId,
        provider: SignInProvider,
        state: &str,
    ) -> Result<(), AccountsError> {
        let now = self.clock.now().get();
        sqlx::query!(
            "INSERT INTO identity_links (state_hash, person_id, provider, expires_at)
             SELECT $1, id, $3, $4 FROM people
             WHERE id = $2 AND google_subject IS DISTINCT FROM $5
             FOR KEY SHARE",
            sha256_hex(state),
            person.as_str(),
            provider.as_str(),
            now + i64::from(SIGN_IN_SECONDS) * 1000,
            erased_subject(person),
        )
        .execute(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "starting a link",
        })?;
        Ok(())
    }

    /// Finishes the link [`Accounts::begin_link`] started for this `state`, once, while it lasts:
    /// attaches `account` to the person who started it, in place of any account of the same
    /// provider they had linked before. Refused, leaving the person's links as they were, when
    /// the policy doesn't [`admit`](SignInPolicy::admit) the account, when someone else has
    /// linked it, or when someone else has its email. A Google account is written to
    /// `people.google_subject` too, for the build before schema 8.
    pub async fn finish_link(
        &self,
        account: &ProviderAccount,
        state: &str,
        policy: &dyn SignInPolicy,
    ) -> Result<Link, AccountsError> {
        let now = self.clock.now().get();
        let provider = account.provider.as_str();
        // The statement that reads the link deletes it, so it finishes once.
        let started = sqlx::query_scalar!(
            "DELETE FROM identity_links WHERE state_hash = $1 AND provider = $2 AND expires_at > $3
             RETURNING person_id",
            sha256_hex(state),
            provider,
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a link",
        })?;
        let Some(id) = started else {
            return Ok(Link::Expired);
        };
        let person = parse_row(&id, PersonId::parse, "a link's person")?;
        if let Admission::Refuse { reason } = policy.admit(account) {
            return Ok(Link::NotAdmitted { reason });
        }
        // Dropping the transaction on an error or a refusal rolls it back.
        let mut transaction = self.pool.begin().await.context(QuerySnafu {
            doing: "starting to link an account",
        })?;
        // One link of a person's at a time, so a second, of the same provider, sees the first's
        // row and replaces it, rather than colliding with it. `NO KEY` leaves sessions and
        // sign-ins, which only reference the person, free to go on. A person erased since the
        // link started links nothing: the hold waits for an erasure under way, then, finding the
        // row erased, holds nothing, and the link is as gone as the erasure left it.
        let held = sqlx::query!(
            "SELECT id FROM people WHERE id = $1 AND google_subject IS DISTINCT FROM $2
             FOR NO KEY UPDATE",
            person.as_str(),
            erased_subject(&person),
        )
        .fetch_optional(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "holding a person while linking",
        })?;
        if held.is_none() {
            return Ok(Link::Expired);
        }
        sqlx::query!(
            "DELETE FROM person_identities WHERE person_id = $1 AND provider = $2 AND subject <> $3",
            person.as_str(),
            provider,
            account.subject,
        )
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "replacing a person's linked account",
        })?;
        // The account's own row decides: it is this person's (linked again, or just now), or
        // another's, whose it stays.
        let holder = sqlx::query_scalar!(
            "WITH added AS (
               INSERT INTO person_identities (provider, subject, person_id, created_at)
               VALUES ($1, $2, $3, $4) ON CONFLICT (provider, subject) DO NOTHING
               RETURNING person_id
             )
             SELECT person_id AS \"person_id!\" FROM added
             UNION ALL
             SELECT person_id FROM person_identities WHERE provider = $1 AND subject = $2",
            provider,
            account.subject,
            person.as_str(),
            now,
        )
        .fetch_optional(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "linking an account",
        })?;
        // No holder at all is another link of the same account committing between this
        // statement's start and its insert: someone else's, as far as this one can tell.
        if holder.as_deref() != Some(person.as_str()) {
            return Ok(Link::LinkedElsewhere);
        }
        match account.provider {
            SignInProvider::Google => {
                // An email someone else has is theirs, whatever account they sign in with: an
                // account that proves the email is that person's, and one that doesn't claims
                // an address that isn't its holder's. Read in the transaction, which holds the
                // account's row. An account whose email no one has may be linked without proving
                // it, since from then on it is found by its subject, and linking never changes
                // the person's email. (GitHub skips this: its no-reply address is the account's
                // own.)
                let held = sqlx::query_scalar!(
                    r#"SELECT EXISTS (SELECT FROM people WHERE email = $1 AND id <> $2) AS "held!""#,
                    account.email,
                    person.as_str(),
                )
                .fetch_one(&mut *transaction)
                .await
                .context(QuerySnafu {
                    doing: "finding who has an email",
                })?;
                if held {
                    return Ok(Link::EmailHeld);
                }
                // Another person whose `google_subject` an older build wrote, and who has no row
                // yet, holds the account too.
                let written = sqlx::query_scalar!(
                    "UPDATE people SET google_subject = $1 WHERE id = $2
                       AND NOT EXISTS (SELECT FROM people WHERE google_subject = $1 AND id <> $2)
                     RETURNING id",
                    account.subject,
                    person.as_str(),
                )
                .fetch_optional(&mut *transaction)
                .await
                .context(QuerySnafu {
                    doing: "writing a person's Google account",
                })?;
                if written.is_none() {
                    return Ok(Link::LinkedElsewhere);
                }
            }
            SignInProvider::GitHub => {}
        }
        transaction.commit().await.context(QuerySnafu {
            doing: "linking an account",
        })?;
        Ok(Link::Linked { person })
    }

    /// A new session for `person`, signed in with `account`, at `now`: `None`, starting none, if
    /// the person is erased. That is checked under a share of their row in the statement that
    /// writes, so a sign-in that found the person before an erasure under way waits for it, then
    /// finds no one ([`crate::ending::erase_person`]).
    async fn start_session(
        &self,
        person: &PersonId,
        account: &ProviderAccount,
        now: i64,
    ) -> Result<Option<Token>, AccountsError> {
        let token = fresh(TokenKind::Session);
        let started = sqlx::query!(
            "INSERT INTO sessions
               (hash, person_id, created_at, expires_at, provider, email, hosted_domain)
             SELECT $1, id, $3, $4, $5, $6, $7 FROM people
             WHERE id = $2 AND google_subject IS DISTINCT FROM $8
             FOR KEY SHARE",
            token.hash(),
            person.as_str(),
            now,
            now + SESSION_LIFETIME_MS,
            account.provider.as_str(),
            account.email,
            account.hosted_domain,
            erased_subject(person),
        )
        .execute(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "starting a session",
        })?;
        Ok((started.rows_affected() == 1).then_some(token))
    }

    /// The person a session token signs in, when they signed in, and what the provider said
    /// then (which provider, the email, the hosted domain), while the session lasts (§6.4).
    pub async fn session(&self, token: &str) -> Result<Option<Session>, AccountsError> {
        self.session_by_hash(&sha256_hex(token)).await
    }

    /// The live session whose token's SHA-256 is `hash`, as [`Self::session`] finds it by its
    /// token: for Slack's callback, which finishes a channel's addition as the session that
    /// started it.
    pub async fn session_by_hash(&self, hash: &str) -> Result<Option<Session>, AccountsError> {
        let now = self.clock.now().get();
        let found = sqlx::query!(
            "SELECT person_id, created_at, provider, email, hosted_domain FROM sessions
             WHERE hash = $1 AND expires_at > $2",
            hash,
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a session",
        })?;
        found
            .map(|row| {
                Ok(Session {
                    person: parse_row(&row.person_id, PersonId::parse, "a session's person")?,
                    created_at: parse_time(row.created_at, "a session's start")?,
                    provider: row.provider.as_deref().and_then(SignInProvider::parse),
                    email: row.email,
                    hosted_domain: row.hosted_domain,
                })
            })
            .transpose()
    }

    /// The person with this id, if there is one.
    pub async fn person(&self, id: &PersonId) -> Result<Option<Person>, AccountsError> {
        let row = sqlx::query!(
            "SELECT id, email, name FROM people WHERE id = $1",
            id.as_str(),
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person",
        })?;
        row.map(|row| person_of(&row.id, &row.email, row.name))
            .transpose()
    }

    /// The person with this email as it is on file, if there is one. No stored email holds capitals,
    /// so give it in lower case. It may be older than [`Email`]'s rule.
    pub async fn person_by_email(&self, email: &str) -> Result<Option<Person>, AccountsError> {
        let row = sqlx::query!("SELECT id, email, name FROM people WHERE email = $1", email,)
            .fetch_optional(&self.pool)
            .await
            .context(QuerySnafu {
                doing: "finding a person by their email",
            })?;
        row.map(|row| person_of(&row.id, &row.email, row.name))
            .transpose()
    }

    /// Ends a session (§6.5).
    pub async fn sign_out(&self, token: &str) -> Result<(), AccountsError> {
        sqlx::query!("DELETE FROM sessions WHERE hash = $1", sha256_hex(token))
            .execute(&self.pool)
            .await
            .context(QuerySnafu {
                doing: "ending a session",
            })?;
        Ok(())
    }

    /// The person and the organizations they are in, with their role in each (§6.6). A person
    /// who no longer exists is [`AccountsError::PersonMissing`].
    pub async fn account(&self, person: &PersonId) -> Result<Account, AccountsError> {
        let row = sqlx::query!(
            "SELECT id, email, name FROM people WHERE id = $1",
            person.as_str(),
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person",
        })?
        .ok_or_else(|| AccountsError::PersonMissing {
            person: person.clone(),
        })?;
        let providers = sqlx::query_scalar!(
            "SELECT provider FROM person_identities WHERE person_id = $1",
            person.as_str(),
        )
        .fetch_all(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding how a person signs in",
        })?;
        let mut providers = providers
            .iter()
            .map(|name| {
                SignInProvider::parse(name).ok_or_else(|| AccountsError::InvalidRow {
                    what: "a person's provider",
                    message: format!("{name:?} is not a provider: use google or github"),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        providers.sort_unstable();
        let found = AccountPerson {
            id: parse_row(&row.id, PersonId::parse, "a person's id")?,
            email: row.email,
            name: row.name,
            providers,
        };
        // The order is the database's: `tenants.name` sorts by the database's own collation,
        // which orders names as people read them, so it stays in SQL rather than in Rust's byte
        // order.
        let rows = sqlx::query!(
            "SELECT t.id, t.name, m.role FROM memberships m JOIN tenants t ON t.id = m.tenant_id
             WHERE m.person_id = $1 ORDER BY t.name, t.id",
            person.as_str(),
        )
        .fetch_all(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person's organizations",
        })?;
        let organizations = rows
            .into_iter()
            .map(|row| {
                Ok(AccountOrganization {
                    id: parse_row(&row.id, TenantId::parse, "an organization's id")?,
                    name: parse_row(&row.name, OrganizationName::parse, "an organization's name")?,
                    role: parse_role(&row.role)?,
                })
            })
            .collect::<Result<_, AccountsError>>()?;
        Ok(Account {
            person: found,
            organizations,
        })
    }

    /// The GitHub account a person linked, by GitHub's numeric id (its subject), if they have
    /// linked one: the account a GitHub App connection checks owns the installation.
    pub async fn github_subject(&self, person: &PersonId) -> Result<Option<String>, AccountsError> {
        sqlx::query_scalar!(
            "SELECT subject FROM person_identities WHERE person_id = $1 AND provider = 'github'",
            person.as_str(),
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person's GitHub account",
        })
    }

    /// Registers an agent's client (§6.7), which is cleared if it goes unused ([`crate::clearing`]).
    /// The name and redirect URIs are checked by the caller, and how often agents register is bounded
    /// by it.
    pub async fn register_client(
        &self,
        name: &str,
        redirect_uris: &[String],
    ) -> Result<OAuthClient, AccountsError> {
        let now = self.clock.now().get();
        let id = new_client_id(&mut rand::rng());
        sqlx::query!(
            "INSERT INTO oauth_clients (id, name, redirect_uris, created_at) VALUES ($1, $2, $3, $4)",
            id,
            name,
            Json(redirect_uris) as _,
            now,
        )
        .execute(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "registering a client",
        })?;
        Ok(OAuthClient {
            id,
            name: name.to_owned(),
            redirect_uris: redirect_uris.to_vec(),
        })
    }

    /// A registered client, by id (§6.8).
    pub async fn client(&self, id: &str) -> Result<Option<OAuthClient>, AccountsError> {
        let row = sqlx::query!(
            r#"SELECT id, name, redirect_uris AS "redirect_uris: Json<Vec<String>>"
               FROM oauth_clients WHERE id = $1"#,
            id,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a client",
        })?;
        Ok(row.map(|row| OAuthClient {
            id: row.id,
            name: row.name,
            redirect_uris: row.redirect_uris.0,
        }))
    }

    /// Issues a code, good once for two minutes, if the person is in the organization (§6.9), which
    /// lets the agent in: it is no longer unused ([`crate::clearing`]). Of a person's codes there,
    /// only the newest [`MAX_GRANTS_PER_MEMBER`] are kept.
    pub async fn issue_code(&self, request: &CodeRequest) -> Result<Option<Token>, AccountsError> {
        let now = self.clock.now().get();
        let code = fresh(TokenKind::Code);
        // The statement that writes the code locks the membership, so no removal can land between
        // the two. It locks it before the codes it drops, as a removal does, and skips a code
        // another call holds, so it never waits while it holds one.
        let issued = sqlx::query_scalar!(
            "WITH member AS (
               SELECT tenant_id, person_id FROM memberships
               WHERE tenant_id = $3 AND person_id = $4 FOR KEY SHARE
             ), dropped AS (
               DELETE FROM oauth_codes WHERE hash IN (
                 SELECT hash FROM oauth_codes WHERE hash IN (
                   SELECT hash FROM member JOIN oauth_codes USING (tenant_id, person_id)
                   ORDER BY expires_at DESC, hash OFFSET $8
                 ) FOR UPDATE SKIP LOCKED
               )
             ), used AS (
               UPDATE oauth_clients SET unused_since = NULL
               WHERE id = $2 AND unused_since IS NOT NULL AND EXISTS (SELECT 1 FROM member)
             )
             INSERT INTO oauth_codes
               (hash, client_id, tenant_id, person_id, redirect_uri, code_challenge, expires_at)
             SELECT $1, $2, tenant_id, person_id, $5, $6, $7 FROM member
             RETURNING hash",
            code.hash(),
            request.client,
            request.tenant.as_str(),
            request.person.as_str(),
            request.redirect_uri,
            request.code_challenge,
            now + CODE_LIFETIME_MS,
            // With the new one, as many as are kept.
            MAX_GRANTS_PER_MEMBER - 1,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "issuing a code",
        })?;
        Ok(issued.map(|_| code))
    }

    /// Redeems a code, once, while it lasts (§6.10).
    pub async fn redeem_code(&self, code: &str) -> Result<Option<RedeemedCode>, AccountsError> {
        let now = self.clock.now().get();
        // The statement that reads the code deletes it, so two redemptions at once can't both
        // find it. An expired code is left for the next clearing.
        let row = sqlx::query!(
            "DELETE FROM oauth_codes WHERE hash = $1 AND expires_at > $2
             RETURNING client_id, tenant_id, person_id, redirect_uri, code_challenge",
            sha256_hex(code),
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "redeeming a code",
        })?;
        row.map(|row| {
            Ok(RedeemedCode {
                client: row.client_id,
                tenant: parse_row(&row.tenant_id, TenantId::parse, "a code's organization")?,
                person: parse_row(&row.person_id, PersonId::parse, "a code's person")?,
                redirect_uri: row.redirect_uri,
                code_challenge: row.code_challenge,
            })
        })
        .transpose()
    }

    /// Grants an agent tokens, if the person is still in the organization (§6.11). Of a person's
    /// grants there, only the [`MAX_GRANTS_PER_MEMBER`] renewed last are kept, this one among them.
    /// Calls at once don't see each other's, so together they may leave as many more as there are of
    /// them, which the next one drops.
    pub async fn grant(
        &self,
        request: &GrantRequest,
    ) -> Result<Option<AgentTokens>, AccountsError> {
        let now = self.clock.now().get();
        let tokens = AgentTokens::fresh();
        let id = new_grant_id(&mut rand::rng());
        // It locks the membership, then drops grants, as `issue_code` does codes.
        let granted = sqlx::query_scalar!(
            "WITH member AS (
               SELECT tenant_id, person_id FROM memberships
               WHERE tenant_id = $3 AND person_id = $4 FOR KEY SHARE
             ), dropped AS (
               DELETE FROM oauth_grants WHERE id IN (
                 SELECT id FROM oauth_grants WHERE id IN (
                   SELECT id FROM member JOIN oauth_grants USING (tenant_id, person_id)
                   ORDER BY expires_at DESC, id OFFSET $10
                 ) FOR UPDATE SKIP LOCKED
               )
             )
             INSERT INTO oauth_grants (id, client_id, tenant_id, person_id, access_hash,
               access_expires_at, refresh_hash, expires_at, created_at)
             SELECT $1, $2, tenant_id, person_id, $5, $6, $7, $8, $9 FROM member
             RETURNING id",
            id.as_str(),
            request.client,
            request.tenant.as_str(),
            request.person.as_str(),
            tokens.access_token.hash(),
            now + ACCESS_LIFETIME_MS,
            tokens.refresh_token.hash(),
            now + GRANT_LIFETIME_MS,
            now,
            // With the new one, as many as are kept.
            MAX_GRANTS_PER_MEMBER - 1,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "granting an agent tokens",
        })?;
        Ok(granted.map(|_| tokens))
    }

    /// Replaces a grant's tokens for its current refresh token presented by its client. A
    /// replaced refresh token presented again ends its grant (§6.12).
    pub async fn refresh(
        &self,
        refresh_token: &str,
        client: &str,
    ) -> Result<Option<AgentTokens>, AccountsError> {
        let now = self.clock.now().get();
        let presented = sha256_hex(refresh_token);
        let tokens = AgentTokens::fresh();
        // `previous_refresh_hash = refresh_hash` takes the row's value from before the update:
        // the token being replaced.
        let refreshed = sqlx::query_scalar!(
            "UPDATE oauth_grants
             SET access_hash = $3, access_expires_at = $4, refresh_hash = $5, expires_at = $6,
               previous_refresh_hash = refresh_hash
             WHERE refresh_hash = $1 AND client_id = $2 AND expires_at > $7
             RETURNING id",
            presented,
            client,
            tokens.access_token.hash(),
            now + ACCESS_LIFETIME_MS,
            tokens.refresh_token.hash(),
            now + GRANT_LIFETIME_MS,
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "refreshing a grant",
        })?;
        if refreshed.is_some() {
            return Ok(Some(tokens));
        }
        // A refresh token presented again after it was replaced means two parties hold it, one
        // of them not the agent, so the grant ends, whoever presents it (RFC 9700, 4.14.2).
        sqlx::query!(
            "DELETE FROM oauth_grants WHERE previous_refresh_hash = $1",
            presented,
        )
        .execute(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "ending a grant whose replaced refresh token came back",
        })?;
        Ok(None)
    }

    /// Who an access token acts as, and which agent holds it, while it lasts (§6.13).
    pub async fn agent(&self, access_token: &str) -> Result<Option<Agent>, AccountsError> {
        let now = self.clock.now().get();
        // The grant's own expiry isn't checked: the access token always expires first.
        let row = sqlx::query!(
            "SELECT g.person_id, g.tenant_id, g.client_id, c.name AS client_name
             FROM oauth_grants g JOIN oauth_clients c ON c.id = g.client_id
             WHERE g.access_hash = $1 AND g.access_expires_at > $2",
            sha256_hex(access_token),
            now,
        )
        .fetch_optional(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding an agent's grant",
        })?;
        row.map(|row| {
            Ok(Agent {
                person: parse_row(&row.person_id, PersonId::parse, "a grant's person")?,
                tenant: parse_row(&row.tenant_id, TenantId::parse, "a grant's organization")?,
                client: row.client_id,
                name: row.client_name,
            })
        })
        .transpose()
    }

    /// The agents a person has connected and that still last, in every organization, the most
    /// recently connected first: the newest [`MAX_LISTED_AGENTS`].
    pub async fn connected_agents(
        &self,
        person: &PersonId,
    ) -> Result<Vec<ConnectedAgent>, AccountsError> {
        let now = self.clock.now().get();
        // From the person's memberships, since every grant is one's, so each step reads by an
        // index (`memberships_by_person`, then `oauth_grants_by_membership`).
        let rows = sqlx::query!(
            "SELECT g.id, c.name AS agent, t.id AS tenant_id, t.name AS tenant_name,
               g.created_at, g.expires_at
             FROM memberships m
             JOIN oauth_grants g ON g.tenant_id = m.tenant_id AND g.person_id = m.person_id
             JOIN oauth_clients c ON c.id = g.client_id
             JOIN tenants t ON t.id = m.tenant_id
             WHERE m.person_id = $1 AND g.expires_at > $2
             ORDER BY g.created_at DESC, g.id LIMIT $3",
            person.as_str(),
            now,
            MAX_LISTED_AGENTS,
        )
        .fetch_all(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "finding a person's agents",
        })?;
        rows.into_iter()
            .map(|row| {
                Ok(ConnectedAgent {
                    id: parse_row(&row.id, GrantId::parse, "a grant's id")?,
                    name: row.agent,
                    organization: AgentOrganization {
                        id: parse_row(&row.tenant_id, TenantId::parse, "an organization's id")?,
                        name: parse_row(
                            &row.tenant_name,
                            OrganizationName::parse,
                            "an organization's name",
                        )?,
                    },
                    created_at: parse_time(row.created_at, "a grant's start")?,
                    expires_at: parse_time(row.expires_at, "a grant's end")?,
                })
            })
            .collect()
    }

    /// Disconnects one of a person's agents: deletes its grant, so its access and refresh tokens
    /// stop working at once. `false` when the person has no such agent that still lasts, which
    /// includes another person's.
    pub async fn disconnect_agent(
        &self,
        person: &PersonId,
        grant: &GrantId,
    ) -> Result<bool, AccountsError> {
        let now = self.clock.now().get();
        let deleted = sqlx::query!(
            "DELETE FROM oauth_grants WHERE id = $1 AND person_id = $2 AND expires_at > $3",
            grant.as_str(),
            person.as_str(),
            now,
        )
        .execute(&self.pool)
        .await
        .context(QuerySnafu {
            doing: "disconnecting an agent",
        })?;
        Ok(deleted.rows_affected() == 1)
    }
}

impl AgentTokens {
    /// New access and refresh tokens.
    fn fresh() -> Self {
        Self {
            access_token: fresh(TokenKind::Access),
            refresh_token: fresh(TokenKind::Refresh),
            expires_in: ACCESS_LIFETIME_SECONDS,
        }
    }
}

/// Forgets how `person` signs in, on the caller's connection, for their erasure
/// ([`crate::ending::erase_person`]): deletes the links they started and haven't finished, then
/// every provider account linked to them, and answers how many accounts. No sign-in finds them
/// by an account after this commits, and no link of theirs finishes.
pub(crate) async fn forget_accounts(
    connection: &mut PgConnection,
    person: &PersonId,
) -> Result<u64, AccountsError> {
    sqlx::query!(
        "DELETE FROM identity_links WHERE person_id = $1",
        person.as_str()
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "ending a person's links in progress",
    })?;
    let accounts = sqlx::query!(
        "DELETE FROM person_identities WHERE person_id = $1",
        person.as_str()
    )
    .execute(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "forgetting a person's accounts",
    })?
    .rows_affected();
    Ok(accounts)
}

/// The person with `email`, made with no name if no person has it, at `now`, on the caller's
/// connection, holding their row until the caller's transaction ends. The caller lowercases the
/// email before parsing it, as an [`Email`] holds no capitals.
///
/// A person found is locked, not only read, so a membership the caller then adds can't land on a
/// person being erased: the erasure's update waits for the caller to commit, then sees the
/// membership and refuses; or, if the erasure updated first, this waits for it, and once it
/// commits the email is no one's, so this makes a new person with it ([`crate::ending`]).
pub async fn find_or_make_person(
    connection: &mut PgConnection,
    email: &Email,
    now: Timestamp,
) -> Result<PersonId, AccountsError> {
    // In a statement of its own: the thread's generator isn't `Send`, so it can't be held
    // across the insert's `await`.
    let candidate = new_person_id(&mut rand::rng());
    // The update changes nothing: it is there so the statement locks and returns the person who
    // already has the email, as adding a member does.
    let id = sqlx::query_scalar!(
        "INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, NULL, $3)
         ON CONFLICT (email) DO UPDATE SET name = people.name RETURNING id",
        candidate.as_str(),
        email.as_str(),
        now.get(),
    )
    .fetch_one(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "finding or making a person by their email",
    })?;
    parse_row(&id, PersonId::parse, "a person's id")
}

/// The person who signs in with the GitHub `account`, made from it if no one does, on the
/// caller's connection, holding their row until the caller's transaction ends: an admin adding a
/// person by their GitHub account, which GitHub found by its login just before.
///
/// A person found by the account keeps their own name and email; sign-in refreshes both. A person
/// made gets the account's no-reply address, its name, and the account itself
/// (`person_identities`), so the account's first sign-in finds them, under any policy: the admin
/// named the account, GitHub vouched that it is the one with that login, and a GitHub account is
/// only ever trusted for itself. A person with no account at all whom an admin added by the same
/// no-reply address gets the account too: that address is GitHub's for this account alone.
///
/// The person's row is written, not only read, by whichever statement finds them, so a
/// membership the caller then adds can't land on a person being erased, as with
/// [`find_or_make_person`]; and the lookup by the account skips an erased person, as sign-in does.
pub async fn find_or_make_github_person(
    connection: &mut PgConnection,
    account: &GitHubAccount,
    now: Timestamp,
) -> Result<Person, AccountsError> {
    let email = parse_row(
        &account.email(),
        Email::parse,
        "a GitHub account's no-reply address",
    )?;
    let github = SignInProvider::GitHub.as_str();
    // In a statement of its own: the thread's generator isn't `Send`.
    let candidate = new_person_id(&mut rand::rng());
    // A second look finds a person another call made or attached the account to meanwhile, which
    // the first insert's `ON CONFLICT DO NOTHING` neither waits for nor sees.
    for _ in 0..2 {
        let found = sqlx::query!(
            "UPDATE people p SET name = p.name
             FROM person_identities i
             WHERE i.provider = $1 AND i.subject = $2 AND p.id = i.person_id
               AND p.google_subject IS DISTINCT FROM $3 || p.id
             RETURNING p.id, p.email, p.name",
            github,
            account.subject,
            ERASED_SUBJECT_PREFIX,
        )
        .fetch_optional(&mut *connection)
        .await
        .context(QuerySnafu {
            doing: "finding a person by their GitHub account",
        })?;
        if let Some(row) = found {
            return person_of(&row.id, &row.email, row.name);
        }
        // The update on a conflict only keeps the name a person has; it is there so the
        // statement returns, and locks, the person who already has the address.
        let made = sqlx::query!(
            r#"WITH person AS (
                 INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (email) DO UPDATE SET name = COALESCE(people.name, EXCLUDED.name)
                 RETURNING id, email, name
               ), recorded AS (
                 INSERT INTO person_identities (provider, subject, person_id, created_at)
                 SELECT $5, $6, id, $4 FROM person ON CONFLICT DO NOTHING RETURNING person_id
               )
               SELECT person.id AS "id!", person.email AS "email!", person.name
               FROM person JOIN recorded ON recorded.person_id = person.id"#,
            candidate.as_str(),
            email.as_str(),
            account.name,
            now.get(),
            github,
            account.subject,
        )
        .fetch_optional(&mut *connection)
        .await
        .context(QuerySnafu {
            doing: "making a person from their GitHub account",
        })?;
        if let Some(row) = made {
            return person_of(&row.id, &row.email, row.name);
        }
    }
    GitHubAccountUnattachedSnafu {
        subject: account.subject.clone(),
    }
    .fail()
}

/// Makes the organization `id` with `admin` as its one admin, given `defaults`, in the caller's
/// transaction, so the organization, its admin's membership, and its defaults commit or roll back
/// with whatever else the caller wrote there, such as the admin's person (§6.14). Its history
/// starts with each revision's meters, then prices, in order, made by Tidegate itself
/// ([`ActorLabel::tidegate`]) at `now`, and it records that it has had every one of them, so
/// [`give_defaults`] gives it only revisions appended later. Callers pass
/// [`tidegate_domain::defaults::revisions`], what every organization has, or none, for an
/// organization that starts empty; each revision's ids must be unique. `admin` must be a person,
/// made in this transaction or before it, and not erased: the membership is written only while
/// they aren't, checked under a share of their row in the statement that writes it, so it waits
/// for an erasure under way and then writes nothing ([`AccountsError::AdminErased`]). An
/// organization that already has `id`, one made by a transaction that committed first included,
/// is left as it is ([`AccountsError::OrganizationExists`]).
pub async fn create_organization(
    transaction: &mut Transaction<'_, Postgres>,
    id: &TenantId,
    name: &OrganizationName,
    admin: &PersonId,
    defaults: &[Revision],
    now: Timestamp,
) -> Result<(), AccountsError> {
    let made = sqlx::query!(
        // One admin, the one added below; no change in its history yet.
        "INSERT INTO tenants (id, name, admins, last_change, defaults) VALUES ($1, $2, 1, 0, $3)
         ON CONFLICT (id) DO NOTHING",
        id.as_str(),
        name.as_str(),
        revision_count(defaults),
    )
    .execute(&mut **transaction)
    .await
    .context(QuerySnafu {
        doing: "making an organization",
    })?;
    if made.rows_affected() == 0 {
        return OrganizationExistsSnafu {
            organization: id.clone(),
        }
        .fail();
    }
    let added = sqlx::query!(
        "INSERT INTO memberships (tenant_id, person_id, role)
         SELECT $1, id, 'admin' FROM people
         WHERE id = $2 AND google_subject IS DISTINCT FROM $3
         FOR KEY SHARE",
        id.as_str(),
        admin.as_str(),
        erased_subject(admin),
    )
    .execute(&mut **transaction)
    .await
    .context(QuerySnafu {
        doing: "making an organization's admin",
    })?;
    if added.rows_affected() == 0 {
        return Err(AccountsError::AdminErased {
            person: admin.clone(),
        });
    }
    let mut ledger = Ledger::new(transaction, id.clone(), now);
    for revision in defaults {
        ledger
            .give_defaults(revision)
            .await
            .context(DefaultsSnafu)?;
    }
    ledger
        .write_history(&Actor::deployment(ActorLabel::tidegate()))
        .await
        .context(DefaultsSnafu)?;
    Ok(())
}

/// Gives every organization, but a purged one, each revision of `defaults` it hasn't had, in
/// order, at `now`, recorded in its history as made by Tidegate itself
/// ([`ActorLabel::tidegate`]), and returns how many organizations it gave any. `tidegate migrate`
/// runs it after the schema's migrations, so appending a revision reaches every organization
/// with the next deploy (DESIGN.md, "Model"). Each organization is its own transaction, which
/// first takes its `tenants` row (`FOR NO KEY UPDATE`, which reservations never wait on) and
/// reads how many revisions it has had under it, so runs that overlap, as two replicas'
/// migrations can, give each revision once. A failure leaves the organizations given so far
/// given; running it again gives the rest.
pub async fn give_defaults(
    pool: &PgPool,
    defaults: &[Revision],
    now: Timestamp,
) -> Result<u64, AccountsError> {
    let latest = revision_count(defaults);
    let behind = sqlx::query_scalar!(
        "SELECT id FROM tenants WHERE defaults < $1 AND purged_at IS NULL ORDER BY id",
        latest,
    )
    .fetch_all(pool)
    .await
    .context(QuerySnafu {
        doing: "finding the organizations behind on the defaults",
    })?;
    let mut given = 0;
    for tenant in behind {
        let tenant = parse_row(&tenant, TenantId::parse, "an organization's id")?;
        let mut transaction = pool.begin().await.context(QuerySnafu {
            doing: "beginning to give an organization the defaults",
        })?;
        let had = sqlx::query_scalar!(
            "SELECT defaults FROM tenants WHERE id = $1 AND purged_at IS NULL
             FOR NO KEY UPDATE",
            tenant.as_str(),
        )
        .fetch_optional(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "reading how many revisions of the defaults an organization has had",
        })?;
        // Another run gave it the rest meanwhile, or its purge began.
        let Some(had) = had.filter(|had| *had < latest) else {
            continue;
        };
        let mut ledger = Ledger::new(&mut transaction, tenant.clone(), now);
        for revision in defaults.iter().skip(usize::try_from(had).unwrap_or(0)) {
            ledger
                .give_defaults(revision)
                .await
                .context(DefaultsSnafu)?;
        }
        ledger
            .write_history(&Actor::deployment(ActorLabel::tidegate()))
            .await
            .context(DefaultsSnafu)?;
        sqlx::query!(
            "UPDATE tenants SET defaults = $2 WHERE id = $1",
            tenant.as_str(),
            latest,
        )
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "recording the revisions of the defaults an organization has had",
        })?;
        transaction.commit().await.context(QuerySnafu {
            doing: "committing an organization's defaults",
        })?;
        given += 1;
    }
    Ok(given)
}

/// How many revisions `defaults` holds, as `tenants.defaults` counts them. The list is a few
/// revisions long, nowhere near `i32::MAX`.
fn revision_count(defaults: &[Revision]) -> i32 {
    i32::try_from(defaults.len()).unwrap_or(i32::MAX)
}

/// A new token of this kind, from the thread's secure generator. The generator isn't `Send`, so
/// it is dropped here, before any `await`.
fn fresh(kind: TokenKind) -> Token {
    new_token(kind, &mut rand::rng())
}

/// A value read from a row, parsed by its value rule: a row that breaks it is a fault.
pub(crate) fn parse_row<T>(
    value: &str,
    parse: impl FnOnce(&str) -> Result<T, InvalidValue>,
    what: &'static str,
) -> Result<T, AccountsError> {
    parse(value).map_err(|invalid| AccountsError::InvalidRow {
        what,
        message: invalid.message().to_owned(),
    })
}

/// A person from their row's columns.
pub(crate) fn person_of(
    id: &str,
    email: &str,
    name: Option<String>,
) -> Result<Person, AccountsError> {
    Ok(Person {
        id: parse_row(id, PersonId::parse, "a person's id")?,
        email: email.to_owned(),
        name,
    })
}

/// A time read from a row, which must be a [`Timestamp`]: one that isn't is a fault.
pub(crate) fn parse_time(value: i64, what: &'static str) -> Result<Timestamp, AccountsError> {
    Timestamp::try_from(value).map_err(|invalid| AccountsError::InvalidRow {
        what,
        message: invalid.message().to_owned(),
    })
}

/// A membership's role, as the table spells it.
fn parse_role(role: &str) -> Result<PersonRole, AccountsError> {
    match role {
        "admin" => Ok(PersonRole::Admin),
        "member" => Ok(PersonRole::Member),
        other => Err(AccountsError::InvalidRow {
            what: "a membership's role",
            message: format!("{other:?} is not a role: use admin or member"),
        }),
    }
}
