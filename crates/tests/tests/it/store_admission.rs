//! A deployment's admission policy and its own operations on a tenant: who stands in, what is
//! admitted, what follows admission, the permit a call holds, the history a deployment records,
//! and the operations it runs in a tenant's transaction, by a caller's role, by its own rule for
//! an actor it vouches for, and for a person who isn't a member.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use sqlx::{PgConnection, PgPool};
use tidegate_domain::access::{
    CapabilityKind, CapabilitySet, Define, Delegable, Grant, Keys, Read, Refusal, Refused, Role,
    SignedIn, StandIn,
};
use tidegate_domain::errors::{NotAdmitted, Unavailable};
use tidegate_domain::ids::{ActorLabel, Email, Kind, PersonId, Summary};
use tidegate_domain::model::SignInProvider;
use tidegate_domain::model::{Actor, Change, DeploymentEntry, PersonRole, Through};
use tidegate_domain::num::Timestamp;
use tidegate_domain::policy::Closed;
use tidegate_store::admission::{
    Admission, BoxError, BoxFuture, Call, Needs, Permit, StandInQuestion,
};
use tidegate_store::extension::Extension;
use tidegate_store::tenants::{Called, StoreError, Tenant, Tenants};
use tokio::sync::Notify;

use crate::store_ledger_fixture::{
    Org, admin, allowed, create_key, decode, member, new_member, october, refusal,
};
use crate::store_support::statements;
use crate::support::session_caller;

/// What the test deployment's history entries and stand-ins are called.
pub const STAFF: &str = "staff";

/// What the history shows for the person standing in.
pub const SAM: &str = "Sam Lee (Example staff)";

/// The person who isn't a member, whom the test deployment lets stand in.
pub fn outsider_id() -> PersonId {
    decode(json!("user_outsider"))
}

/// The outsider, signed in with a session.
pub fn outsider() -> tidegate_domain::access::Caller {
    session_caller(outsider_id())
}

/// A test deployment's admission policy. A person stands in where the deployment's
/// `test_stand_ins` table says, with `capabilities`; it can hold every organization read-only,
/// or refuse every call as over capacity; it records each person's first admitted call standing
/// in, in `test_visits`, and notes it in the history; and it counts the permits it gave that are
/// still held, and the hooks it ran.
#[derive(Debug)]
pub struct TestPolicy {
    /// What a stand-in may do.
    pub capabilities: CapabilitySet,
    /// Whether every call that needs more than reading is refused, as in maintenance.
    pub read_only: AtomicBool,
    /// Whether every call is refused as over capacity, to retry after 7 seconds.
    pub busy: AtomicBool,
    /// The permits given and not yet dropped.
    pub permits: Arc<AtomicUsize>,
    /// The pool whose connections each permit, as it is dropped, counts as still checked out, if
    /// a test watches one.
    pub watched: Mutex<Option<PgPool>>,
    /// How many of the watched pool's connections were checked out as each permit was dropped.
    pub out_at_release: Arc<Mutex<Vec<usize>>>,
    /// The hooks run.
    pub hooks: AtomicUsize,
    /// What each admitted call needed, in order.
    pub admitted: Mutex<Vec<String>>,
}

impl TestPolicy {
    /// The policy, letting stand-ins read, define, and audit.
    pub fn new() -> Self {
        Self::with(CapabilitySet::of([
            Delegable::Read,
            Delegable::Define,
            Delegable::Audit,
        ]))
    }

    /// The policy, letting stand-ins do what `capabilities` holds.
    pub fn with(capabilities: CapabilitySet) -> Self {
        Self {
            capabilities,
            read_only: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            permits: Arc::new(AtomicUsize::new(0)),
            watched: Mutex::new(None),
            out_at_release: Arc::new(Mutex::new(Vec::new())),
            hooks: AtomicUsize::new(0),
            admitted: Mutex::new(Vec::new()),
        }
    }

    /// The deployment's tables, in the test's database, with the outsider allowed to stand in
    /// for `tenant`, and the outsider a person, as signing in would have made them.
    pub async fn install(pool: &PgPool, tenant: &str) {
        for statement in [
            "CREATE TABLE test_stand_ins (tenant_id text, person_id text, PRIMARY KEY (tenant_id, person_id))",
            "CREATE TABLE test_visits (tenant_id text, person_id text, PRIMARY KEY (tenant_id, person_id))",
            "CREATE TABLE test_notes (tenant_id text, note text)",
            "INSERT INTO people (id, email, name, created_at)
             VALUES ('user_outsider', 'outsider@example.test', 'Sam Lee', 0)",
        ] {
            sqlx::query(statement).execute(pool).await.unwrap();
        }
        sqlx::query("INSERT INTO test_stand_ins VALUES ($1, 'user_outsider')")
            .bind(tenant)
            .execute(pool)
            .await
            .unwrap();
    }

    /// What admitted calls needed, in order, as words.
    pub fn admitted(&self) -> Vec<String> {
        self.admitted.lock().unwrap().clone()
    }
}

/// What a permit holds: one count of the policy's live permits, given back when it is dropped,
/// and the watched pool, if any, whose checked-out connections it counts as it goes.
struct Held {
    permits: Arc<AtomicUsize>,
    watched: Option<(PgPool, Arc<Mutex<Vec<usize>>>)>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some((pool, out)) = &self.watched {
            let checked_out = pool.size() as usize - pool.num_idle();
            out.lock().unwrap().push(checked_out);
        }
        self.permits.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits, for up to five seconds, until every permit `permits` counts has been dropped: the runner
/// drops a call's permit once its connection is back in the pool, just after the call answers.
async fn all_dropped(permits: &AtomicUsize) {
    for _ in 0..500 {
        if permits.load(Ordering::SeqCst) == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{} permits still held", permits.load(Ordering::SeqCst));
}

/// `needs`, as words.
fn words(needs: Needs<'_>) -> String {
    match needs {
        Needs::Capability(capability) => format!("{capability:?}"),
        Needs::Operation { name, capability } => format!("{name} ({capability:?})"),
        Needs::Access => "access".to_owned(),
    }
}

impl Admission for TestPolicy {
    fn stand_in<'a>(
        &'a self,
        question: StandInQuestion<'a>,
    ) -> BoxFuture<'a, Result<Option<StandIn>, BoxError>> {
        Box::pin(async move {
            let found: Option<i32> = sqlx::query_scalar(if question.share {
                "SELECT 1 FROM test_stand_ins WHERE tenant_id = $1 AND person_id = $2 FOR SHARE"
            } else {
                "SELECT 1 FROM test_stand_ins WHERE tenant_id = $1 AND person_id = $2"
            })
            .bind(question.tenant.as_str())
            .bind(question.person.as_str())
            .fetch_optional(&mut *question.connection)
            .await?;
            Ok(match found {
                Some(_) => Some(StandIn {
                    capabilities: self.capabilities,
                    kind: Kind::parse(STAFF)?,
                    label: ActorLabel::parse(SAM)?,
                }),
                None => None,
            })
        })
    }

    fn admit(&self, call: &Call<'_>) -> Result<Permit, Refusal> {
        if self.busy.load(Ordering::SeqCst) {
            return Err(Refusal::Unavailable(Unavailable::new(
                "Too many calls to this organization are in flight.",
                Some("busy".to_owned()),
                Some(7),
            )));
        }
        let reads = match call.needs {
            Needs::Access => true,
            Needs::Capability(capability) | Needs::Operation { capability, .. } => {
                matches!(capability, CapabilityKind::Read | CapabilityKind::Audit)
            }
        };
        if self.read_only.load(Ordering::SeqCst) && !reads {
            return Err(Refusal::NotAdmitted(NotAdmitted::new(
                "This organization is read-only during maintenance.",
                Some("maintenance".to_owned()),
            )));
        }
        self.admitted.lock().unwrap().push(words(call.needs));
        self.permits.fetch_add(1, Ordering::SeqCst);
        let watched = self
            .watched
            .lock()
            .unwrap()
            .clone()
            .map(|pool| (pool, Arc::clone(&self.out_at_release)));
        Ok(Permit::new(Held {
            permits: Arc::clone(&self.permits),
            watched,
        }))
    }

    fn admitted<'a>(
        &'a self,
        call: &'a Call<'a>,
        extension: &'a mut Extension<'_, '_>,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.hooks.fetch_add(1, Ordering::SeqCst);
            let person = call.caller.person().ok_or("a stand-in is a person")?;
            let tenant = extension.tenant().clone();
            let visited =
                sqlx::query("INSERT INTO test_visits VALUES ($1, $2) ON CONFLICT DO NOTHING")
                    .bind(tenant.as_str())
                    .bind(person.as_str())
                    .execute(extension.connection())
                    .await?
                    .rows_affected();
            if visited == 1 {
                extension.note(entry("access.opened", "opened the organization", None)?);
            }
            Ok(())
        })
    }
}

/// A deployment's entry of `kind`, summarized as `summary`, about `subject`, with no details.
pub fn entry(
    kind: &str,
    summary: &str,
    subject: Option<&str>,
) -> Result<DeploymentEntry, BoxError> {
    Ok(DeploymentEntry::new(
        Kind::parse(kind)?,
        Summary::parse(summary)?,
        subject.map(Email::parse).transpose()?,
        json!({}),
    )?)
}

/// An organization, at 09:00 on October 1, whose tenants run under the test deployment's policy.
struct Deployment {
    org: Org,
    policy: Arc<TestPolicy>,
    tenants: Tenants,
}

impl Deployment {
    async fn new() -> Self {
        Self::with(TestPolicy::new()).await
    }

    async fn with(policy: TestPolicy) -> Self {
        let org = Org::new(october() + 9 * 60 * 60 * 1000).await;
        TestPolicy::install(&org.database.pool, org.id.as_str()).await;
        let policy = Arc::new(policy);
        let tenants = org.tenants.clone().with_admission(policy.clone());
        Self {
            org,
            policy,
            tenants,
        }
    }

    fn tenant(&self) -> Tenant<'_> {
        self.tenants.get(self.org.id.clone())
    }

    fn pool(&self) -> &PgPool {
        &self.org.database.pool
    }

    /// The history's entries, oldest first, as (sequence, actor, change), read past the policy.
    async fn history(&self) -> Vec<(i64, Actor, Change)> {
        let mut entries: Vec<_> = allowed(self.org.tenant().history(&admin(), None).await)
            .entries
            .into_iter()
            .map(|entry| (entry.sequence, entry.actor, entry.change))
            .collect();
        entries.reverse();
        entries
    }

    /// The notes the deployment's operations wrote.
    async fn notes(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT note FROM test_notes ORDER BY note")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }
}

/// What the history records the outsider as, standing in.
fn sam() -> Actor {
    Actor::person("user_outsider")
        .through(Through::Deployment {
            kind: Kind::parse(STAFF).unwrap(),
        })
        .labeled(ActorLabel::parse(SAM).unwrap())
}

/// An app's definition.
fn app(id: &str) -> tidegate_domain::model::AppDefinition {
    decode(json!({ "id": id }))
}

/// Writes `note` to the deployment's table on the operation's connection.
async fn write_note(
    connection: &mut PgConnection,
    tenant: &str,
    note: &str,
) -> Result<(), BoxError> {
    sqlx::query("INSERT INTO test_notes VALUES ($1, $2)")
        .bind(tenant)
        .bind(note)
        .execute(connection)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_person_who_isnt_a_member_stands_in_with_the_set_the_policy_names_and_its_label() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();

    // What they may do is the set, which `access` reports, never spend or leave.
    assert_eq!(
        allowed(tenant.access(&outsider()).await).capabilities,
        [
            CapabilityKind::Read,
            CapabilityKind::Define,
            CapabilityKind::Audit,
        ]
    );
    assert_eq!(allowed(tenant.meters(&outsider()).await), []);
    allowed(tenant.define_app(&outsider(), &app("staff-fix")).await);
    for (call, refused) in [
        ("create a key", {
            let request = decode(json!({ "name": "k", "role": "spender" }));
            refusal(
                tenant
                    .create_key(
                        &outsider(),
                        &decode(json!("k")),
                        &crate::store_ledger_fixture::hash_of("k"),
                        &request,
                    )
                    .await,
            )
        }),
        ("add a member", {
            let request = new_member(json!({ "email": "new@example.test", "role": "member" }));
            refusal(
                tenant
                    .add_member(&outsider(), &request, &Closed, None)
                    .await,
            )
        }),
        (
            "leave",
            refusal(tenant.remove_member(&outsider(), &outsider_id()).await),
        ),
        ("reserve", {
            let request = decode(json!({ "id": "r1", "quantities": { "m": 1 }, "labels": {} }));
            refusal(tenant.reserve(&outsider(), &request).await)
        }),
    ] {
        assert_eq!(refused, Err(Refused::Forbidden), "{call}");
    }

    // The history records them as the person, through the access, by its label; the hook's
    // entry of their first admitted call comes before their change.
    let history = deployment.history().await;
    assert_eq!(history.len(), 2, "{history:?}");
    assert_eq!(history[0].1, sam());
    assert!(
        matches!(&history[0].2, Change::Deployment { kind, summary, subject: None, .. }
            if kind.as_str() == "access.opened" && summary.as_str() == "opened the organization"),
        "{history:?}"
    );
    assert_eq!(history[1].1, sam());
    assert_eq!(
        history[1].2,
        Change::AppDefined {
            app: app("staff-fix")
        }
    );

    // Someone the policy doesn't let in is refused, as before.
    let stranger = session_caller(decode(json!("user_stranger")));
    assert_eq!(
        refusal(tenant.meters(&stranger).await),
        Err(Refused::Forbidden)
    );
    assert_eq!(
        refusal(tenant.access(&stranger).await),
        Err(Refused::Forbidden)
    );
}

#[tokio::test]
async fn admission_refuses_with_the_policys_reason_and_the_refused_call_changes_nothing() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    deployment.policy.read_only.store(true, Ordering::SeqCst);

    let maintenance = Err(Refused::NotAdmitted(Refusal::NotAdmitted(
        NotAdmitted::new(
            "This organization is read-only during maintenance.",
            Some("maintenance".to_owned()),
        ),
    )));
    assert_eq!(
        refusal(tenant.define_app(&admin(), &app("web")).await),
        maintenance
    );
    assert_eq!(
        refusal(tenant.define_app(&outsider(), &app("web")).await),
        maintenance
    );
    // Reading is admitted, and so is asking what one may do.
    assert_eq!(allowed(tenant.apps(&member()).await), []);
    allowed(tenant.access(&admin()).await);
    // A refused change records nothing, and a refused stand-in reaches no hook. The outsider's
    // `access` above was not asked; their refused change ran no hook either.
    assert_eq!(deployment.history().await, []);
    assert_eq!(deployment.policy.hooks.load(Ordering::SeqCst), 0);

    deployment.policy.busy.store(true, Ordering::SeqCst);
    let busy = Err(Refused::NotAdmitted(Refusal::Unavailable(
        Unavailable::new(
            "Too many calls to this organization are in flight.",
            Some("busy".to_owned()),
            Some(7),
        ),
    )));
    assert_eq!(refusal(tenant.apps(&member()).await), busy);
    assert_eq!(refusal(tenant.access(&member()).await), busy);
    // A key's reservation is admitted, or refused, as every other call is.
    let key = create_key(
        &deployment.org.tenant(),
        "spender",
        tidegate_domain::model::KeyRole::Spender,
        None,
        None,
    )
    .await;
    let request = decode(json!({ "id": "r1", "quantities": { "m": 1 }, "labels": {} }));
    assert_eq!(refusal(tenant.reserve(&key, &request).await), busy);
    assert_eq!(deployment.policy.permits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_hook_runs_once_admitted_and_only_for_a_person_standing_in() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();

    allowed(tenant.meters(&admin()).await);
    allowed(tenant.define_app(&admin(), &app("x")).await);
    allowed(tenant.access(&member()).await);
    assert_eq!(deployment.policy.hooks.load(Ordering::SeqCst), 0);

    // A stand-in's read runs it, and its entry is written at once, outside any transaction;
    // their next calls run it again, which records no second visit.
    allowed(tenant.meters(&outsider()).await);
    allowed(tenant.budgets(&outsider()).await);
    allowed(tenant.access(&outsider()).await);
    assert_eq!(deployment.policy.hooks.load(Ordering::SeqCst), 3);
    let history = deployment.history().await;
    assert_eq!(history.len(), 2, "{history:?}");
    assert_eq!(history[1].1, sam());
    assert_eq!(
        deployment.policy.admitted(),
        ["Read", "Define", "access", "Read", "Read", "access"]
    );
}

#[tokio::test]
async fn a_change_refused_after_its_hook_rolls_back_the_hooks_writes() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();

    // Removing an app that doesn't exist is answered with its declared error, which commits:
    // the visit and its entry stay.
    let removed = allowed(tenant.remove_app(&outsider(), &decode(json!("none"))).await);
    assert!(removed.is_err());
    assert_eq!(deployment.history().await.len(), 1);

    // An operation that refuses rolls back the visit its hook recorded with it.
    sqlx::query("DELETE FROM test_visits")
        .execute(deployment.pool())
        .await
        .unwrap();
    let refused: Called<Result<(), &str>> = tenant
        .extend(&outsider(), "refuse", async |_, _: &Grant<Read>| {
            Ok(Err("no"))
        })
        .await;
    assert_eq!(allowed(refused), Err("no"));
    let visits: i64 = sqlx::query_scalar("SELECT count(*) FROM test_visits")
        .fetch_one(deployment.pool())
        .await
        .unwrap();
    assert_eq!(visits, 0);
    assert_eq!(deployment.history().await.len(), 1);
}

#[tokio::test]
async fn a_policy_sends_no_statement_for_a_members_or_a_keys_call() {
    // The same calls, without a policy and with one, send the same statements: neither asks
    // who stands in, and admitting sends nothing.
    let mut counts = Vec::new();
    for with_policy in [false, true] {
        let deployment = Deployment::new().await;
        let tenants = if with_policy {
            deployment.tenants.clone()
        } else {
            deployment.org.tenants.clone()
        };
        let tenant = tenants.get(deployment.org.id.clone());
        let key = create_key(
            &tenant,
            "manager",
            tidegate_domain::model::KeyRole::Manager,
            None,
            None,
        )
        .await;
        let meter = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
        allowed(tenant.define_meter(&key, &meter).await).unwrap();
        let reservation = decode(json!({ "id": "r1", "quantities": { "m": 1 }, "labels": {} }));
        let (_, reserve) = statements(tenant.reserve(&key, &reservation)).await;
        let (_, read) = statements(tenant.meters(&member())).await;
        let (_, snapshot) = statements(tenant.budgets(&member())).await;
        let (_, change) = statements(tenant.define_app(&admin(), &app("web"))).await;
        let (_, access) = statements(tenant.access(&member())).await;
        let (_, key_change) = statements(tenant.define_app(&key, &app("api"))).await;
        counts.push([reserve, read, snapshot, change, access, key_change]);
    }
    assert_eq!(counts[0], counts[1]);
}

#[tokio::test]
async fn a_permit_is_held_while_the_call_runs_and_dropped_when_it_ends_however_it_ends() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let permits = Arc::clone(&deployment.policy.permits);

    let during: Called<Result<usize, ()>> = tenant
        .extend(&admin(), "count", async |_, _: &Grant<Read>| {
            Ok(Ok(permits.load(Ordering::SeqCst)))
        })
        .await;
    assert_eq!(allowed(during), Ok(1));
    all_dropped(&permits).await;

    // Refused by the operation, failed, and failed after committing: each drops it.
    let refused: Called<Result<(), ()>> = tenant
        .extend(&admin(), "refuse", async |_, _: &Grant<Read>| Ok(Err(())))
        .await;
    allowed(refused).unwrap_err();
    let failed: Called<Result<(), ()>> = tenant
        .extend(&admin(), "fail", async |_, _: &Grant<Read>| {
            Err("it broke".into())
        })
        .await;
    assert!(
        matches!(failed, Err(StoreError::Deployment { .. })),
        "{failed:?}"
    );
    let failed_after: Called<Result<(), ()>> = tenant
        .extend_then(
            &admin(),
            "fail after",
            async |_, _: &Grant<Read>| Ok(Ok(())),
            async |_, ()| -> Result<(), BoxError> { Err("it broke after".into()) },
        )
        .await;
    assert!(failed_after.is_err());
    // And a ledger call, a read, a key's reservation.
    allowed(tenant.apps(&member()).await);
    all_dropped(&permits).await;
    assert_eq!(deployment.policy.admitted().len(), 5);
}

#[tokio::test]
async fn a_permit_is_held_until_its_connection_is_back_in_the_pool() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    *deployment.policy.watched.lock().unwrap() = Some(deployment.pool().clone());

    // One call at a time, each a read, a change, or a failure: as each permit goes, no connection
    // is still out, so a cap on permits caps the connections a tenant's calls hold.
    for _ in 0..20 {
        allowed(tenant.apps(&member()).await);
        all_dropped(&deployment.policy.permits).await;
        allowed(tenant.define_app(&admin(), &app("web")).await);
        all_dropped(&deployment.policy.permits).await;
        let failed: Called<Result<(), ()>> = tenant
            .extend(&admin(), "fail", async |_, _: &Grant<Read>| {
                Err("it broke".into())
            })
            .await;
        assert!(failed.is_err());
        all_dropped(&deployment.policy.permits).await;
    }
    let out = deployment.policy.out_at_release.lock().unwrap().clone();
    assert_eq!(out.len(), 60);
    assert!(
        out.iter().all(|checked_out| *checked_out == 0),
        "connections still out as permits were dropped: {out:?}"
    );
}

#[tokio::test]
async fn a_call_dropped_mid_statement_holds_its_permit_until_its_connection_is_closed() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    *deployment.policy.watched.lock().unwrap() = Some(deployment.pool().clone());

    // Dropped mid-statement, in its transaction, as a call is when its client goes away: at the
    // first wait after it says it is about to send the statement, which is for the answer, however
    // long it took to get that far.
    let admin = admin();
    for _ in 0..5 {
        let sending = Notify::new();
        let slow = tenant.extend(&admin, "slow", async |extension, _: &Grant<Read>| {
            sending.notify_one();
            sqlx::query("SELECT pg_sleep(5)")
                .execute(extension.connection())
                .await?;
            Ok(Ok::<(), ()>(()))
        });
        tokio::select! {
            biased;
            finished = slow => panic!("the call finished: {finished:?}"),
            () = sending.notified() => {}
        }
        all_dropped(&deployment.policy.permits).await;
    }
    let out = deployment.policy.out_at_release.lock().unwrap().clone();
    assert_eq!(out, [0; 5], "connections still out as permits were dropped");
    // Closed, not reused: the pool opens a fresh connection for the next call.
    allowed(tenant.apps(&member()).await);
}

#[tokio::test]
async fn an_operation_commits_its_writes_and_its_entries_with_the_history_in_sequence() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let id = deployment.org.id.as_str().to_owned();

    allowed(tenant.define_app(&admin(), &app("before")).await);
    let granted: Called<Result<&str, ()>> = tenant
        .extend(
            &admin(),
            "grant-access",
            async |extension, grant: &Grant<Define>| {
                assert_eq!(grant.role(), Role::Person(PersonRole::Admin));
                write_note(extension.connection(), &id, "granted").await?;
                extension.note(entry(
                    "access.granted",
                    "granted access until Dec 3 at 22:00 UTC",
                    None,
                )?);
                extension.note(entry(
                    "access.shared",
                    "shared read access with {subject}",
                    Some("ana@example.test"),
                )?);
                Ok(Ok("done"))
            },
        )
        .await;
    assert_eq!(allowed(granted), Ok("done"));
    allowed(tenant.define_app(&admin(), &app("after")).await);

    assert_eq!(deployment.notes().await, ["granted"]);
    let history = deployment.history().await;
    let sequences: Vec<i64> = history.iter().map(|(sequence, _, _)| *sequence).collect();
    assert_eq!(sequences, [1, 2, 3, 4]);
    assert!(
        history
            .iter()
            .all(|(_, actor, _)| *actor == Actor::person("user_admin"))
    );
    assert_eq!(history[0].2, Change::AppDefined { app: app("before") });
    assert_eq!(
        history[2].2,
        Change::Deployment {
            kind: Kind::parse("access.shared").unwrap(),
            summary: Summary::parse("shared read access with {subject}").unwrap(),
            subject: Some("ana@example.test".to_owned()),
            details: json!({}),
        }
    );
    assert_eq!(history[3].2, Change::AppDefined { app: app("after") });
    assert_eq!(
        deployment.policy.admitted(),
        ["Define", "grant-access (Define)", "Define"]
    );
}

#[tokio::test]
async fn an_entrys_subject_reads_as_it_was_recorded_whatever_the_email_rule_is_now() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    allowed(tenant.define_app(&admin(), &app("web")).await);
    let noted: Called<Result<(), ()>> = tenant
        .extend(&admin(), "invite", async |extension, _: &Grant<Define>| {
            extension.note(entry(
                "invitation.sent",
                "invited {subject}",
                Some("ana@example.test"),
            )?);
            Ok(Ok(()))
        })
        .await;
    allowed(noted).unwrap();
    // As an entry recorded before the rule for an email refused its kind.
    sqlx::query(
        r#"UPDATE changes SET change = jsonb_set(change, '{subject}', '"ü@example.test"')
           WHERE change->>'_tag' = 'Deployment'"#,
    )
    .execute(deployment.pool())
    .await
    .unwrap();

    let history = deployment.history().await;

    assert_eq!(history[0].2, Change::AppDefined { app: app("web") });
    assert!(
        matches!(&history[1].2, Change::Deployment { subject: Some(subject), .. } if subject == "ü@example.test"),
        "{:?}",
        history[1].2
    );
}

#[tokio::test]
async fn an_operation_that_refuses_or_fails_rolls_its_writes_and_entries_back() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let id = deployment.org.id.as_str().to_owned();

    let refused: Called<Result<(), &str>> = tenant
        .extend(
            &admin(),
            "grant-access",
            async |extension, _: &Grant<Define>| {
                write_note(extension.connection(), &id, "refused").await?;
                extension.note(entry("access.granted", "granted access", None)?);
                Ok(Err("a grant is already open"))
            },
        )
        .await;
    assert_eq!(allowed(refused), Err("a grant is already open"));
    let failed: Called<Result<(), &str>> = tenant
        .extend(
            &admin(),
            "grant-access",
            async |extension, _: &Grant<Define>| {
                write_note(extension.connection(), &id, "failed").await?;
                extension.note(entry("access.granted", "granted access", None)?);
                Err("it broke".into())
            },
        )
        .await;
    assert!(failed.is_err());
    // An operation the caller's role doesn't allow never runs.
    let forbidden: Called<Result<(), &str>> = tenant
        .extend(
            &member(),
            "grant-access",
            async |extension, _: &Grant<Define>| {
                write_note(extension.connection(), &id, "forbidden").await?;
                Ok(Ok(()))
            },
        )
        .await;
    assert_eq!(refusal(forbidden), Err(Refused::Forbidden));

    assert_eq!(deployment.notes().await, Vec::<String>::new());
    assert_eq!(deployment.history().await, []);
}

#[tokio::test]
async fn a_read_operation_runs_in_a_snapshot_once_admitted() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    allowed(tenant.define_app(&admin(), &app("web")).await);

    let read = tenant
        .extend_read(
            &outsider(),
            "standing",
            async |connection, now, grant: &Grant<Read>| {
                assert_eq!(grant.actor(), &sam());
                let apps: i64 = sqlx::query_scalar("SELECT count(*) FROM apps")
                    .fetch_one(connection)
                    .await?;
                Ok((apps, now))
            },
        )
        .await;
    let (apps, now) = allowed(read);
    assert_eq!(apps, 1);
    assert_eq!(now.get(), deployment.org.clock.get());
    // The stand-in's hook ran, and wrote its visit, before the snapshot.
    assert_eq!(deployment.policy.hooks.load(Ordering::SeqCst), 1);
    assert_eq!(deployment.history().await.len(), 2);
    assert_eq!(deployment.policy.admitted(), ["Define", "standing (Read)"]);
}

#[tokio::test]
async fn an_operation_the_deployment_vouches_for_runs_past_the_role_table_as_its_actor() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let maintainer = Actor::person("user_maintainer")
        .labeled(ActorLabel::parse("Mo Maintainer (Example)").unwrap());
    let id = deployment.org.id.as_str().to_owned();

    let started: Called<Result<(), ()>> = tenant
        .vouched(
            maintainer.clone(),
            CapabilitySet::of([Delegable::Define]),
            async |extension, grant: &Grant<Define>| {
                assert_eq!(
                    grant.role(),
                    Role::Set(CapabilitySet::of([Delegable::Define]))
                );
                write_note(extension.connection(), &id, "maintenance").await?;
                extension.note(entry("maintenance.started", "started maintenance", None)?);
                Ok(Ok(()))
            },
        )
        .await;
    allowed(started).unwrap();
    // A set without the capability the operation needs is refused before it runs.
    let refused: Called<Result<(), ()>> = tenant
        .vouched(
            maintainer.clone(),
            CapabilitySet::of([Delegable::Read]),
            async |_, _: &Grant<Keys>| Ok(Ok(())),
        )
        .await;
    assert_eq!(refusal(refused), Err(Refused::Forbidden));

    assert_eq!(deployment.notes().await, ["maintenance"]);
    let history = deployment.history().await;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].1, maintainer);
    // Admission is the deployment's own rule here, so the policy is never asked.
    assert_eq!(deployment.policy.admitted(), Vec::<String>::new());
}

#[tokio::test]
async fn the_deployment_vouching_for_itself_records_its_changes_as_its_own_in_sequence() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let job = Actor::deployment(ActorLabel::parse("Maintenance job").unwrap());
    let id = deployment.org.id.as_str().to_owned();
    allowed(tenant.define_app(&admin(), &app("web")).await);

    // A scheduled job, with no person and no session behind it, writes the deployment's own
    // table and notes two entries, in the tenant's transaction.
    let ran: Called<Result<(), ()>> = tenant
        .vouched(
            job.clone(),
            CapabilitySet::of([Delegable::Define]),
            async |extension, grant: &Grant<Define>| {
                assert_eq!(grant.actor(), &job);
                write_note(extension.connection(), &id, "swept").await?;
                extension.note(entry("maintenance.started", "started maintenance", None)?);
                extension.note(entry("maintenance.finished", "finished maintenance", None)?);
                Ok(Ok(()))
            },
        )
        .await;
    allowed(ran).unwrap();
    allowed(tenant.define_app(&admin(), &app("api")).await);

    assert_eq!(deployment.notes().await, ["swept"]);
    let history = deployment.history().await;
    let recorded: Vec<_> = history
        .iter()
        .map(|(sequence, actor, _)| (*sequence, actor.clone()))
        .collect();
    let admin = Actor::person("user_admin");
    assert_eq!(
        recorded,
        [(1, admin.clone()), (2, job.clone()), (3, job), (4, admin)]
    );
    assert!(matches!(&history[0].2, Change::AppDefined { app } if app.id.as_str() == "web"));
    assert!(
        matches!(&history[1].2, Change::Deployment { kind, .. } if kind.as_str() == "maintenance.started")
    );
    assert!(
        matches!(&history[2].2, Change::Deployment { kind, .. } if kind.as_str() == "maintenance.finished")
    );
    assert!(matches!(&history[3].2, Change::AppDefined { app } if app.id.as_str() == "api"));
    assert_eq!(deployment.policy.admitted(), ["Define", "Define"]);
}

#[tokio::test]
async fn an_operation_for_a_person_who_isnt_a_member_can_make_them_one_by_their_own_acceptance() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let ana: PersonId = decode(json!("user_ana"));
    sqlx::query("INSERT INTO people (id, email, name, created_at) VALUES ('user_ana', 'ana@example.test', 'Ana', 0)")
        .execute(deployment.pool())
        .await
        .unwrap();
    let signed_in = SignedIn::Session {
        created_at: Timestamp::try_from(deployment.org.clock.get() - 60_000).unwrap(),
        provider: Some(SignInProvider::Google),
        email: Some("ana@example.test".to_owned()),
        hosted_domain: None,
    };
    let admins = async || -> i32 {
        sqlx::query_scalar("SELECT admins FROM tenants WHERE id = $1")
            .bind(deployment.org.id.as_str())
            .fetch_one(deployment.pool())
            .await
            .unwrap()
    };

    let accepted = tenant
        .for_person(&ana, &signed_in, None, async |person| {
            assert_eq!(person.person(), &ana);
            assert!(matches!(person.signed_in(), SignedIn::Session { email: Some(email), .. } if email == "ana@example.test"));
            Ok(Ok::<_, ()>(person.add_member(PersonRole::Admin).await?))
        })
        .await
        .unwrap()
        .unwrap()
        .expect("a new member");
    assert_eq!(accepted.person, ana);
    assert_eq!(accepted.role, PersonRole::Admin);
    assert_eq!(admins().await, 2);
    // They are a member now, with the role, and adding them again changes nothing.
    assert_eq!(
        allowed(tenant.access(&session_caller(ana.clone())).await)
            .capabilities
            .len(),
        6
    );
    let again = tenant
        .for_person(&ana, &signed_in, None, async |person| {
            Ok(Ok::<_, ()>(person.add_member(PersonRole::Member).await?))
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again, None);
    assert_eq!(admins().await, 2);

    // Someone declining, who never joined, is labeled by their email alone.
    let declined = tenant
        .for_person(
            &ana,
            &signed_in,
            Some(ActorLabel::parse("ana@example.test").unwrap()),
            async |person| {
                person
                    .extension()
                    .note(entry("membership.declined", "declined to join", None)?);
                Ok(Ok::<_, ()>(()))
            },
        )
        .await
        .unwrap();
    declined.unwrap();

    let history = deployment.history().await;
    assert_eq!(history.len(), 2, "{history:?}");
    assert_eq!(history[0].1, Actor::person("user_ana"));
    assert!(
        matches!(&history[0].2, Change::MemberAdded { member } if member.person == "user_ana" && member.email == "ana@example.test")
    );
    assert_eq!(
        history[1].1,
        Actor::person("user_ana").labeled(ActorLabel::parse("ana@example.test").unwrap())
    );
}

#[tokio::test]
async fn ending_a_stand_ins_access_waits_for_their_change_in_flight() {
    let deployment = Deployment::new().await;
    let tenant = deployment.tenant();
    let started = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());

    let change = {
        let started = Arc::clone(&started);
        let finish = Arc::clone(&finish);
        async move {
            let changed: Called<Result<(), ()>> = tenant
                .extend(&outsider(), "slow", async |_, _: &Grant<Define>| {
                    started.notify_one();
                    finish.notified().await;
                    Ok(Ok(()))
                })
                .await;
            allowed(changed).unwrap();
        }
    };
    let end = async {
        started.notified().await;
        // The change holds the row that lets the outsider stand in with a share lock, so ending
        // it waits, here past a short lock timeout, until the change commits.
        let mut ending = deployment.pool().begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout = '200ms'")
            .execute(&mut *ending)
            .await
            .unwrap();
        let waited = sqlx::query("DELETE FROM test_stand_ins")
            .execute(&mut *ending)
            .await;
        assert!(
            waited.is_err(),
            "the end didn't wait for the change: {waited:?}"
        );
        ending.rollback().await.unwrap();
        finish.notify_one();
    };
    tokio::join!(change, end);

    // Once the change has committed, the end goes through, and the next call is refused.
    let ended = sqlx::query("DELETE FROM test_stand_ins")
        .execute(deployment.pool())
        .await
        .unwrap();
    assert_eq!(ended.rows_affected(), 1);
    assert_eq!(
        refusal(deployment.tenant().meters(&outsider()).await),
        Err(Refused::Forbidden)
    );
}
