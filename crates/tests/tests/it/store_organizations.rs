//! The reads across organizations, and of people by id and email, that an operator's commands
//! and a deployment's own code use instead of SQL of their own.

use tidegate_domain::credentials::new_organization_id;
use tidegate_domain::ids::{Email, OrganizationName, PersonId, TenantId};
use tidegate_domain::num::Timestamp;
use tidegate_store::accounts::{Accounts, Person, create_organization, find_or_make_person};
use tidegate_store::clock::Clock;
use tidegate_store::organizations::{
    Organization, admins, hosted_domain_signed_in, member_count, organizations, request_count,
};

use crate::support::TestDatabase;

fn at(iso: &str) -> Timestamp {
    Timestamp::try_from(iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()).unwrap()
}

fn email(text: &str) -> Email {
    Email::parse(text).unwrap()
}

/// Makes the organization `name` with `admin` as its admin.
async fn organization(database: &TestDatabase, name: &str, admin: &str) -> TenantId {
    let mut transaction = database.pool.begin().await.unwrap();
    let person = find_or_make_person(&mut transaction, &email(admin), at("2026-12-01T00:00Z"))
        .await
        .unwrap();
    let tenant = new_organization_id(&mut rand::rng());
    create_organization(
        &mut transaction,
        &tenant,
        &OrganizationName::parse(name).unwrap(),
        &person,
        &[],
        at("2026-12-01T00:00Z"),
    )
    .await
    .unwrap();
    transaction.commit().await.unwrap();
    tenant
}

/// The id of the person with `address`.
async fn person_id(database: &TestDatabase, address: &str) -> PersonId {
    let id: String = sqlx::query_scalar("SELECT id FROM people WHERE email = $1")
        .bind(address)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    PersonId::parse(&id).unwrap()
}

/// Adds the person with `address`, made if no person has it, to `tenant` with `role`. A fixture
/// in SQL: the API's own call would need a caller and a history.
async fn add(database: &TestDatabase, tenant: &TenantId, address: &str, role: &str) {
    sqlx::query(
        "INSERT INTO people (id, email, name, created_at)
         VALUES ('user_' || md5($1), $1, NULL, 0) ON CONFLICT (email) DO NOTHING",
    )
    .bind(address)
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO memberships (tenant_id, person_id, role)
         SELECT $1, id, $3 FROM people WHERE email = $2",
    )
    .bind(tenant.as_str())
    .bind(address)
    .bind(role)
    .execute(&database.pool)
    .await
    .unwrap();
    if role == "admin" {
        sqlx::query("UPDATE tenants SET admins = admins + 1 WHERE id = $1")
            .bind(tenant.as_str())
            .execute(&database.pool)
            .await
            .unwrap();
    }
}

/// Records a reservation `id` of `tenant`'s made at `when`. A fixture in SQL: the count reads
/// only the reservation's row.
async fn reserve(database: &TestDatabase, tenant: &TenantId, id: &str, when: Timestamp) {
    sqlx::query(
        "INSERT INTO reservations (tenant_id, id, app_id, environment, labels, reserved_at)
         VALUES ($1, $2, NULL, 'production', '{}', $3)",
    )
    .bind(tenant.as_str())
    .bind(id)
    .bind(when.get())
    .execute(&database.pool)
    .await
    .unwrap();
}

/// Records that a budget denied one of `tenant`'s reservations `when`. A fixture in SQL, as
/// [`reserve`] is.
async fn deny(database: &TestDatabase, tenant: &TenantId, when: Timestamp) {
    sqlx::query("INSERT INTO denials (tenant_id, denied_at) VALUES ($1, $2)")
        .bind(tenant.as_str())
        .bind(when.get())
        .execute(&database.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn lists_every_organization_by_name_then_id() {
    let database = TestDatabase::new().await;
    assert_eq!(organizations(&database.pool).await.unwrap(), []);

    let beluga = organization(&database, "Beluga", "ada@example.test").await;
    let attune = organization(&database, "Attune", "ada@example.test").await;
    let second = organization(&database, "Attune", "bob@example.test").await;

    let listed = organizations(&database.pool).await.unwrap();
    let (first, other) = if attune.as_str() < second.as_str() {
        (attune, second)
    } else {
        (second, attune)
    };
    let named = |id: TenantId, name: &str| Organization {
        id,
        name: OrganizationName::parse(name).unwrap(),
        purged_at: None,
    };
    assert_eq!(
        listed,
        [
            named(first, "Attune"),
            named(other, "Attune"),
            named(beluga, "Beluga"),
        ]
    );
}

#[tokio::test]
async fn finds_an_organizations_admins_by_email_and_counts_everyone_in_it() {
    let database = TestDatabase::new().await;
    let tenant = organization(&database, "Attune", "zoe@example.test").await;
    add(&database, &tenant, "ada@example.test", "admin").await;
    add(&database, &tenant, "bob@example.test", "member").await;
    add(&database, &tenant, "cy@example.test", "member").await;
    // Someone in another organization only is in neither count.
    let other = organization(&database, "Beluga", "eve@example.test").await;
    add(&database, &other, "bob@example.test", "admin").await;

    let found = admins(&database.pool, &tenant).await.unwrap();
    assert_eq!(
        found,
        [
            Person {
                id: person_id(&database, "ada@example.test").await,
                email: "ada@example.test".to_owned(),
                name: None,
            },
            Person {
                id: person_id(&database, "zoe@example.test").await,
                email: "zoe@example.test".to_owned(),
                name: None,
            },
        ]
    );
    assert_eq!(member_count(&database.pool, &tenant).await.unwrap(), 4);
    assert_eq!(member_count(&database.pool, &other).await.unwrap(), 2);

    let nowhere = TenantId::parse("org_nowhere").unwrap();
    assert_eq!(admins(&database.pool, &nowhere).await.unwrap(), []);
    assert_eq!(member_count(&database.pool, &nowhere).await.unwrap(), 0);
}

#[tokio::test]
async fn counts_an_organizations_requests_made_from_the_start_of_a_range_up_to_its_end() {
    let database = TestDatabase::new().await;
    let tenant = organization(&database, "Attune", "ada@example.test").await;
    let other = organization(&database, "Beluga", "ada@example.test").await;
    reserve(&database, &tenant, "before", at("2026-11-30T23:59:59.999Z")).await;
    reserve(&database, &tenant, "first", at("2026-12-01T00:00Z")).await;
    reserve(&database, &tenant, "middle", at("2026-12-15T12:00Z")).await;
    reserve(&database, &tenant, "last", at("2026-12-31T23:59:59.999Z")).await;
    reserve(&database, &tenant, "after", at("2027-01-01T00:00Z")).await;
    reserve(&database, &other, "theirs", at("2026-12-15T12:00Z")).await;
    // Denials count beside grants, two in the same moment twice.
    deny(&database, &tenant, at("2026-11-30T23:59:59.999Z")).await;
    deny(&database, &tenant, at("2026-12-01T00:00Z")).await;
    deny(&database, &tenant, at("2026-12-20T00:00Z")).await;
    deny(&database, &tenant, at("2026-12-20T00:00Z")).await;
    deny(&database, &tenant, at("2027-01-01T00:00Z")).await;
    deny(&database, &other, at("2026-12-20T00:00Z")).await;

    let count = |from: &str, to: &str| request_count(&database.pool, &tenant, at(from), at(to));
    assert_eq!(
        count("2026-12-01T00:00Z", "2027-01-01T00:00Z")
            .await
            .unwrap(),
        6
    );
    assert_eq!(
        count("2026-11-01T00:00Z", "2026-12-01T00:00Z")
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        count("2026-12-15T12:00Z", "2026-12-15T12:00Z")
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn finds_a_person_by_their_id_or_their_email() {
    let database = TestDatabase::new().await;
    organization(&database, "Attune", "ada@example.test").await;
    let accounts = Accounts::new(database.pool.clone(), Clock::system());
    let ada = Person {
        id: person_id(&database, "ada@example.test").await,
        email: "ada@example.test".to_owned(),
        name: None,
    };

    assert_eq!(accounts.person(&ada.id).await.unwrap(), Some(ada.clone()));
    assert_eq!(
        accounts
            .person_by_email(&email("ada@example.test"))
            .await
            .unwrap(),
        Some(ada)
    );
    assert_eq!(
        accounts
            .person(&PersonId::parse("user_nobody").unwrap())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        accounts
            .person_by_email(&email("bob@example.test"))
            .await
            .unwrap(),
        None
    );
}

/// Records a session of the person with `address`, lasting until `expires`, whose sign-in named
/// `domain` as its hosted domain. A fixture in SQL: the read sees only the session's row.
async fn session(database: &TestDatabase, address: &str, domain: Option<&str>, expires: Timestamp) {
    sqlx::query(
        "INSERT INTO sessions
           (hash, person_id, created_at, expires_at, provider, email, hosted_domain)
         SELECT md5(random()::text), id, 0, $3, 'google', email, $2 FROM people WHERE email = $1",
    )
    .bind(address)
    .bind(domain)
    .bind(expires.get())
    .execute(&database.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn finds_whether_an_organizations_own_people_signed_in_with_a_hosted_domain() {
    let database = TestDatabase::new().await;
    let now = at("2026-12-03T00:00Z");
    let later = at("2026-12-04T00:00Z");
    let attune = organization(&database, "Attune", "ada@example.test").await;
    add(&database, &attune, "bob@example.test", "member").await;
    let beluga = organization(&database, "Beluga", "eve@other.test").await;
    let signed_in = async |tenant: &TenantId, domain: &str| {
        hosted_domain_signed_in(&database.pool, tenant, domain, now)
            .await
            .unwrap()
    };

    // A session that named no hosted domain vouches for none.
    session(&database, "ada@example.test", None, later).await;
    assert!(!signed_in(&attune, "example.test").await);

    // A live one that named it does, whatever the case it is asked in.
    session(&database, "bob@example.test", Some("example.test"), later).await;
    assert!(signed_in(&attune, "example.test").await);
    assert!(signed_in(&attune, "Example.TEST").await);

    // One that has ended, even at this very moment, doesn't.
    session(&database, "ada@example.test", Some("ended.test"), now).await;
    assert!(!signed_in(&attune, "ended.test").await);

    // Another organization's people count only for it.
    session(&database, "eve@other.test", Some("other.test"), later).await;
    assert!(signed_in(&beluga, "other.test").await);
    assert!(!signed_in(&attune, "other.test").await);
    assert!(!signed_in(&beluga, "example.test").await);
}
