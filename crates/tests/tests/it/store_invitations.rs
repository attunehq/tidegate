//! Invitation mail in the store (DESIGN.md, "Alerts", and "Deliberate absences"): adding a person
//! mails them, once, within the day's caps on their mailbox and on the admin who added them,
//! and erasing an admin deletes the invitations that name them.

use serde_json::json;
use sqlx::PgPool;
use tidegate_domain::ids::TenantId;
use tidegate_domain::model::AddedMember;
use tidegate_domain::policy::Closed;
use tidegate_domain::site::Origin;
use tidegate_store::ending::{self, Erasure};

use crate::store_ledger_fixture::{
    DAY, HOUR, Org, admin, admin_id, allowed, decode, new_member, new_organization, october,
};

fn origin() -> Origin {
    Origin::parse("https://tidegate.example.test").unwrap()
}

/// Adds `email` as a member of `tenant`, as the admin, on a deployment that sends mail when
/// `mail_on` is set, with the rest of the request (`mail`) from `fields`.
async fn add_with(
    org: &Org,
    tenant: &TenantId,
    email: &str,
    mail_on: bool,
    fields: serde_json::Value,
) -> AddedMember {
    let origin = origin();
    let mut request = json!({ "email": email, "role": "member" });
    for (key, value) in fields.as_object().unwrap() {
        request[key] = value.clone();
    }
    allowed(
        org.tenants
            .get(tenant.clone())
            .add_member(
                &admin(),
                &new_member(request),
                &Closed,
                mail_on.then_some(&origin),
            )
            .await,
    )
    .unwrap()
}

/// Adds `email` as a member of `tenant`, as the admin, on a deployment that sends mail when
/// `mail_on` is set, mailing them by default.
async fn add(org: &Org, tenant: &TenantId, email: &str, mail_on: bool) -> AddedMember {
    add_with(org, tenant, email, mail_on, json!({})).await
}

/// The invitation mail queued: its recipient, who asked for it, and its subject, oldest first.
async fn invitations(pool: &PgPool) -> Vec<(String, Option<String>, String)> {
    sqlx::query_as(
        "SELECT recipient, requested_by, subject FROM outbox WHERE kind = 'invitation' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Queues `count` invitations to `recipient`, at the word of `by`, from no organization, at `at`.
async fn mailed_elsewhere(pool: &PgPool, recipient: &str, by: Option<&str>, count: i32, at: i64) {
    sqlx::query(
        "INSERT INTO outbox (recipient, subject, body, kind, requested_by, created_at, due_at)
         SELECT $1, 'subject', 'body', 'invitation', $2, $3, $3 FROM generate_series(1, $4)",
    )
    .bind(recipient)
    .bind(by)
    .bind(at)
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn adding_a_person_mails_them_once_naming_the_admin_and_the_organization() {
    let org = Org::new(october() + 9 * HOUR).await;
    let pool = &org.database.pool;

    let added = add(&org, &org.id, "sam@example.test", true).await;
    let again = add(&org, &org.id, "sam@example.test", true).await;
    let unmailed = add(&org, &org.id, "lee@example.test", false).await;
    let declined = add_with(
        &org,
        &org.id,
        "kim@example.test",
        true,
        json!({ "mail": false }),
    )
    .await;
    let asked = add_with(
        &org,
        &org.id,
        "jo@example.test",
        false,
        json!({ "mail": true }),
    )
    .await;

    assert!(added.mailed);
    assert!(!again.mailed, "a member already isn't mailed again");
    assert_eq!(again.member, added.member);
    assert!(!unmailed.mailed, "a deployment without mail mails no one");
    assert!(
        !declined.mailed,
        "an admin who says they'll tell them isn't overruled"
    );
    assert!(
        !asked.mailed,
        "asking a deployment without mail mails no one"
    );
    assert_eq!(
        invitations(pool).await,
        [(
            "sam@example.test".to_owned(),
            Some("user_admin".to_owned()),
            "[Tidegate] Ada Admin added you to Test".to_owned()
        )]
    );
    let body: String = sqlx::query_scalar("SELECT body FROM outbox")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(
        body.starts_with(
            "Ada Admin (admin@example.test) added sam@example.test to Test on Tidegate, as a \
             member.\n"
        ),
        "{body}"
    );
    assert!(
        body.contains("\nhttps://tidegate.example.test/\n"),
        "{body}"
    );
}

#[tokio::test]
async fn an_admin_whose_email_on_file_is_no_longer_one_it_would_take_can_still_add_people() {
    let org = Org::new(october() + 9 * HOUR).await;
    let pool = &org.database.pool;
    sqlx::query("UPDATE people SET email = 'ü@example.test' WHERE id = 'user_admin'")
        .execute(pool)
        .await
        .unwrap();

    assert!(add(&org, &org.id, "sam@example.test", true).await.mailed);

    let body: String = sqlx::query_scalar("SELECT body FROM outbox")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(
        body.starts_with("Ada Admin (ü@example.test) added sam@example.test"),
        "{body}"
    );
}

#[tokio::test]
async fn an_address_gets_three_invitations_a_day_from_every_organization_and_more_are_added_unmailed()
 {
    let org = Org::new(october() + 9 * HOUR).await;
    let pool = &org.database.pool;
    let now = org.clock.get();
    // Two from others today, and many more over a day ago, which no longer count.
    mailed_elsewhere(pool, "sam@example.test", None, 2, now - HOUR).await;
    mailed_elsewhere(pool, "sam@example.test", None, 9, now - DAY).await;
    let elsewhere = new_organization(pool).await;

    let third = add(&org, &org.id, "sam@example.test", true).await;
    let fourth = add(&org, &elsewhere, "sam@example.test", true).await;

    assert!(third.mailed);
    assert!(!fourth.mailed);
    assert_eq!(
        fourth.member.email.as_str(),
        "sam@example.test",
        "the cap leaves the person added"
    );
    assert_eq!(invitations(pool).await.len(), 2 + 9 + 1);
    // A day after the first two, one more may go.
    org.clock.advance(DAY - HOUR + 1);
    let elsewhere_again = new_organization(pool).await;
    assert!(
        add(&org, &elsewhere_again, "sam@example.test", true)
            .await
            .mailed
    );
}

#[tokio::test]
async fn an_address_counts_every_invitation_to_its_mailbox_whatever_name_it_was_given() {
    let org = Org::new(october() + 9 * HOUR).await;
    let mut mailed = Vec::new();
    for address in [
        "sam@example.test",
        "sam+1@example.test",
        "sam+2@example.test",
        "sam+3@example.test",
        // A dot is part of the name anywhere but at Gmail, so this is someone else.
        "s.am@example.test",
        "ada.l@gmail.com",
        "a.dal@gmail.com",
        "adal+x@googlemail.com",
        "adal@gmail.com",
    ] {
        if add(&org, &org.id, address, true).await.mailed {
            mailed.push(address);
        }
    }

    let expected = [
        "sam@example.test",
        "sam+1@example.test",
        "sam+2@example.test",
        "s.am@example.test",
        "ada.l@gmail.com",
        "a.dal@gmail.com",
        "adal+x@googlemail.com",
    ];
    assert_eq!(mailed, expected);
    // Each went to the address as given, not to the mailbox it was counted by.
    let recipients: Vec<String> = invitations(&org.database.pool)
        .await
        .into_iter()
        .map(|(recipient, _, _)| recipient)
        .collect();
    assert_eq!(recipients, expected);
}

#[tokio::test]
async fn an_admin_has_fifty_invitations_mailed_a_day_across_every_organization() {
    let org = Org::new(october() + 9 * HOUR).await;
    let pool = &org.database.pool;
    let now = org.clock.get();
    // 49 already today from the admin, from another organization; another admin's don't count.
    mailed_elsewhere(
        pool,
        "x@example.test",
        Some(admin_id().as_str()),
        49,
        now - HOUR,
    )
    .await;
    mailed_elsewhere(pool, "y@example.test", Some("user_member"), 5, now - HOUR).await;
    let elsewhere = new_organization(pool).await;

    let fiftieth = add(&org, &org.id, "a@example.test", true).await;
    let fifty_first = add(&org, &elsewhere, "b@example.test", true).await;

    assert!(fiftieth.mailed);
    assert!(!fifty_first.mailed);
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM memberships WHERE tenant_id = $1")
        .bind(elsewhere.as_str())
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(members, 3, "the cap leaves the person added");
}

#[tokio::test]
async fn erasing_an_admin_deletes_the_invitations_that_name_them() {
    let org = Org::new(october() + 9 * HOUR).await;
    let pool = &org.database.pool;
    sqlx::query("INSERT INTO people (id, email, name, created_at) VALUES ('user_gone', 'gone@example.test', 'Gone', 0)")
        .execute(pool)
        .await
        .unwrap();
    let now = org.clock.get();
    mailed_elsewhere(pool, "sam@example.test", Some("user_gone"), 2, now).await;
    mailed_elsewhere(pool, "lee@example.test", Some(admin_id().as_str()), 1, now).await;

    let Erasure::Erased(erased) = ending::erase_person(pool, &decode(json!("user_gone")))
        .await
        .unwrap()
    else {
        panic!("not erased");
    };

    assert_eq!(erased.mail, 2);
    assert_eq!(
        invitations(pool).await,
        [(
            "lee@example.test".to_owned(),
            Some("user_admin".to_owned()),
            "subject".to_owned()
        )]
    );
}
