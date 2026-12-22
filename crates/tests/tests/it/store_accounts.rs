//! People, sessions, and agents' OAuth state in Postgres, on a test clock.

use std::time::Duration;

use sqlx::PgPool;
use tidegate_domain::credentials::{
    ACCESS_LIFETIME_MS, CLIENT_LIFETIME_MS, CODE_LIFETIME_MS, GRANT_LIFETIME_MS,
    MAX_GRANTS_PER_MEMBER, MAX_LISTED_AGENTS, SESSION_LIFETIME_MS, new_organization_id,
};
use tidegate_domain::defaults::{Revision, revisions};
use tidegate_domain::ids::{ActorLabel, Email, OrganizationName, PersonId, TenantId};
use tidegate_domain::model::{
    Account, AccountOrganization, AccountPerson, Actor, Change, ConnectedAgent, PersonRole,
    SignInProvider,
};
use tidegate_domain::num::Timestamp;
use tidegate_domain::oauth::OAuthClient;
use tidegate_domain::policy::{Closed, Joining, ProviderAccount, SignInPolicy, Unmatched};
use tidegate_store::accounts::{
    Accounts, AccountsError, Agent, CodeRequest, GrantRequest, Link, RedeemedCode, Session, SignIn,
    create_organization, find_or_make_person, give_defaults,
};
use tidegate_store::clearing::clear;
use tidegate_store::clock::Clock;

use crate::store_ledger_fixture::{TestClock, wait_for_a_lock_wait};
use crate::support::TestDatabase;

/// 2026-12-01T00:00Z, where each test's clock starts.
fn start() -> i64 {
    "2026-12-01T00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond()
}

/// A database of the test's own, and the accounts in it on a clock the test sets.
struct Fixture {
    database: TestDatabase,
    clock: TestClock,
    accounts: Accounts,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        let clock = TestClock::default();
        clock.set(start());
        let accounts = Accounts::new(database.pool.clone(), Clock::new(clock.clone()));
        Self {
            database,
            clock,
            accounts,
        }
    }

    fn pool(&self) -> &PgPool {
        &self.database.pool
    }

    fn set_time(&self, at: i64) {
        self.clock.set(at);
    }

    fn advance(&self, by: i64) {
        self.clock.advance(by);
    }
}

/// The people every test organization has: its admin, and a member who only reads.
fn admin() -> PersonId {
    PersonId::parse("user_admin").unwrap()
}

fn member() -> PersonId {
    PersonId::parse("user_member").unwrap()
}

/// An organization named `Test` with [`admin`] and [`member`] in it.
async fn new_organization(pool: &PgPool, id: &str) -> TenantId {
    sqlx::query("INSERT INTO tenants (id, name, admins, last_change) VALUES ($1, 'Test', 1, 0)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    for (person, role, name) in [
        ("user_admin", "admin", "Ada Admin"),
        ("user_member", "member", "Max Member"),
    ] {
        sqlx::query(
            "INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, $3, 0)
             ON CONFLICT DO NOTHING",
        )
        .bind(person)
        .bind(format!("{role}@example.test"))
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(person)
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
    }
    TenantId::parse(id).unwrap()
}

/// An organization with a person added by `email`, who has not signed in yet, as adding a
/// member leaves them: a person with no name and no Google account, and their membership.
async fn invited(pool: &PgPool, email: &str, role: &str) -> (TenantId, PersonId) {
    let tenant = new_organization(pool, "org_invited").await;
    let person = PersonId::parse("user_invited").unwrap();
    sqlx::query("INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, NULL, 0)")
        .bind(person.as_str())
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, $2, $3)")
        .bind(tenant.as_str())
        .bind(person.as_str())
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    (tenant, person)
}

/// A Google Workspace account of the domain its email is at.
fn google(subject: &str, email: &str, name: Option<&str>) -> ProviderAccount {
    ProviderAccount {
        provider: SignInProvider::Google,
        subject: subject.to_owned(),
        email: email.to_owned(),
        name: name.map(str::to_owned),
        hosted_domain: email.split_once('@').map(|(_, domain)| domain.to_owned()),
    }
}

/// A Google account no domain manages, with an address elsewhere that Google checked once.
fn unmanaged(subject: &str, email: &str) -> ProviderAccount {
    ProviderAccount {
        hosted_domain: None,
        ..google(subject, email, None)
    }
}

/// A policy open to anyone whose account a given domain manages, as a deployment open to sign-up
/// might be.
#[derive(Debug)]
struct OpenTo(&'static str);

impl SignInPolicy for OpenTo {
    fn unmatched(&self, account: &ProviderAccount) -> Unmatched {
        if account.hosted_domain.as_deref() == Some(self.0) {
            Unmatched::NewPerson
        } else {
            Unmatched::NotInvited
        }
    }

    fn joining(&self) -> Joining {
        Joining::WhenAccepted
    }
}

/// How many people there are.
async fn people(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM people")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The person `sign_in` signed in, failing the test if it didn't.
fn signed_in(result: &SignIn) -> PersonId {
    match result {
        SignIn::SignedIn { person, .. } => person.clone(),
        refused @ (SignIn::NotInvited { .. }
        | SignIn::EmailHeld { .. }
        | SignIn::EmailNotProven { .. }
        | SignIn::NotAdmitted { .. }) => panic!("expected a sign-in, but got {refused:?}"),
    }
}

/// The email `sign_in` refused as no one's, failing the test if it answered anything else.
fn not_invited(result: &SignIn) -> String {
    match result {
        SignIn::NotInvited { email } => email.clone(),
        other @ (SignIn::SignedIn { .. }
        | SignIn::EmailHeld { .. }
        | SignIn::EmailNotProven { .. }
        | SignIn::NotAdmitted { .. }) => {
            panic!("expected NotInvited, but got {other:?}")
        }
    }
}

/// The email `sign_in` refused as one the account doesn't prove, failing the test if it answered
/// anything else.
fn email_not_proven(result: &SignIn) -> String {
    match result {
        SignIn::EmailNotProven { email } => email.clone(),
        other @ (SignIn::SignedIn { .. }
        | SignIn::NotInvited { .. }
        | SignIn::EmailHeld { .. }
        | SignIn::NotAdmitted { .. }) => {
            panic!("expected EmailNotProven, but got {other:?}")
        }
    }
}

/// The email `sign_in` refused as another person's, failing the test if it answered anything
/// else.
fn email_held(result: &SignIn) -> String {
    match result {
        SignIn::EmailHeld { email } => email.clone(),
        other @ (SignIn::SignedIn { .. }
        | SignIn::NotInvited { .. }
        | SignIn::EmailNotProven { .. }
        | SignIn::NotAdmitted { .. }) => {
            panic!("expected EmailHeld, but got {other:?}")
        }
    }
}

mod signing_in {
    use super::*;

    #[tokio::test]
    async fn admits_only_someone_an_organization_added_linking_their_google_account_the_first_time()
    {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";

        let before = accounts
            .sign_in(&google("google-ada", email, Some("Ada")), &Closed)
            .await
            .unwrap();
        assert_eq!(not_invited(&before), email);

        let (_, person) = invited(fixture.pool(), email, "member").await;
        let first = accounts
            .sign_in(&google("google-ada", email, Some("Ada")), &Closed)
            .await
            .unwrap();
        assert_eq!(signed_in(&first), person);

        // Found by the account from then on, whatever its email becomes, with Google's name kept.
        let later = accounts
            .sign_in(
                &google("google-ada", "lovelace@example.test", Some("Ada Lovelace")),
                &Closed,
            )
            .await
            .unwrap();
        assert_eq!(signed_in(&later), person);
        let name = accounts.account(&person).await.unwrap().person.name;
        assert_eq!(name.as_deref(), Some("Ada Lovelace"));

        // A sign-in without a name keeps the one Google gave before.
        let unnamed = accounts
            .sign_in(&google("google-ada", email, None), &Closed)
            .await
            .unwrap();
        assert_eq!(signed_in(&unnamed), person);
        let name = accounts.account(&person).await.unwrap().person.name;
        assert_eq!(name.as_deref(), Some("Ada Lovelace"));
    }

    #[tokio::test]
    async fn never_lets_a_second_account_take_a_person_another_has_linked() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";
        invited(fixture.pool(), email, "member").await;
        let first = accounts
            .sign_in(&google("google-first", email, None), &Closed)
            .await
            .unwrap();
        signed_in(&first);

        let second = accounts
            .sign_in(&google("google-second", email, None), &Closed)
            .await
            .unwrap();

        assert_eq!(email_held(&second), email);
    }

    #[tokio::test]
    async fn matches_an_email_only_from_an_account_google_is_authoritative_for() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";
        let (_, person) = invited(fixture.pool(), email, "admin").await;

        // Google checked once that someone could read mail there, and names no domain that manages
        // the account. The refusal is the same for an address no one has.
        let known = accounts
            .sign_in(&unmanaged("google-unmanaged", email), &Closed)
            .await
            .unwrap();
        assert_eq!(email_not_proven(&known), email);
        let unknown = accounts
            .sign_in(
                &unmanaged("google-unmanaged", "nobody@example.test"),
                &Closed,
            )
            .await
            .unwrap();
        assert_eq!(email_not_proven(&unknown), "nobody@example.test");
        assert_eq!(identities_of(fixture.pool(), &person).await, []);

        // The person's own Workspace account is still their first.
        let managed = accounts
            .sign_in(&managed("google-ada", email, "example.test"), &Closed)
            .await
            .unwrap();
        assert_eq!(signed_in(&managed), person);

        // Nor does the refusal change once someone signs in with the address.
        let held = accounts
            .sign_in(&unmanaged("google-unmanaged", email), &Closed)
            .await
            .unwrap();
        assert_eq!(email_not_proven(&held), email);

        // A Gmail address is Google's own, so its account names no domain.
        let gmail = "ada.lovelace@gmail.com";
        sqlx::query("INSERT INTO people (id, email, created_at) VALUES ('user_gmail', $1, 0)")
            .bind(gmail)
            .execute(fixture.pool())
            .await
            .unwrap();
        let signed = accounts
            .sign_in(&unmanaged("google-gmail", gmail), &Closed)
            .await
            .unwrap();
        assert_eq!(signed_in(&signed).as_str(), "user_gmail");
    }

    #[tokio::test]
    async fn signs_in_the_person_an_account_is_linked_to_whatever_its_email_proves() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;
        // A signed-in person may link it: from then on it is found by its subject.
        let account = unmanaged("google-unmanaged", "ada@elsewhere.test");
        accounts
            .begin_link(&person, account.provider, &state(1))
            .await
            .unwrap();
        assert_eq!(
            accounts
                .finish_link(&account, &state(1), &Closed)
                .await
                .unwrap(),
            Link::Linked {
                person: person.clone()
            }
        );

        let result = accounts.sign_in(&account, &Closed).await.unwrap();

        assert_eq!(signed_in(&result), person);
        let SignIn::SignedIn { token, .. } = result else {
            panic!("not signed in");
        };
        // The session keeps what Google reported, naming no domain, which tells whoever reads the
        // email that it proves nothing.
        let session = accounts.session(token.expose()).await.unwrap().unwrap();
        assert_eq!(session.email.as_deref(), Some("ada@elsewhere.test"));
        assert_eq!(session.hosted_domain, None);
        // Their own email is as it was.
        assert_eq!(
            accounts.account(&person).await.unwrap().person.email,
            "ada@example.test"
        );
    }

    /// `google`'s account, managed by `domain`.
    fn managed(subject: &str, email: &str, domain: &str) -> ProviderAccount {
        ProviderAccount {
            hosted_domain: Some(domain.to_owned()),
            ..google(subject, email, Some("Ada"))
        }
    }

    #[tokio::test]
    async fn makes_a_person_from_an_account_no_one_added_only_if_the_policy_admits_it() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";
        let policy = OpenTo("example.test");

        // The policy judges the account's hosted domain, which is another one here.
        let elsewhere = accounts
            .sign_in(&managed("google-ada", email, "elsewhere.test"), &policy)
            .await
            .unwrap();
        assert_eq!(not_invited(&elsewhere), email);
        assert_eq!(people(fixture.pool()).await, 0);

        let first = accounts
            .sign_in(&managed("google-ada", email, "example.test"), &policy)
            .await
            .unwrap();
        let person = signed_in(&first);
        assert_eq!(
            accounts.account(&person).await.unwrap(),
            Account {
                person: AccountPerson {
                    id: person.clone(),
                    email: email.to_owned(),
                    name: Some("Ada".to_owned()),
                    providers: vec![SignInProvider::Google],
                },
                organizations: vec![],
            }
        );
        let (subject, created_at): (String, i64) =
            sqlx::query_as("SELECT google_subject, created_at FROM people WHERE id = $1")
                .bind(person.as_str())
                .fetch_one(fixture.pool())
                .await
                .unwrap();
        assert_eq!((subject.as_str(), created_at), ("google-ada", start()));

        // Found by the account from then on, as anyone is.
        let again = accounts
            .sign_in(&managed("google-ada", email, "example.test"), &policy)
            .await
            .unwrap();
        assert_eq!(signed_in(&again), person);
        assert_eq!(people(fixture.pool()).await, 1);
    }

    /// A policy open to every account, whatever it says of itself.
    #[derive(Debug)]
    struct OpenToAll;

    impl SignInPolicy for OpenToAll {
        fn unmatched(&self, _account: &ProviderAccount) -> Unmatched {
            Unmatched::NewPerson
        }

        fn joining(&self) -> Joining {
            Joining::WhenAccepted
        }
    }

    #[tokio::test]
    async fn never_makes_a_person_from_an_account_that_does_not_prove_its_email() {
        let fixture = Fixture::new().await;

        let refused = fixture
            .accounts
            .sign_in(&unmanaged("google-ada", "ada@example.test"), &OpenToAll)
            .await
            .unwrap();

        assert_eq!(email_not_proven(&refused), "ada@example.test");
        assert_eq!(people(fixture.pool()).await, 0);
    }

    #[tokio::test]
    async fn never_makes_a_person_for_an_address_another_account_holds() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";
        let (_, person) = invited(fixture.pool(), email, "member").await;
        let first = accounts
            .sign_in(&managed("google-first", email, "example.test"), &Closed)
            .await
            .unwrap();
        assert_eq!(signed_in(&first), person);
        let before = people(fixture.pool()).await;

        // The address changed hands: the policy would admit the new account, but its email is
        // the first one's person's.
        let second = accounts
            .sign_in(
                &managed("google-second", email, "example.test"),
                &OpenTo("example.test"),
            )
            .await
            .unwrap();

        assert_eq!(email_held(&second), email);
        assert_eq!(people(fixture.pool()).await, before);
    }

    #[tokio::test]
    async fn never_makes_a_person_whose_email_breaks_the_email_rule() {
        let fixture = Fixture::new().await;
        // A provider may vouch for an address Tidegate's rule refuses, such as one with no dot
        // in its domain; a person made with it could never have their account read back.
        let refused = fixture
            .accounts
            .sign_in(
                &managed("google-ada", "ada@localhost", "localhost"),
                &OpenTo("localhost"),
            )
            .await
            .unwrap();

        assert_eq!(not_invited(&refused), "ada@localhost");
        assert_eq!(people(fixture.pool()).await, 0);
    }

    #[tokio::test]
    async fn reads_a_session_from_an_unknown_provider_as_naming_none() {
        let fixture = Fixture::new().await;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;
        let token = "tgs_new";
        sqlx::query(
            "INSERT INTO sessions (hash, person_id, created_at, expires_at, provider)
             VALUES (encode(sha256(convert_to($1, 'UTF8')), 'hex'), $2, $3, $4, $5)",
        )
        .bind(token)
        .bind(person.as_str())
        .bind(start())
        .bind(start() + SESSION_LIFETIME_MS)
        .bind(Some("elsewhere"))
        .execute(fixture.pool())
        .await
        .unwrap();

        assert_eq!(
            fixture.accounts.session(token).await.unwrap(),
            Some(Session {
                person,
                created_at: Timestamp::try_from(start()).unwrap(),
                provider: None,
                email: None,
                hosted_domain: None,
            })
        );
    }

    #[tokio::test]
    async fn keeps_a_session_for_its_lifetime_until_it_signs_out() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";
        let (_, person) = invited(fixture.pool(), email, "member").await;
        let SignIn::SignedIn { token, .. } = accounts
            .sign_in(&google("google-ada", email, None), &Closed)
            .await
            .unwrap()
        else {
            panic!("not signed in");
        };
        let token = token.expose();

        assert!(token.starts_with("tgs_"), "{token} is not a session token");
        // It records the provider that signed the person in, and what it said of the account.
        let session = Session {
            person: person.clone(),
            created_at: Timestamp::try_from(start()).unwrap(),
            provider: Some(SignInProvider::Google),
            email: Some(email.to_owned()),
            hosted_domain: Some("example.test".to_owned()),
        };
        assert_eq!(
            accounts.session(token).await.unwrap(),
            Some(session.clone())
        );
        fixture.set_time(start() + SESSION_LIFETIME_MS - 1);
        assert_eq!(accounts.session(token).await.unwrap(), Some(session));
        fixture.set_time(start() + SESSION_LIFETIME_MS);
        assert_eq!(accounts.session(token).await.unwrap(), None);
        fixture.set_time(start());
        accounts.sign_out(token).await.unwrap();
        assert_eq!(accounts.session(token).await.unwrap(), None);
    }

    #[tokio::test]
    async fn records_on_the_session_the_hosted_domain_the_provider_named() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let email = "ada@example.test";
        let (_, person) = invited(fixture.pool(), email, "member").await;
        let SignIn::SignedIn { token, .. } = accounts
            .sign_in(&managed("google-ada", email, "example.test"), &Closed)
            .await
            .unwrap()
        else {
            panic!("not signed in");
        };

        assert_eq!(
            accounts.session(token.expose()).await.unwrap(),
            Some(Session {
                person,
                created_at: Timestamp::try_from(start()).unwrap(),
                provider: Some(SignInProvider::Google),
                email: Some(email.to_owned()),
                hosted_domain: Some("example.test".to_owned()),
            })
        );
    }

    #[tokio::test]
    async fn names_a_persons_organizations_with_their_role_in_each() {
        let fixture = Fixture::new().await;
        let email = "ada@example.test";
        let (tenant, person) = invited(fixture.pool(), email, "admin").await;

        assert_eq!(
            fixture.accounts.account(&person).await.unwrap(),
            Account {
                person: AccountPerson {
                    id: person.clone(),
                    email: email.to_owned(),
                    name: None,
                    providers: vec![],
                },
                organizations: vec![AccountOrganization {
                    id: tenant,
                    name: OrganizationName::parse("Test").unwrap(),
                    role: PersonRole::Admin,
                }],
            }
        );
    }

    #[tokio::test]
    async fn lists_organizations_by_name_then_id() {
        let fixture = Fixture::new().await;
        for (id, name, admins) in [
            ("org_c", "Beta", 0),
            ("org_b", "Alpha", 1),
            ("org_a", "Beta", 0),
        ] {
            sqlx::query(
                "INSERT INTO tenants (id, name, admins, last_change) VALUES ($1, $2, $3, 0)",
            )
            .bind(id)
            .bind(name)
            .bind(admins)
            .execute(fixture.pool())
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO people (id, email, name, created_at) VALUES ('user_ada', 'ada@example.test', 'Ada', 0)",
        )
        .execute(fixture.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO memberships (tenant_id, person_id, role)
             VALUES ('org_c', 'user_ada', 'member'), ('org_b', 'user_ada', 'admin'),
                    ('org_a', 'user_ada', 'member')",
        )
        .execute(fixture.pool())
        .await
        .unwrap();

        let account = fixture
            .accounts
            .account(&PersonId::parse("user_ada").unwrap())
            .await
            .unwrap();

        let listed: Vec<(&str, &str, PersonRole)> = account
            .organizations
            .iter()
            .map(|each| (each.id.as_str(), each.name.as_str(), each.role))
            .collect();
        assert_eq!(
            listed,
            [
                ("org_b", "Alpha", PersonRole::Admin),
                ("org_a", "Beta", PersonRole::Member),
                ("org_c", "Beta", PersonRole::Member),
            ]
        );
    }

    #[tokio::test]
    async fn refuses_the_account_of_a_person_who_no_longer_exists() {
        let fixture = Fixture::new().await;
        let gone = PersonId::parse("user_gone").unwrap();

        let refused = fixture.accounts.account(&gone).await;

        assert!(
            matches!(&refused, Err(AccountsError::PersonMissing { person }) if *person == gone),
            "expected PersonMissing, got {refused:?}"
        );
    }

    #[tokio::test]
    async fn shows_an_email_on_file_as_it_was_recorded() {
        let fixture = Fixture::new().await;
        sqlx::query(
            "INSERT INTO people (id, email, name, created_at)
             VALUES ('user_ada', 'ü@example.test', NULL, 0)",
        )
        .execute(fixture.pool())
        .await
        .unwrap();
        let ada = PersonId::parse("user_ada").unwrap();

        let account = fixture.accounts.account(&ada).await.unwrap();
        let person = fixture.accounts.person(&ada).await.unwrap().unwrap();

        assert_eq!(account.person.email, "ü@example.test");
        assert_eq!(person.email, "ü@example.test");
    }

    #[tokio::test]
    async fn refuses_a_row_that_breaks_a_value_rule() {
        // The tables hold no value rules of their own, so a row written by hand can break one;
        // reading it is a fault, not a value passed on.
        let fixture = Fixture::new().await;
        sqlx::raw_sql(
            "INSERT INTO people (id, email, name, created_at)
             VALUES ('user_ada', 'ada@example.test', NULL, 0);
             INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_a', '', 0, 0);
             INSERT INTO memberships (tenant_id, person_id, role)
             VALUES ('org_a', 'user_ada', 'member')",
        )
        .execute(fixture.pool())
        .await
        .unwrap();

        let refused = fixture
            .accounts
            .account(&PersonId::parse("user_ada").unwrap())
            .await;

        assert!(
            matches!(
                &refused,
                Err(AccountsError::InvalidRow {
                    what: "an organization's name",
                    ..
                })
            ),
            "expected InvalidRow, got {refused:?}"
        );
    }
}

/// Each account a person signs in with, as `person_identities` holds them: provider, subject.
async fn identities_of(pool: &PgPool, person: &PersonId) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT provider, subject FROM person_identities WHERE person_id = $1 ORDER BY provider",
    )
    .bind(person.as_str())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The person's `google_subject`, which the build before schema 7 reads.
async fn google_subject_of(pool: &PgPool, person: &PersonId) -> Option<String> {
    sqlx::query_scalar("SELECT google_subject FROM people WHERE id = $1")
        .bind(person.as_str())
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A state, as a sign-in's cookie holds it.
fn state(n: u8) -> String {
    format!("{n:02x}").repeat(16)
}

mod identities {
    use tidegate_domain::github::GitHubAccount;
    use tidegate_domain::policy::Admission;

    use super::*;

    const GITHUB: SignInProvider = SignInProvider::GitHub;

    /// A GitHub account, as its exchange reports it: its email is its no-reply address.
    fn github(id: u64, login: &str, name: Option<&str>) -> ProviderAccount {
        ProviderAccount::from(GitHubAccount {
            subject: id.to_string(),
            login: login.to_owned(),
            name: name.map(str::to_owned),
        })
    }

    /// A policy that makes a person from any GitHub account no one has, as the hosted service's
    /// does, refuses any other account no one has, and admits no account named `banned`.
    #[derive(Debug)]
    struct GitHubSignUp;

    impl SignInPolicy for GitHubSignUp {
        fn admit(&self, account: &ProviderAccount) -> Admission {
            if account.name.as_deref() == Some("banned") {
                Admission::Refuse {
                    reason: "Not this one.".to_owned(),
                }
            } else {
                Admission::Admit
            }
        }

        fn unmatched(&self, account: &ProviderAccount) -> Unmatched {
            match account.provider {
                SignInProvider::GitHub => Unmatched::NewPerson,
                SignInProvider::Google => Unmatched::NotInvited,
            }
        }

        fn joining(&self) -> Joining {
            Joining::WhenAccepted
        }
    }

    /// Links `account` to `person` under `policy`, as their link's start and the provider's
    /// callback do, with a state of its own (`n`).
    async fn link(
        accounts: &Accounts,
        person: &PersonId,
        account: &ProviderAccount,
        policy: &dyn SignInPolicy,
        n: u8,
    ) -> Link {
        accounts
            .begin_link(person, account.provider, &state(n))
            .await
            .unwrap();
        accounts
            .finish_link(account, &state(n), policy)
            .await
            .unwrap()
    }

    /// A person an admin added by `email`, who has never signed in, as adding a member makes one.
    async fn added_by_email(pool: &PgPool, email: &str) {
        sqlx::query("INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, NULL, 0)")
            .bind(format!("user_added_{}", email.len()))
            .bind(email)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn email_of(pool: &PgPool, person: &PersonId) -> String {
        sqlx::query_scalar("SELECT email FROM people WHERE id = $1")
            .bind(person.as_str())
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn linking_google_by_email_writes_its_row_and_the_column_the_build_before_reads() {
        let fixture = Fixture::new().await;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;

        let signed = fixture
            .accounts
            .sign_in(&google("google-ada", "ada@example.test", None), &Closed)
            .await
            .unwrap();

        assert_eq!(signed_in(&signed), person);
        assert_eq!(
            identities_of(fixture.pool(), &person).await,
            [("google".to_owned(), "google-ada".to_owned())]
        );
        assert_eq!(
            google_subject_of(fixture.pool(), &person).await.as_deref(),
            Some("google-ada")
        );
        let account = fixture.accounts.account(&person).await.unwrap();
        assert_eq!(account.person.providers, [SignInProvider::Google]);
    }

    #[tokio::test]
    async fn a_person_the_build_before_linked_beside_this_schema_is_found_and_gets_their_row() {
        let fixture = Fixture::new().await;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;
        // The build before links by email writing only the column.
        sqlx::query("UPDATE people SET google_subject = 'google-ada' WHERE id = $1")
            .bind(person.as_str())
            .execute(fixture.pool())
            .await
            .unwrap();

        // Google reports a new address: the account, not the email, finds them.
        let signed = fixture
            .accounts
            .sign_in(
                &google("google-ada", "ada@elsewhere.test", Some("Ada")),
                &Closed,
            )
            .await
            .unwrap();

        assert_eq!(signed_in(&signed), person);
        assert_eq!(
            identities_of(fixture.pool(), &person).await,
            [("google".to_owned(), "google-ada".to_owned())]
        );
        let account = fixture.accounts.account(&person).await.unwrap();
        assert_eq!(account.person.name.as_deref(), Some("Ada"));
        // And another account with the person's email still can't take them over.
        let other = fixture
            .accounts
            .sign_in(&google("google-other", "ada@example.test", None), &Closed)
            .await
            .unwrap();
        assert_eq!(email_held(&other), "ada@example.test");
    }

    #[tokio::test]
    async fn a_person_who_signs_in_with_any_account_is_never_linked_by_email() {
        let fixture = Fixture::new().await;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;
        // Ada signs in with GitHub alone, as a deployment's policy may let her.
        sqlx::query("INSERT INTO person_identities VALUES ('github', '583231', $1, 0)")
            .bind(person.as_str())
            .execute(fixture.pool())
            .await
            .unwrap();

        let other = fixture
            .accounts
            .sign_in(&google("google-other", "ada@example.test", None), &Closed)
            .await
            .unwrap();

        assert_eq!(email_held(&other), "ada@example.test");
        assert_eq!(google_subject_of(fixture.pool(), &person).await, None);
        assert_eq!(
            identities_of(fixture.pool(), &person).await,
            [("github".to_owned(), "583231".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_github_account_signs_in_only_the_person_who_linked_it() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;
        let ada = github(583_231, "ada", Some("Ada Lovelace"));

        // Not linked: no one, and nothing is made.
        let refused = accounts.sign_in(&ada, &Closed).await.unwrap();
        assert_eq!(not_invited(&refused), "583231+ada@users.noreply.github.com");
        assert_eq!(
            people(fixture.pool()).await,
            3,
            "the admin, the member, and Ada"
        );
        assert_eq!(
            identities_of(fixture.pool(), &person).await,
            Vec::<(String, String)>::new()
        );

        assert_eq!(
            link(accounts, &person, &ada, &Closed, 1).await,
            Link::Linked {
                person: person.clone()
            }
        );

        let SignIn::SignedIn { token, person: who } =
            accounts.sign_in(&ada, &Closed).await.unwrap()
        else {
            panic!("the linked person should sign in");
        };
        assert_eq!(who, person);
        let session = accounts.session(token.expose()).await.unwrap().unwrap();
        assert_eq!(session.person, person);
        assert_eq!(session.provider, Some(GITHUB));
        assert_eq!(
            session.email.as_deref(),
            Some("583231+ada@users.noreply.github.com")
        );
        let account = accounts.account(&person).await.unwrap();
        assert_eq!(account.person.name.as_deref(), Some("Ada Lovelace"));
        // The email she was added by stays hers: only a no-reply address follows the login.
        assert_eq!(account.person.email.as_str(), "ada@example.test");
        assert_eq!(account.person.providers, [SignInProvider::GitHub]);
    }

    #[tokio::test]
    async fn a_person_made_from_github_keeps_its_no_reply_address_as_the_login_changes() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;

        let made = accounts
            .sign_in(&github(583_231, "ada", Some("Ada")), &GitHubSignUp)
            .await
            .unwrap();
        let ada = signed_in(&made);
        assert_eq!(
            email_of(fixture.pool(), &ada).await,
            "583231+ada@users.noreply.github.com"
        );
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            [("github".to_owned(), "583231".to_owned())]
        );
        assert_eq!(google_subject_of(fixture.pool(), &ada).await, None);

        // Renamed at GitHub: found by the account, and given the address for the new login.
        let renamed = accounts
            .sign_in(&github(583_231, "ada-l", None), &GitHubSignUp)
            .await
            .unwrap();
        assert_eq!(signed_in(&renamed), ada);
        assert_eq!(
            email_of(fixture.pool(), &ada).await,
            "583231+ada-l@users.noreply.github.com"
        );
        let account = accounts.account(&ada).await.unwrap();
        assert_eq!(account.person.name.as_deref(), Some("Ada"));
        assert_eq!(people(fixture.pool()).await, 1);

        // Renamed to a login whose address an admin added someone by: still signed in, keeping
        // the address they had.
        invited(
            fixture.pool(),
            "583231+ada-x@users.noreply.github.com",
            "member",
        )
        .await;
        let squatted = accounts
            .sign_in(&github(583_231, "ada-x", None), &GitHubSignUp)
            .await
            .unwrap();
        assert_eq!(signed_in(&squatted), ada);
        assert_eq!(
            email_of(fixture.pool(), &ada).await,
            "583231+ada-l@users.noreply.github.com"
        );
    }

    #[tokio::test]
    async fn a_github_account_links_though_someone_was_added_by_its_no_reply_address() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        added_by_email(fixture.pool(), "100+ada@users.noreply.github.com").await;

        let linked = link(accounts, &ada, &github(100, "ada", None), &Closed, 1).await;

        assert!(matches!(linked, Link::Linked { .. }), "{linked:?}");
        assert_eq!(email_of(fixture.pool(), &ada).await, "ada@example.test");
        let signed = accounts
            .sign_in(&github(100, "ada", None), &Closed)
            .await
            .unwrap();
        assert_eq!(signed_in(&signed), ada);
    }

    #[tokio::test]
    async fn a_link_finishing_while_another_of_the_same_provider_commits_replaces_it() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        accounts
            .begin_link(&ada, SignInProvider::GitHub, &state(2))
            .await
            .unwrap();
        // Another link of Ada's, under way: holding her, as a link does, with its account's row
        // written but not yet committed.
        let mut other = fixture.pool().begin().await.unwrap();
        sqlx::query("SELECT id FROM people WHERE id = $1 FOR NO KEY UPDATE")
            .bind(ada.as_str())
            .execute(&mut *other)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO person_identities (provider, subject, person_id, created_at)
             VALUES ('github', '100', $1, 0)",
        )
        .bind(ada.as_str())
        .execute(&mut *other)
        .await
        .unwrap();

        let second = github(200, "ada", None);
        let state_two = state(2);
        let (linked, ()) =
            tokio::join!(accounts.finish_link(&second, &state_two, &Closed), async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                other.commit().await.unwrap();
            },);

        assert!(matches!(linked.unwrap(), Link::Linked { .. }));
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            [("github".to_owned(), "200".to_owned())]
        );
    }

    #[tokio::test]
    async fn a_policy_that_makes_people_from_github_never_makes_one_over_another_or_by_google() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        let sam = signed_in(
            &accounts
                .sign_in(&github(9001, "sam", None), &GitHubSignUp)
                .await
                .unwrap(),
        );

        // Google makes no one under this policy, and finds no one by an email Sam doesn't have.
        let stranger = accounts
            .sign_in(&google("google-x", "x@example.test", None), &GitHubSignUp)
            .await
            .unwrap();
        assert_eq!(not_invited(&stranger), "x@example.test");
        // Sam's no-reply address is his, and no Google account is linked to him by it.
        let impostor = accounts
            .sign_in(
                &google("google-y", "9001+sam@users.noreply.github.com", None),
                &GitHubSignUp,
            )
            .await
            .unwrap();
        assert_eq!(email_held(&impostor), "9001+sam@users.noreply.github.com");
        assert_eq!(
            identities_of(fixture.pool(), &sam).await,
            [("github".to_owned(), "9001".to_owned())]
        );
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            people(fixture.pool()).await,
            4,
            "the admin, the member, Ada, and Sam"
        );
    }

    #[tokio::test]
    async fn the_policy_may_refuse_an_account_before_anyone_is_looked_up_or_linked() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        let banned = github(583_231, "ada", Some("banned"));

        let refused = accounts.sign_in(&banned, &GitHubSignUp).await.unwrap();
        assert!(
            matches!(&refused, SignIn::NotAdmitted { reason } if reason == "Not this one."),
            "{refused:?}"
        );
        assert_eq!(
            link(accounts, &ada, &banned, &GitHubSignUp, 1).await,
            Link::NotAdmitted {
                reason: "Not this one.".to_owned()
            }
        );
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            Vec::<(String, String)>::new()
        );
        assert_eq!(people(fixture.pool()).await, 3);
        // The link was spent by its refusal.
        assert_eq!(
            accounts
                .finish_link(&banned, &state(1), &Closed)
                .await
                .unwrap(),
            Link::Expired
        );
    }

    #[tokio::test]
    async fn a_link_finishes_once_while_it_lasts_and_only_for_its_provider() {
        let fixture = Fixture::new().await;
        let (_, person) = invited(fixture.pool(), "ada@example.test", "member").await;
        let accounts = &fixture.accounts;
        let ada = github(1, "ada", None);

        accounts
            .begin_link(&person, GITHUB, &state(1))
            .await
            .unwrap();
        // Another state, or another provider, is no link.
        assert_eq!(
            accounts
                .finish_link(&ada, &state(2), &Closed)
                .await
                .unwrap(),
            Link::Expired
        );
        assert_eq!(
            accounts
                .finish_link(
                    &google("google-ada", "ada@example.test", None),
                    &state(1),
                    &Closed
                )
                .await
                .unwrap(),
            Link::Expired
        );
        assert!(matches!(
            accounts
                .finish_link(&ada, &state(1), &Closed)
                .await
                .unwrap(),
            Link::Linked { .. }
        ));
        // Once.
        assert_eq!(
            accounts
                .finish_link(&ada, &state(1), &Closed)
                .await
                .unwrap(),
            Link::Expired
        );

        // Ten minutes, then it is over.
        accounts
            .begin_link(&person, GITHUB, &state(3))
            .await
            .unwrap();
        fixture.advance(600_000);
        assert_eq!(
            accounts
                .finish_link(&github(2, "ada", None), &state(3), &Closed)
                .await
                .unwrap(),
            Link::Expired
        );
        let hashes: Vec<String> = sqlx::query_scalar("SELECT state_hash FROM identity_links")
            .fetch_all(fixture.pool())
            .await
            .unwrap();
        assert_eq!(hashes.len(), 1);
        // Only the state's hash is kept.
        assert!(!hashes[0].contains(&state(3)));
        assert_eq!(
            identities_of(fixture.pool(), &person).await,
            [("github".to_owned(), "1".to_owned())]
        );
    }

    #[tokio::test]
    async fn an_account_someone_else_linked_stays_theirs_and_the_link_changes_nothing() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        let admin = admin();
        link(accounts, &admin, &github(100, "admin", None), &Closed, 1).await;
        link(accounts, &ada, &github(200, "ada", None), &Closed, 2).await;

        assert_eq!(
            link(accounts, &ada, &github(100, "admin", None), &Closed, 3).await,
            Link::LinkedElsewhere
        );

        assert_eq!(
            identities_of(fixture.pool(), &admin).await,
            [("github".to_owned(), "100".to_owned())]
        );
        // Ada keeps the account she had.
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            [("github".to_owned(), "200".to_owned())]
        );
    }

    #[tokio::test]
    async fn linking_another_account_replaces_the_persons_last_and_linking_it_again_is_fine() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        accounts
            .sign_in(&google("google-ada", "ada@example.test", None), &Closed)
            .await
            .unwrap();

        for (n, id) in [(1, 100), (2, 200), (3, 200)] {
            assert!(matches!(
                link(accounts, &ada, &github(id, "ada", None), &Closed, n).await,
                Link::Linked { .. }
            ));
        }

        // Google's row is left alone.
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            [
                ("github".to_owned(), "200".to_owned()),
                ("google".to_owned(), "google-ada".to_owned()),
            ]
        );
        let replaced = accounts
            .sign_in(&github(100, "ada", None), &Closed)
            .await
            .unwrap();
        assert_eq!(not_invited(&replaced), "100+ada@users.noreply.github.com");
        let account = accounts.account(&ada).await.unwrap();
        assert_eq!(
            account.person.providers,
            [SignInProvider::Google, SignInProvider::GitHub]
        );
    }

    #[tokio::test]
    async fn a_person_made_from_github_links_google_which_then_signs_them_in() {
        let fixture = Fixture::new().await;
        let accounts = &fixture.accounts;
        let (_, ada) = invited(fixture.pool(), "ada@example.test", "member").await;
        let sam = signed_in(
            &accounts
                .sign_in(&github(9001, "sam", None), &GitHubSignUp)
                .await
                .unwrap(),
        );

        // A Google account whose email is Ada's is hers, not Sam's to link.
        assert_eq!(
            link(
                accounts,
                &sam,
                &google("google-x", "ada@example.test", None),
                &GitHubSignUp,
                1
            )
            .await,
            Link::EmailHeld
        );
        assert_eq!(
            identities_of(fixture.pool(), &sam).await,
            [("github".to_owned(), "9001".to_owned())]
        );

        let samuel = google("google-sam", "sam@example.test", Some("Samuel"));
        assert_eq!(
            link(accounts, &sam, &samuel, &GitHubSignUp, 2).await,
            Link::Linked {
                person: sam.clone()
            }
        );
        assert_eq!(
            google_subject_of(fixture.pool(), &sam).await.as_deref(),
            Some("google-sam")
        );
        let signed = accounts.sign_in(&samuel, &Closed).await.unwrap();
        assert_eq!(signed_in(&signed), sam);
        let account = accounts.account(&sam).await.unwrap();
        assert_eq!(
            account.person.providers,
            [SignInProvider::Google, SignInProvider::GitHub]
        );
        // Their email is still the one they were made with.
        assert_eq!(
            account.person.email.as_str(),
            "9001+sam@users.noreply.github.com"
        );

        // A Google account someone has is theirs.
        accounts
            .sign_in(&google("google-ada", "ada@example.test", None), &Closed)
            .await
            .unwrap();
        assert_eq!(
            link(
                accounts,
                &sam,
                &google("google-ada", "elsewhere@example.test", None),
                &GitHubSignUp,
                3
            )
            .await,
            Link::LinkedElsewhere
        );
        assert_eq!(
            google_subject_of(fixture.pool(), &sam).await.as_deref(),
            Some("google-sam")
        );
        assert_eq!(
            identities_of(fixture.pool(), &ada).await,
            [("google".to_owned(), "google-ada".to_owned())]
        );
    }
}

mod agents {
    use super::*;

    const REDIRECT: &str = "http://localhost/cb";

    /// An organization, and an agent registered at the start of the test.
    struct Authorized {
        fixture: Fixture,
        tenant: TenantId,
        client: OAuthClient,
    }

    impl Authorized {
        async fn new() -> Self {
            let fixture = Fixture::new().await;
            let tenant = new_organization(fixture.pool(), "org_test").await;
            let client = fixture
                .accounts
                .register_client("Claude Code", &[REDIRECT.to_owned()])
                .await
                .unwrap();
            Self {
                fixture,
                tenant,
                client,
            }
        }

        fn accounts(&self) -> &Accounts {
            &self.fixture.accounts
        }

        fn code_for(&self, person: PersonId) -> CodeRequest {
            CodeRequest {
                client: self.client.id.clone(),
                tenant: self.tenant.clone(),
                person,
                redirect_uri: REDIRECT.to_owned(),
                code_challenge: "challenge".to_owned(),
            }
        }

        fn grant_for(&self, person: PersonId) -> GrantRequest {
            GrantRequest {
                client: self.client.id.clone(),
                tenant: self.tenant.clone(),
                person,
            }
        }
    }

    #[tokio::test]
    async fn registers_a_client_which_it_finds_by_id() {
        let authorized = Authorized::new().await;
        let client = &authorized.client;

        let id = client.id.strip_prefix("client_").unwrap();
        assert!(
            id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{} is not client_ and 32 hex digits",
            client.id
        );
        assert_eq!(
            client,
            &OAuthClient {
                id: client.id.clone(),
                name: "Claude Code".to_owned(),
                redirect_uris: vec![REDIRECT.to_owned()],
            }
        );
        assert_eq!(
            authorized.accounts().client(&client.id).await.unwrap(),
            Some(client.clone())
        );
        assert_eq!(
            authorized.accounts().client("client_none").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn issues_a_code_only_for_an_organization_the_person_is_in_good_once_and_briefly() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let outsider = PersonId::parse("user_outsider").unwrap();
        assert!(
            accounts
                .issue_code(&authorized.code_for(outsider))
                .await
                .unwrap()
                .is_none()
        );

        let code = accounts
            .issue_code(&authorized.code_for(admin()))
            .await
            .unwrap()
            .unwrap();
        assert!(code.expose().starts_with("tgc_"));
        assert_eq!(
            accounts.redeem_code(code.expose()).await.unwrap(),
            Some(RedeemedCode {
                client: authorized.client.id.clone(),
                tenant: authorized.tenant.clone(),
                person: admin(),
                redirect_uri: REDIRECT.to_owned(),
                code_challenge: "challenge".to_owned(),
            })
        );
        assert_eq!(accounts.redeem_code(code.expose()).await.unwrap(), None);

        let late = accounts
            .issue_code(&authorized.code_for(admin()))
            .await
            .unwrap()
            .unwrap();
        authorized.fixture.set_time(start() + CODE_LIFETIME_MS);
        assert_eq!(accounts.redeem_code(late.expose()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn redeems_a_code_once_however_many_try_at_once() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let code = accounts
            .issue_code(&authorized.code_for(admin()))
            .await
            .unwrap()
            .unwrap();

        // Each attempt is a task of its own, on a connection of its own.
        let attempts: Vec<_> = (0..5)
            .map(|_| {
                let accounts = accounts.clone();
                let code = code.expose().to_owned();
                tokio::spawn(async move { accounts.redeem_code(&code).await })
            })
            .collect();
        let mut found = 0;
        for attempt in attempts {
            if attempt.await.unwrap().unwrap().is_some() {
                found += 1;
            }
        }

        assert_eq!(found, 1);
    }

    #[tokio::test]
    async fn signs_an_agent_in_its_access_token_for_an_hour_refreshed_in_place_of_the_old() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        // The agent, with its client's id and the name it registered with, which the history
        // records for its changes.
        let agent = Agent {
            person: admin(),
            tenant: authorized.tenant.clone(),
            client: authorized.client.id.clone(),
            name: "Claude Code".to_owned(),
        };
        let tokens = accounts
            .grant(&authorized.grant_for(admin()))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(i64::from(tokens.expires_in), ACCESS_LIFETIME_MS / 1000);
        assert!(tokens.access_token.expose().starts_with("tga_"));
        assert!(tokens.refresh_token.expose().starts_with("tgr_"));
        assert_eq!(
            accounts.agent(tokens.access_token.expose()).await.unwrap(),
            Some(agent.clone())
        );
        authorized.fixture.set_time(start() + ACCESS_LIFETIME_MS);
        assert_eq!(
            accounts.agent(tokens.access_token.expose()).await.unwrap(),
            None
        );

        // Only the client that holds it refreshes it.
        assert!(
            accounts
                .refresh(tokens.refresh_token.expose(), "client_other")
                .await
                .unwrap()
                .is_none()
        );
        let refreshed = accounts
            .refresh(tokens.refresh_token.expose(), &authorized.client.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            accounts
                .agent(refreshed.access_token.expose())
                .await
                .unwrap(),
            Some(agent)
        );

        // Each refresh starts the grant's lifetime again; unrefreshed, it ends.
        authorized.fixture.advance(GRANT_LIFETIME_MS - 1);
        let again = accounts
            .refresh(refreshed.refresh_token.expose(), &authorized.client.id)
            .await
            .unwrap()
            .unwrap();
        authorized.fixture.advance(GRANT_LIFETIME_MS);
        assert!(
            accounts
                .refresh(again.refresh_token.expose(), &authorized.client.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn ends_a_grant_whose_replaced_refresh_token_comes_back_as_a_stolen_one_would() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let client = &authorized.client.id;
        let tokens = accounts
            .grant(&authorized.grant_for(admin()))
            .await
            .unwrap()
            .unwrap();
        let refreshed = accounts
            .refresh(tokens.refresh_token.expose(), client)
            .await
            .unwrap()
            .unwrap();

        assert!(
            accounts
                .refresh(tokens.refresh_token.expose(), client)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            accounts
                .agent(refreshed.access_token.expose())
                .await
                .unwrap(),
            None
        );
        assert!(
            accounts
                .refresh(refreshed.refresh_token.expose(), client)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn letting_an_agent_in_again_starts_the_day_it_keeps_its_id_over() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let pool = authorized.fixture.pool();
        // Noted as unused, and let in days later.
        let clear_at = async |at: i64| {
            clear(pool, Timestamp::new(at).unwrap(), &|| false)
                .await
                .unwrap()
                .clients
        };
        assert_eq!(clear_at(start()).await, 0);
        let later = start() + 5 * CLIENT_LIFETIME_MS;
        authorized.fixture.advance(5 * CLIENT_LIFETIME_MS);
        let code = accounts.issue_code(&authorized.code_for(admin())).await;
        let code = code.unwrap().unwrap();
        accounts.redeem_code(code.expose()).await.unwrap().unwrap();
        let granted = accounts.grant(&authorized.grant_for(admin())).await;
        assert!(granted.unwrap().is_some());

        // Disconnected before clearing next looks, as another agent registers.
        let [ours] = accounts
            .connected_agents(&admin())
            .await
            .unwrap()
            .try_into()
            .unwrap();
        assert!(accounts.disconnect_agent(&admin(), &ours.id).await.unwrap());
        accounts.register_client("Other", &[]).await.unwrap();
        assert_eq!(clear_at(later).await, 0);

        // It comes back with the id it kept.
        let code = accounts.issue_code(&authorized.code_for(admin())).await;
        assert!(code.unwrap().is_some());
    }

    /// How many of `table`'s rows, grants or codes, each person has.
    async fn held(pool: &PgPool, table: &str) -> Vec<(String, i64)> {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT person_id, count(*) FROM {table} GROUP BY 1 ORDER BY 1"
        )))
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn keeps_so_many_of_a_persons_grants_and_drops_the_agent_idle_longest_for_a_new_one() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let grant = async |person: PersonId| {
            authorized.fixture.advance(1);
            let granted = accounts.grant(&authorized.grant_for(person)).await;
            granted.unwrap().unwrap()
        };
        let theirs = grant(member()).await;
        let first = grant(admin()).await;
        let second = grant(admin()).await;
        for _ in 2..MAX_GRANTS_PER_MEMBER {
            grant(admin()).await;
        }
        // The first renews its tokens, as an agent in use does, so the second is idle longest.
        authorized.fixture.advance(1);
        let first = accounts
            .refresh(first.refresh_token.expose(), &authorized.client.id)
            .await
            .unwrap()
            .unwrap();

        let newest = grant(admin()).await;

        for (tokens, works) in [
            (&theirs, true),
            (&first, true),
            (&second, false),
            (&newest, true),
        ] {
            let agent = accounts.agent(tokens.access_token.expose()).await.unwrap();
            assert_eq!(agent.is_some(), works);
        }
        let mut expected = vec![
            (admin().as_str().to_owned(), MAX_GRANTS_PER_MEMBER),
            (member().as_str().to_owned(), 1),
        ];
        expected.sort();
        assert_eq!(
            held(authorized.fixture.pool(), "oauth_grants").await,
            expected
        );
    }

    #[tokio::test]
    async fn keeps_so_many_of_a_persons_codes_the_newest() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let mut codes = Vec::new();
        for _ in 0..=MAX_GRANTS_PER_MEMBER {
            authorized.fixture.advance(1);
            let issued = accounts.issue_code(&authorized.code_for(admin())).await;
            codes.push(issued.unwrap().unwrap());
        }

        assert_eq!(
            held(authorized.fixture.pool(), "oauth_codes").await,
            [(admin().as_str().to_owned(), MAX_GRANTS_PER_MEMBER)]
        );
        assert_eq!(accounts.redeem_code(codes[0].expose()).await.unwrap(), None);
        for code in [&codes[1], &codes[codes.len() - 1]] {
            assert!(accounts.redeem_code(code.expose()).await.unwrap().is_some());
        }
    }

    /// Gives the admin `count` grants, each to run out after the one before, straight in the database.
    async fn give(authorized: &Authorized, count: i64) {
        sqlx::query(
            "INSERT INTO oauth_grants (id, client_id, tenant_id, person_id, access_hash,
               access_expires_at, refresh_hash, expires_at, created_at)
             SELECT 'grant_' || n, $1, $2, $3, 'a' || n, $4 + n + 1, 'r' || n, $4 + n + 1, n
             FROM generate_series(1, $5) n",
        )
        .bind(&authorized.client.id)
        .bind(authorized.tenant.as_str())
        .bind(admin().as_str())
        .bind(start())
        .bind(count)
        .execute(authorized.fixture.pool())
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn grants_made_at_once_all_succeed_and_the_next_leaves_only_so_many() {
        let authorized = Authorized::new().await;
        give(&authorized, 3 * MAX_GRANTS_PER_MEMBER).await;
        let grant = || async {
            let request = authorized.grant_for(admin());
            let granted = authorized.accounts().grant(&request).await;
            granted.unwrap().unwrap()
        };

        tokio::join!(grant(), grant(), grant(), grant(), grant());

        grant().await;
        assert_eq!(
            held(authorized.fixture.pool(), "oauth_grants").await,
            [(admin().as_str().to_owned(), MAX_GRANTS_PER_MEMBER)]
        );
    }

    #[tokio::test]
    async fn a_grant_or_a_code_never_waits_for_one_it_would_drop() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let pool = authorized.fixture.pool();
        give(&authorized, MAX_GRANTS_PER_MEMBER).await;
        for _ in 0..MAX_GRANTS_PER_MEMBER {
            let issued = accounts.issue_code(&authorized.code_for(admin())).await;
            assert!(issued.unwrap().is_some());
        }
        let mut holding = pool.begin().await.unwrap();
        for held in ["oauth_grants", "oauth_codes"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT 1 FROM {held} FOR UPDATE"
            )))
            .execute(&mut *holding)
            .await
            .unwrap();
        }

        let (grant, code) = (authorized.grant_for(admin()), authorized.code_for(admin()));
        let made = tokio::time::timeout(Duration::from_secs(5), async {
            let granted = accounts.grant(&grant).await.unwrap().is_some();
            granted && accounts.issue_code(&code).await.unwrap().is_some()
        });

        assert_eq!(made.await, Ok(true));
        holding.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn a_grant_waits_for_its_persons_removal_before_it_holds_any_grant_the_removal_deletes() {
        let authorized = Authorized::new().await;
        give(&authorized, 2 * MAX_GRANTS_PER_MEMBER).await;
        let pool = authorized.fixture.pool();
        let mut removing = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM memberships WHERE person_id = $1 FOR UPDATE")
            .bind(admin().as_str())
            .execute(&mut *removing)
            .await
            .unwrap();
        let request = authorized.grant_for(admin());
        let granting = authorized.accounts().grant(&request);
        let removal = async {
            wait_for_a_lock_wait(pool).await;
            sqlx::query("DELETE FROM memberships WHERE person_id = $1")
                .bind(admin().as_str())
                .execute(&mut *removing)
                .await
                .unwrap();
            removing.commit().await.unwrap();
        };

        let (granted, ()) = tokio::join!(granting, removal);

        assert!(granted.unwrap().is_none());
        assert_eq!(held(pool, "oauth_grants").await, []);
    }

    #[tokio::test]
    async fn lists_so_many_connected_agents_the_newest_first() {
        let authorized = Authorized::new().await;
        give(&authorized, MAX_LISTED_AGENTS + 1).await;

        let listed = authorized.accounts().connected_agents(&admin()).await;

        let listed: Vec<_> = listed.unwrap().into_iter().map(|agent| agent.id).collect();
        assert_eq!(i64::try_from(listed.len()).unwrap(), MAX_LISTED_AGENTS);
        assert_eq!(
            listed[0].as_str(),
            format!("grant_{}", MAX_LISTED_AGENTS + 1)
        );
    }

    #[tokio::test]
    async fn signs_an_agent_out_of_an_organization_when_its_person_leaves_it() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let tokens = accounts
            .grant(&authorized.grant_for(member()))
            .await
            .unwrap()
            .unwrap();
        let code = accounts
            .issue_code(&authorized.code_for(admin()))
            .await
            .unwrap()
            .unwrap();
        sqlx::query("DELETE FROM memberships WHERE tenant_id = $1 AND person_id = $2")
            .bind(authorized.tenant.as_str())
            .bind(member().as_str())
            .execute(authorized.fixture.pool())
            .await
            .unwrap();

        assert_eq!(
            accounts.agent(tokens.access_token.expose()).await.unwrap(),
            None
        );
        assert!(
            accounts
                .refresh(tokens.refresh_token.expose(), &authorized.client.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            accounts
                .grant(&authorized.grant_for(member()))
                .await
                .unwrap()
                .is_none()
        );
        // The admin's code is theirs, and stays.
        assert!(accounts.redeem_code(code.expose()).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn lists_a_persons_agents_in_each_of_their_organizations_newest_first() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let other = new_organization(authorized.fixture.pool(), "org_other").await;
        sqlx::query("UPDATE tenants SET name = 'Other' WHERE id = $1")
            .bind(other.as_str())
            .execute(authorized.fixture.pool())
            .await
            .unwrap();
        let cursor = accounts
            .register_client("Cursor", &[REDIRECT.to_owned()])
            .await
            .unwrap();
        accounts
            .grant(&authorized.grant_for(admin()))
            .await
            .unwrap()
            .unwrap();
        authorized.fixture.advance(1000);
        accounts
            .grant(&GrantRequest {
                client: cursor.id.clone(),
                tenant: other.clone(),
                person: admin(),
            })
            .await
            .unwrap()
            .unwrap();
        // The member's agent is theirs alone.
        accounts
            .grant(&authorized.grant_for(member()))
            .await
            .unwrap()
            .unwrap();

        let agents = accounts.connected_agents(&admin()).await.unwrap();

        let seen: Vec<_> = agents
            .iter()
            .map(|agent| {
                (
                    agent.name.as_str(),
                    agent.organization.id.as_str(),
                    agent.organization.name.as_str(),
                    agent.created_at.get(),
                    agent.expires_at.get(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "Cursor",
                    "org_other",
                    "Other",
                    start() + 1000,
                    start() + 1000 + GRANT_LIFETIME_MS
                ),
                (
                    "Claude Code",
                    "org_test",
                    "Test",
                    start(),
                    start() + GRANT_LIFETIME_MS
                ),
            ]
        );
        assert!(
            agents
                .iter()
                .all(|agent| agent.id.as_str().starts_with("grant_"))
        );
        assert_eq!(accounts.connected_agents(&member()).await.unwrap().len(), 1);

        // A grant that ran out is no longer listed.
        authorized.fixture.set_time(start() + GRANT_LIFETIME_MS);
        let left: Vec<_> = accounts
            .connected_agents(&admin())
            .await
            .unwrap()
            .into_iter()
            .map(|agent| agent.name)
            .collect();
        assert_eq!(left, ["Cursor"]);
    }

    #[tokio::test]
    async fn disconnecting_an_agent_ends_its_tokens_at_once_and_only_its_persons_own() {
        let authorized = Authorized::new().await;
        let accounts = authorized.accounts();
        let client = &authorized.client.id;
        let tokens = accounts
            .grant(&authorized.grant_for(admin()))
            .await
            .unwrap()
            .unwrap();
        let theirs = accounts
            .grant(&authorized.grant_for(member()))
            .await
            .unwrap()
            .unwrap();
        let [ours] = accounts
            .connected_agents(&admin())
            .await
            .unwrap()
            .try_into()
            .unwrap();
        let [member_agent] = accounts
            .connected_agents(&member())
            .await
            .unwrap()
            .try_into()
            .unwrap();

        // Someone else's agent is not found, and keeps working.
        assert!(
            !accounts
                .disconnect_agent(&admin(), &member_agent.id)
                .await
                .unwrap()
        );
        assert!(
            accounts
                .agent(theirs.access_token.expose())
                .await
                .unwrap()
                .is_some()
        );

        assert!(accounts.disconnect_agent(&admin(), &ours.id).await.unwrap());
        assert_eq!(
            accounts.agent(tokens.access_token.expose()).await.unwrap(),
            None
        );
        assert!(
            accounts
                .refresh(tokens.refresh_token.expose(), client)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            accounts.connected_agents(&admin()).await.unwrap(),
            Vec::<ConnectedAgent>::new()
        );
        // Once gone, it is not found again.
        assert!(!accounts.disconnect_agent(&admin(), &ours.id).await.unwrap());
    }
}

mod making_an_organization {
    use super::*;

    /// Makes the organization `name` with the person with `email` as its admin, in one
    /// transaction, as `create-organization` does.
    async fn make(pool: &PgPool, name: &str, email: &str) -> TenantId {
        make_with(pool, name, email, &revisions().unwrap()).await
    }

    /// [`make`], given only `defaults`, as an organization made by an older build was.
    async fn make_with(pool: &PgPool, name: &str, email: &str, defaults: &[Revision]) -> TenantId {
        let mut transaction = pool.begin().await.unwrap();
        let admin = find_or_make_person(
            &mut transaction,
            &Email::parse(email).unwrap(),
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap();
        let tenant = new_organization_id(&mut rand::rng());
        create_organization(
            &mut transaction,
            &tenant,
            &OrganizationName::parse(name).unwrap(),
            &admin,
            defaults,
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();
        tenant
    }

    #[tokio::test]
    async fn makes_an_organization_with_its_first_admin_who_signs_in_by_their_email() {
        let fixture = Fixture::new().await;
        let email = "ada@example.test";
        let tenant = make(fixture.pool(), "Acme", email).await;
        let person = signed_in(
            &fixture
                .accounts
                .sign_in(&google("google-ada", email, None), &Closed)
                .await
                .unwrap(),
        );

        assert_eq!(
            fixture
                .accounts
                .account(&person)
                .await
                .unwrap()
                .organizations,
            [AccountOrganization {
                id: tenant.clone(),
                name: OrganizationName::parse("Acme").unwrap(),
                role: PersonRole::Admin,
            }]
        );
        let admins: i32 = sqlx::query_scalar("SELECT admins FROM tenants WHERE id = $1")
            .bind(tenant.as_str())
            .fetch_one(fixture.pool())
            .await
            .unwrap();
        assert_eq!(admins, 1);
    }

    #[tokio::test]
    async fn makes_an_existing_person_its_admin_without_making_another() {
        let fixture = Fixture::new().await;
        new_organization(fixture.pool(), "org_test").await;

        let tenant = make(fixture.pool(), "Acme", "member@example.test").await;

        let account = fixture.accounts.account(&member()).await.unwrap();
        let organizations: Vec<(&str, PersonRole)> = account
            .organizations
            .iter()
            .map(|each| (each.id.as_str(), each.role))
            .collect();
        assert_eq!(
            organizations,
            [
                (tenant.as_str(), PersonRole::Admin),
                ("org_test", PersonRole::Member)
            ]
        );
        assert_eq!(people(fixture.pool()).await, 2);
        // Its name stays what it was.
        assert_eq!(account.person.name.as_deref(), Some("Max Member"));
    }

    /// The tenant's meters, by id: id, vendor, vendor meter.
    async fn meters_of(pool: &PgPool, tenant: &TenantId) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT id, vendor, vendor_meter FROM meters WHERE tenant_id = $1 ORDER BY id COLLATE \"C\"",
        )
        .bind(tenant.as_str())
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// The tenant's history, in order: sequence, time, actor, change.
    async fn history_of(pool: &PgPool, tenant: &TenantId) -> Vec<(i64, i64, Actor, Change)> {
        let rows: Vec<(i64, i64, serde_json::Value, serde_json::Value)> = sqlx::query_as(
            "SELECT sequence, at, actor, change FROM changes WHERE tenant_id = $1 ORDER BY sequence",
        )
        .bind(tenant.as_str())
        .fetch_all(pool)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(sequence, at, actor, change)| {
                (
                    sequence,
                    at,
                    serde_json::from_value(actor).unwrap(),
                    serde_json::from_value(change).unwrap(),
                )
            })
            .collect()
    }

    /// What each of `defaults` records, in order: each revision's meters.
    fn changes_of(defaults: &[Revision]) -> Vec<Change> {
        defaults
            .iter()
            .flat_map(|revision| &revision.meters)
            .map(|meter| Change::MeterDefined {
                meter: meter.clone(),
            })
            .collect()
    }

    /// The tenant's prices, by meter: meter, start, micro-dollars, units.
    async fn prices_of(pool: &PgPool, tenant: &TenantId) -> Vec<(String, i64, i64, i64)> {
        sqlx::query_as(
            "SELECT meter_id, starts_at, microdollars, units FROM prices
             WHERE tenant_id = $1 ORDER BY meter_id COLLATE \"C\", starts_at",
        )
        .bind(tenant.as_str())
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// How many revisions of the defaults the tenant has had.
    async fn defaults_of(pool: &PgPool, tenant: &TenantId) -> i32 {
        sqlx::query_scalar("SELECT defaults FROM tenants WHERE id = $1")
            .bind(tenant.as_str())
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn gives_it_every_revision_of_the_defaults_recorded_as_made_by_tidegate() {
        let fixture = Fixture::new().await;

        let tenant = make(fixture.pool(), "Acme", "ada@example.test").await;

        let defaults = revisions().unwrap();
        let mut expected: Vec<(String, String, String)> = defaults
            .iter()
            .flat_map(|revision| &revision.meters)
            .map(|meter| {
                (
                    meter.id.as_str().to_owned(),
                    meter.vendor.as_str().to_owned(),
                    meter.vendor_meter.as_str().to_owned(),
                )
            })
            .collect();
        expected.sort();
        assert_eq!(meters_of(fixture.pool(), &tenant).await, expected);
        // None of its own prices: the list prices are the deployment's, read through
        // `tenant_prices`, never copied in.
        assert_eq!(prices_of(fixture.pool(), &tenant).await, []);
        // Each revision's meters, in the list's order, numbered from 1, at the moment it was made.
        let tidegate = Actor::deployment(ActorLabel::tidegate());
        let recorded: Vec<(i64, i64, Actor, Change)> = changes_of(&defaults)
            .into_iter()
            .zip(1..)
            .map(|(change, sequence)| (sequence, start(), tidegate.clone(), change))
            .collect();
        assert_eq!(history_of(fixture.pool(), &tenant).await, recorded);
        let last_change: i64 = sqlx::query_scalar("SELECT last_change FROM tenants WHERE id = $1")
            .bind(tenant.as_str())
            .fetch_one(fixture.pool())
            .await
            .unwrap();
        assert_eq!(last_change, i64::try_from(recorded.len()).unwrap());
        assert_eq!(
            defaults_of(fixture.pool(), &tenant).await,
            i32::try_from(defaults.len()).unwrap()
        );
    }

    #[tokio::test]
    async fn gives_each_organization_the_revisions_it_lacks_and_no_meter_it_removed_or_has() {
        let fixture = Fixture::new().await;
        let defaults = revisions().unwrap();
        let latest = i32::try_from(defaults.len()).unwrap();
        let older = make_with(fixture.pool(), "Older", "ada@example.test", &defaults[..1]).await;
        let empty = make_with(fixture.pool(), "Empty", "ada@example.test", &[]).await;
        let current = make(fixture.pool(), "Current", "ada@example.test").await;
        // The older organization removed one of revision 1's meters, and defined a meter of its
        // own under an id revision 2 also defines.
        let removed = defaults[0].meters[0].id.as_str();
        let own = defaults[1].meters[0].id.as_str();
        sqlx::query("DELETE FROM meters WHERE tenant_id = $1 AND id = $2")
            .bind(older.as_str())
            .bind(removed)
            .execute(fixture.pool())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO meters (tenant_id, id, vendor, vendor_meter) VALUES ($1, $2, 'mine', 'mine')",
        )
        .bind(older.as_str())
        .bind(own)
        .execute(fixture.pool())
        .await
        .unwrap();
        let older_before = history_of(fixture.pool(), &older).await;
        let current_before = history_of(fixture.pool(), &current).await;
        let later = Timestamp::new(start() + 60_000).unwrap();

        assert_eq!(
            give_defaults(fixture.pool(), &defaults, later)
                .await
                .unwrap(),
            2
        );

        let tidegate = Actor::deployment(ActorLabel::tidegate());
        // The older organization: every revision after the first, but for the meter it already
        // has, which keeps its own definition; the meter it removed stays removed.
        let revisions: Vec<Revision> = defaults[1..]
            .iter()
            .cloned()
            .map(|mut revision| {
                revision.meters.retain(|meter| meter.id.as_str() != own);
                revision
            })
            .collect();
        let given: Vec<(i64, i64, Actor, Change)> = changes_of(&revisions)
            .into_iter()
            .zip(i64::try_from(older_before.len()).unwrap() + 1..)
            .map(|(change, sequence)| (sequence, later.get(), tidegate.clone(), change))
            .collect();
        let mut expected = older_before.clone();
        expected.extend(given);
        assert_eq!(history_of(fixture.pool(), &older).await, expected);
        let older_meters = meters_of(fixture.pool(), &older).await;
        assert!(!older_meters.iter().any(|(id, _, _)| id == removed));
        assert!(older_meters.contains(&(own.to_owned(), "mine".to_owned(), "mine".to_owned())));
        // The empty one: every revision, as a new organization gets them.
        let recorded: Vec<(i64, i64, Actor, Change)> = changes_of(&defaults)
            .into_iter()
            .zip(1..)
            .map(|(change, sequence)| (sequence, later.get(), tidegate.clone(), change))
            .collect();
        assert_eq!(history_of(fixture.pool(), &empty).await, recorded);
        // The current one: nothing.
        assert_eq!(history_of(fixture.pool(), &current).await, current_before);
        for tenant in [&older, &empty, &current] {
            assert_eq!(defaults_of(fixture.pool(), tenant).await, latest);
        }

        // A second run finds every organization up to date.
        assert_eq!(
            give_defaults(fixture.pool(), &defaults, later)
                .await
                .unwrap(),
            0
        );
        assert_eq!(history_of(fixture.pool(), &older).await, expected);
    }

    #[tokio::test]
    async fn overlapping_runs_give_each_revision_once() {
        let fixture = Fixture::new().await;
        let defaults = revisions().unwrap();
        let tenant = make_with(fixture.pool(), "Empty", "ada@example.test", &[]).await;
        let now = Timestamp::new(start()).unwrap();

        let (first, second) = tokio::join!(
            give_defaults(fixture.pool(), &defaults, now),
            give_defaults(fixture.pool(), &defaults, now)
        );

        assert_eq!(first.unwrap() + second.unwrap(), 1);
        assert_eq!(
            history_of(fixture.pool(), &tenant).await.len(),
            changes_of(&defaults).len()
        );
    }

    #[tokio::test]
    async fn gives_a_purged_organization_nothing() {
        let fixture = Fixture::new().await;
        let tenant = make_with(fixture.pool(), "Gone", "ada@example.test", &[]).await;
        sqlx::query("UPDATE tenants SET purged_at = 1 WHERE id = $1")
            .bind(tenant.as_str())
            .execute(fixture.pool())
            .await
            .unwrap();

        let given = give_defaults(
            fixture.pool(),
            &revisions().unwrap(),
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap();

        assert_eq!(given, 0);
        assert_eq!(meters_of(fixture.pool(), &tenant).await, []);
        assert_eq!(defaults_of(fixture.pool(), &tenant).await, 0);
    }

    #[tokio::test]
    async fn with_no_meters_defines_none_and_records_nothing() {
        let fixture = Fixture::new().await;
        let mut transaction = fixture.pool().begin().await.unwrap();
        let admin = find_or_make_person(
            &mut transaction,
            &Email::parse("ada@example.test").unwrap(),
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap();

        let tenant = new_organization_id(&mut rand::rng());
        create_organization(
            &mut transaction,
            &tenant,
            &OrganizationName::parse("Acme").unwrap(),
            &admin,
            &[],
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();

        assert_eq!(meters_of(fixture.pool(), &tenant).await, []);
        assert_eq!(history_of(fixture.pool(), &tenant).await, []);
        assert_eq!(defaults_of(fixture.pool(), &tenant).await, 0);
    }

    #[tokio::test]
    async fn refuses_an_id_an_organization_has_and_leaves_that_one_and_the_admin_unmade() {
        let fixture = Fixture::new().await;
        let made = make(fixture.pool(), "Acme", "ada@example.test").await;
        let history = history_of(fixture.pool(), &made).await;

        let mut transaction = fixture.pool().begin().await.unwrap();
        let admin = find_or_make_person(
            &mut transaction,
            &Email::parse("bea@example.test").unwrap(),
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap();
        let refused = create_organization(
            &mut transaction,
            &made,
            &OrganizationName::parse("Beluga").unwrap(),
            &admin,
            &revisions().unwrap(),
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap_err();
        drop(transaction);

        assert!(
            matches!(&refused, AccountsError::OrganizationExists { organization } if *organization == made),
            "{refused:?}"
        );
        let (name, people): (String, i64) = sqlx::query_as(
            "SELECT t.name, (SELECT count(*) FROM people) FROM tenants t WHERE t.id = $1",
        )
        .bind(made.as_str())
        .fetch_one(fixture.pool())
        .await
        .unwrap();
        assert_eq!((name.as_str(), people), ("Acme", 1));
        assert_eq!(history_of(fixture.pool(), &made).await, history);
    }

    #[tokio::test]
    async fn refuses_an_admin_who_is_no_person() {
        let fixture = Fixture::new().await;
        let mut transaction = fixture.pool().begin().await.unwrap();

        let refused = create_organization(
            &mut transaction,
            &new_organization_id(&mut rand::rng()),
            &OrganizationName::parse("Acme").unwrap(),
            &PersonId::parse("user_nobody").unwrap(),
            &revisions().unwrap(),
            Timestamp::new(start()).unwrap(),
        )
        .await
        .unwrap_err();

        assert!(
            matches!(&refused, AccountsError::AdminErased { person } if person.as_str() == "user_nobody"),
            "{refused:?}"
        );
    }
}
