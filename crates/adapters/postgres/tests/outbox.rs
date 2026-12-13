//! The relationship outbox and the `rebac_backfill` job against PostgreSQL (design D-2.4,
//! decision B3), with the in-memory graph as the delivery target.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh, migrated database, dropped afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::fakes::{
    FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeRebac, FakeSingletonLock,
};
use rustdrive_application::jobs::{SingletonRunner, SingletonTask};
use rustdrive_application::outbox::tuples::{drive_role, parent_of, reparent, writes};
use rustdrive_application::outbox::{
    DeliveryTiming, OutboxPrune, OutboxRelay, RebacBackfill, Relationships, retry_after,
};
use rustdrive_application::ports::Decision::{Allowed, Denied};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::singleton_lock::SingletonGuard;
use rustdrive_application::ports::{
    Decision, LookupPage, OutboxState, RebacError, RebacPort, ResourcePage,
};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{self, CreateFolder, UpdateNode};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    Access, BulkCheck, Check, DriveRole, Lookup, Node, NodeId, ObjectRef, OrgId, Relationship,
    RelationshipBatch, RelationshipOp, Role, Scope, SubjectId,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;

/// Short enough that tests wait for the relay's window in real time.
const TIMING: DeliveryTiming = DeliveryTiming {
    write_timeout: Duration::from_millis(200),
    lease: Duration::from_millis(400),
};

struct World {
    db: Database,
    services: Services,
    rebac: Arc<FakeRebac>,
    gated: Arc<Gated>,
    _drop: DropDatabase,
}

/// The in-memory graph, whose next write can be held until a test has made a concurrent
/// change and then times out without landing.
#[derive(Debug)]
struct Gated {
    inner: Arc<FakeRebac>,
    next: std::sync::Mutex<Option<Arc<Gate>>>,
    /// Every write is rejected (an invalid assignment).
    rejecting: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Default)]
struct Gate {
    started: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl Gate {
    /// Runs `change` once the held write has started, then lets the write fail.
    async fn meanwhile<T>(&self, change: impl std::future::Future<Output = T>) -> T {
        self.started.notified().await;
        let out = change.await;
        self.resume.notify_one();
        out
    }
}

#[async_trait]
impl RebacPort for Gated {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.inner.check(check).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.inner.check_bulk(checks).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.inner.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        let held = self.next.lock().unwrap().take();
        if let Some(gate) = held {
            gate.started.notify_one();
            gate.resume.notified().await;
            return Err(RebacError::Unavailable("timed out".into()));
        }
        if self.rejecting.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(RebacError::Rejected("invalid assignment".into()));
        }
        self.inner.write(batch).await
    }
}

impl World {
    async fn new() -> Option<World> {
        let (db, drop) = fresh_db().await?;
        db.migrate().await.unwrap();
        let kms = Arc::new(FakeKms);
        let uow = Arc::new(PgUnitOfWork::new(&db));
        let rebac = Arc::new(FakeRebac::default());
        let gated = Arc::new(Gated {
            inner: rebac.clone(),
            next: std::sync::Mutex::new(None),
            rejecting: std::sync::atomic::AtomicBool::new(false),
        });
        let services = Services {
            uow: uow.clone(),
            authz: Arc::new(PgAuthz::new(&db)),
            blobs: Arc::new(FakeBlobStore::default()),
            keys: rustdrive_application::content::ContentKeys::new(kms.clone()),
            kms,
            audit: Arc::new(FakeAuditLog::default()),
            hooks: Arc::new(FakeHooks::default()),
            clock: Arc::new(SystemClock),
            ids: Arc::new(UuidV7Ids),
            relationships: Relationships::new(gated.clone(), uow, TIMING),
            rate_limiter: Arc::new(PgRateLimiter::new(&db)),
            search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db)),
            schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
            routes: rustdrive_application::tenancy::RoutingKeys::local(),
            settings: Settings::default(),
        };
        Some(World {
            db,
            services,
            rebac,
            gated,
            _drop: drop,
        })
    }

    async fn sign_in(&self, subject: &str) -> RequestContext {
        let roles = BTreeSet::from([Role::Member]);
        let caller = Caller {
            org: OrgId::new("acme"),
            subject: SubjectId::new(subject),
            roles: roles.clone(),
        };
        let provisioner = Provisioner::new(&self.services, KmsKeyId("test-master".into()));
        let tenant = provisioner.resolve(&caller).await.unwrap();
        RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant,
            subject: SubjectId::new(subject),
            permissions: permissions_for(&roles),
            roles,
            scopes: BTreeSet::from([Scope::Read, Scope::Write]),
            request_id: None,
        }
    }

    async fn root(&self, ctx: &RequestContext) -> NodeId {
        drives::list_drives(&self.services, ctx).await.unwrap()[0]
            .drive
            .root
    }

    async fn folder(&self, ctx: &RequestContext, parent: NodeId, name: &str) -> Node {
        self.try_folder(ctx, parent, name).await.unwrap()
    }

    async fn try_folder(
        &self,
        ctx: &RequestContext,
        parent: NodeId,
        name: &str,
    ) -> Result<Node, AppError> {
        let cmd = CreateFolder {
            parent,
            name: name.into(),
        };
        tree::create_folder(&self.services, ctx, cmd).await
    }

    async fn rows(&self) -> Vec<(i64, String, i32)> {
        sqlx::query_as("SELECT id, state, attempts FROM relationship_outbox ORDER BY id")
            .fetch_all(self.db.pool())
            .await
            .unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    /// Holds the next graph write of the request path.
    fn hold_next_write(&self) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        *self.gated.next.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn graph(&self) -> BTreeSet<Relationship> {
        self.rebac.relationships().into_iter().collect()
    }

    /// Runs the relay once the request path's window, every lease and a first failure's
    /// backoff have passed.
    async fn relay(&self) {
        let wait = TIMING.lease.max(retry_after(0));
        tokio::time::sleep(wait + Duration::from_millis(50)).await;
        let relay = OutboxRelay::new(self.rebac.clone(), self.services.uow.clone(), TIMING);
        run(Arc::new(relay)).await.unwrap();
    }
}

async fn run(task: Arc<dyn SingletonTask>) -> Result<(), AppError> {
    let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), task);
    runner.step().await.map(drop)
}

fn batch(ops: Vec<RelationshipOp>) -> RelationshipBatch {
    RelationshipBatch::new(ops).unwrap()
}

#[tokio::test]
async fn entries_round_trip_and_claims_follow_the_delivery_rules() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    let a = w.folder(&ctx, root, "a").await;
    let b = w.folder(&ctx, root, "b").await;
    sqlx::query("DELETE FROM relationship_outbox")
        .execute(w.db.pool())
        .await
        .unwrap();
    let write_a = batch(writes(vec![parent_of(&a).unwrap()]));
    let move_a = batch(
        reparent(
            &Node {
                parent: Some(b.id),
                ..a.clone()
            },
            root,
        )
        .unwrap(),
    );
    let write_b = batch(writes(vec![parent_of(&b).unwrap()]));
    let lease = Duration::from_secs(30);
    let uow = &w.services.uow;

    let mut tx = uow.begin().await.unwrap();
    let ids = [
        tx.outbox().enqueue(&write_a).await.unwrap(),
        tx.outbox().enqueue(&move_a).await.unwrap(),
        tx.outbox().enqueue(&write_b).await.unwrap(),
    ];
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let outbox = tx.outbox();
    let stored = outbox.get(ctx.tenant, ids[1]).await.unwrap().unwrap();
    assert_eq!(
        (stored.batch, stored.state),
        (move_a.clone(), OutboxState::Pending)
    );
    let other = rustdrive_domain::TenantId::from_uuid(uuid::Uuid::now_v7());
    assert_eq!(outbox.get(other, ids[1]).await.unwrap(), None);
    assert!(
        outbox
            .claim(ctx.tenant, ids[1], lease)
            .await
            .unwrap()
            .is_none(),
        "behind write_a"
    );
    assert!(
        outbox
            .claim(ctx.tenant, ids[2], lease)
            .await
            .unwrap()
            .is_some(),
        "another object"
    );
    let first = outbox
        .claim(ctx.tenant, ids[0], lease)
        .await
        .unwrap()
        .unwrap();
    assert!(
        outbox
            .claim(ctx.tenant, ids[0], lease)
            .await
            .unwrap()
            .is_none(),
        "leased"
    );
    assert!(
        outbox
            .record_failure(&first, "timeout", Duration::ZERO)
            .await
            .unwrap()
    );
    assert!(
        !outbox.mark_delivered(&first).await.unwrap(),
        "the lease is gone"
    );
    let again = outbox
        .claim(ctx.tenant, ids[0], lease)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(again.token, first.token);
    assert!(outbox.mark_delivered(&again).await.unwrap());
    assert!(!outbox.cancel(&again).await.unwrap(), "delivered already");
    let done = outbox.get(ctx.tenant, ids[0]).await.unwrap().unwrap();
    assert_eq!(
        (done.state, done.attempts, done.last_error.as_deref()),
        (OutboxState::Delivered, 1, Some("timeout"))
    );
    let next = outbox.claim(ctx.tenant, ids[1], lease).await.unwrap();
    assert!(next.is_some(), "in commit order now");
    tx.commit().await.unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM relationship_outbox WHERE delivered_at IS NOT NULL")
            .await,
        1
    );
}

/// `pending_for` lists the pending entries that change one object, oldest first, in the
/// object's tenant only: what a new personal drive waits for (`ensure_personal_drive`).
#[tokio::test]
async fn pending_entries_of_an_object_are_listed_oldest_first() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    let a = w.folder(&ctx, root, "a").await;
    let b = w.folder(&ctx, root, "b").await;
    sqlx::query("DELETE FROM relationship_outbox")
        .execute(w.db.pool())
        .await
        .unwrap();
    let mut tx = w.services.uow.begin().await.unwrap();
    let ids = [
        tx.outbox()
            .enqueue(&batch(writes(vec![parent_of(&a).unwrap()])))
            .await
            .unwrap(),
        tx.outbox()
            .enqueue(&batch(writes(vec![parent_of(&b).unwrap()])))
            .await
            .unwrap(),
        tx.outbox()
            .enqueue(&batch(writes(vec![parent_of(&a).unwrap()])))
            .await
            .unwrap(),
    ];
    tx.commit().await.unwrap();

    let mut tx = w.services.uow.begin().await.unwrap();
    let outbox = tx.outbox();
    let object = ObjectRef::node(&a);
    assert_eq!(
        outbox.pending_for(ctx.tenant, object).await.unwrap(),
        [ids[0], ids[2]]
    );
    let first = outbox
        .claim(ctx.tenant, ids[0], Duration::from_secs(30))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        outbox.pending_for(ctx.tenant, object).await.unwrap(),
        [ids[0], ids[2]],
        "a leased entry is still pending"
    );
    assert!(outbox.mark_delivered(&first).await.unwrap());
    assert_eq!(
        outbox.pending_for(ctx.tenant, object).await.unwrap(),
        [ids[2]]
    );
    let other = rustdrive_domain::TenantId::from_uuid(uuid::Uuid::now_v7());
    assert_eq!(
        outbox.pending_for(other, object).await.unwrap(),
        Vec::<rustdrive_application::ports::OutboxId>::new()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_relay_waits_for_the_request_path_and_takes_a_chain_in_order() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    let a = w.folder(&ctx, root, "a").await;
    let b = w.folder(&ctx, root, "b").await;
    let moved = Node {
        parent: Some(b.id),
        ..a.clone()
    };
    let uow = &w.services.uow;
    let mut tx = uow.begin().await.unwrap();
    let first = tx
        .outbox()
        .enqueue(&batch(reparent(&moved, root).unwrap()))
        .await
        .unwrap();
    let second = tx
        .outbox()
        .enqueue(&batch(reparent(&a, b.id).unwrap()))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let young = tx
        .outbox()
        .claim_pending(Duration::from_secs(60), TIMING.lease, 10)
        .await;
    assert!(
        young.unwrap().is_empty(),
        "inside the request path's window"
    );
    let claims = tx
        .outbox()
        .claim_pending(Duration::ZERO, TIMING.lease, 10)
        .await
        .unwrap();
    let ids: Vec<_> = claims.iter().map(|c| c.entry.id).collect();
    assert_eq!(ids, [first, second], "the chain, in order");
    let again = tx
        .outbox()
        .claim_pending(Duration::ZERO, TIMING.lease, 10)
        .await
        .unwrap();
    assert!(again.is_empty(), "leased");
    assert!(tx.outbox().release(&claims[0]).await.unwrap());
    let behind = tx
        .outbox()
        .claim_pending(Duration::ZERO, TIMING.lease, 10)
        .await
        .unwrap();
    assert_eq!(
        behind.len(),
        1,
        "the second waits for nothing but the first"
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_graph_outage_while_creating_leaves_no_orphan_rows() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    w.rebac.set_unavailable(true);

    let err = w.try_folder(&ctx, root, "a").await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(
        w.count("SELECT count(*) FROM nodes WHERE name = 'a'").await,
        0
    );
    let rows = w.rows().await;
    let tail: Vec<_> = rows.iter().rev().take(2).map(|r| r.1.as_str()).collect();
    assert_eq!(
        tail,
        ["pending", "cancelled"],
        "the inverse follows the cancelled write"
    );

    w.rebac.set_unavailable(false);
    w.relay().await;
    assert_eq!(
        w.count("SELECT count(*) FROM relationship_outbox WHERE state = 'pending'")
            .await,
        0
    );
    assert!(
        w.graph()
            .iter()
            .all(|r| r.object().ty() != rustdrive_domain::ObjectType::Folder
                || r.object().id() == root.as_uuid())
    );
}

#[tokio::test]
async fn a_move_rewrites_one_parent_relationship_in_one_write() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    let a = w.folder(&ctx, root, "a").await;
    let b = w.folder(&ctx, root, "b").await;
    let calls = w.rebac.calls();

    let cmd = UpdateNode {
        parent: Some(b.id),
        ..UpdateNode::new(a.id)
    };
    let moved = tree::update_node(&w.services, &ctx, cmd, |_| Ok(()))
        .await
        .unwrap()
        .node;

    assert_eq!(w.rebac.calls(), calls + 1);
    let parents: Vec<_> = w
        .graph()
        .into_iter()
        .filter(|r| r.object() == ObjectRef::node(&a))
        .collect();
    assert_eq!(parents, [parent_of(&moved).unwrap()]);
}

#[tokio::test]
async fn a_promotion_before_the_compensation_of_the_add_is_kept() {
    let Some(w) = World::new().await else { return };
    let olga = w.sign_in("olga").await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    let bob = SubjectId::new("bob");
    let gate = w.hold_next_write();

    let add = drives::put_member(&w.services, &olga, team.id, bob.clone(), DriveRole::Member);
    let promote = gate.meanwhile(drives::put_member(
        &w.services,
        &olga,
        team.id,
        bob.clone(),
        DriveRole::Organizer,
    ));
    let (added, promoted) = tokio::join!(add, promote);

    assert_eq!(added.unwrap_err().code(), ErrorCode::Unavailable);
    promoted.unwrap();
    let role: String = sqlx::query_scalar(
        "SELECT role FROM drive_members WHERE drive_id = $1 AND subject_id = 'bob'",
    )
    .bind(team.id.as_uuid())
    .fetch_one(w.db.pool())
    .await
    .unwrap();
    assert_eq!(
        role, "organizer",
        "the compensation left the promotion alone"
    );
    w.relay().await;
    let expected: BTreeSet<Relationship> = drive_role(&team, &bob, DriveRole::Organizer)
        .unwrap()
        .into_iter()
        .collect();
    let bobs: BTreeSet<Relationship> = w
        .graph()
        .into_iter()
        .filter(|r| r.subject() == expected.first().unwrap().subject())
        .collect();
    assert_eq!(bobs, expected);
}

#[tokio::test]
async fn a_failed_add_is_reverted_when_nothing_changed_since() {
    let Some(w) = World::new().await else { return };
    let olga = w.sign_in("olga").await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    let gate = w.hold_next_write();

    let add = drives::put_member(
        &w.services,
        &olga,
        team.id,
        SubjectId::new("bob"),
        DriveRole::Member,
    );
    let (added, ()) = tokio::join!(add, gate.meanwhile(async {}));

    assert_eq!(added.unwrap_err().code(), ErrorCode::Unavailable);
    assert_eq!(
        w.count("SELECT count(*) FROM drive_members WHERE subject_id = 'bob'")
            .await,
        0,
        "the member row's version matched, so the add was undone"
    );
}

#[tokio::test]
async fn a_second_move_before_the_compensation_of_the_first_is_kept() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    let from = w.folder(&ctx, root, "a").await;
    let first_target = w.folder(&ctx, root, "b").await;
    let last_target = w.folder(&ctx, root, "c").await;
    let x = w.folder(&ctx, from.id, "x").await;
    let to = |parent: NodeId| UpdateNode {
        parent: Some(parent),
        ..UpdateNode::new(x.id)
    };
    let gate = w.hold_next_write();

    let first = tree::update_node(&w.services, &ctx, to(first_target.id), |_| Ok(()));
    let second = gate.meanwhile(tree::update_node(
        &w.services,
        &ctx,
        to(last_target.id),
        |_| Ok(()),
    ));
    let (first, second) = tokio::join!(first, second);

    assert_eq!(first.unwrap_err().code(), ErrorCode::Unavailable);
    let moved = second.unwrap().node;
    let parent: uuid::Uuid = sqlx::query_scalar("SELECT parent_id FROM nodes WHERE id = $1")
        .bind(x.id.as_uuid())
        .fetch_one(w.db.pool())
        .await
        .unwrap();
    assert_eq!(parent, last_target.id.as_uuid(), "not moved back");
    w.relay().await;
    let parents: Vec<_> = w
        .graph()
        .into_iter()
        .filter(|r| r.object() == ObjectRef::node(&x))
        .collect();
    assert_eq!(parents, [parent_of(&moved).unwrap()]);
}

#[tokio::test]
async fn rejected_and_undecodable_entries_fail_without_stalling_the_relay() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    let a = w.folder(&ctx, root, "a").await;
    w.relay().await;
    sqlx::query("DELETE FROM relationship_outbox")
        .execute(w.db.pool())
        .await
        .unwrap();
    let uow = &w.services.uow;
    let mut tx = uow.begin().await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let write_a = batch(writes(vec![parent_of(&a).unwrap()]));
        ids.push(tx.outbox().enqueue(&write_a).await.unwrap().0);
    }
    tx.commit().await.unwrap();
    sqlx::query(
        "UPDATE relationship_outbox SET payload = '{\"ops\": [{\"op\": \"grant\"}]}' \
         WHERE id = $1",
    )
    .bind(ids[1])
    .execute(w.db.pool())
    .await
    .unwrap();
    let rejecting = |on| {
        w.gated
            .rejecting
            .store(on, std::sync::atomic::Ordering::SeqCst);
    };
    rejecting(true);
    tokio::time::sleep(TIMING.lease + Duration::from_millis(50)).await;
    let relay = OutboxRelay::new(w.gated.clone(), w.services.uow.clone(), TIMING).with_batch(1);

    let err = run(Arc::new(relay)).await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Internal, "the failure is reported");
    let rows = w.rows().await;
    assert_eq!(rows[0].1, "failed", "rejected");
    assert_eq!(rows[1].1, "failed", "undecodable");
    rejecting(false);
    w.relay().await;
    let states: Vec<_> = w.rows().await.into_iter().map(|r| r.1).collect();
    assert_eq!(states, ["failed", "failed", "delivered"]);
}

#[tokio::test]
async fn settled_entries_are_pruned_by_age_and_the_rest_stay() {
    let Some(w) = World::new().await else { return };
    let ctx = w.sign_in("alice").await;
    let root = w.root(&ctx).await;
    w.folder(&ctx, root, "a").await;
    sqlx::query(
        "INSERT INTO relationship_outbox (tenant_id, payload, objects, state, created_at) \
         SELECT tenant_id, payload, objects, s, now() - interval '8 days' \
         FROM (SELECT * FROM relationship_outbox LIMIT 1) AS o, \
              unnest(ARRAY['pending', 'cancelled', 'failed']) AS s",
    )
    .execute(w.db.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE relationship_outbox SET created_at = now() - interval '8 days' WHERE state = 'delivered'")
        .execute(w.db.pool())
        .await
        .unwrap();
    w.folder(&ctx, root, "b").await;

    run(Arc::new(OutboxPrune::new(w.services.uow.clone())))
        .await
        .unwrap();

    let mut left: Vec<_> = w.rows().await.into_iter().map(|r| r.1).collect();
    left.sort();
    assert_eq!(
        left,
        ["delivered", "failed", "pending"],
        "the new delivery and the unsettled"
    );
}

/// A lock lost after `left` checks, as when the worker running the backfill is killed.
#[derive(Debug)]
struct Dying {
    left: usize,
}

#[async_trait]
impl SingletonGuard for Dying {
    async fn still_held(&mut self) -> bool {
        self.left = self.left.saturating_sub(1);
        self.left > 0
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn the_backfill_resumes_after_a_kill_and_gives_members_their_phase_1_access() {
    let Some(w) = World::new().await else { return };
    let olga = w.sign_in("olga").await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    drives::put_member(
        &w.services,
        &olga,
        team.id,
        SubjectId::new("bob"),
        DriveRole::Member,
    )
    .await
    .unwrap();
    let mut parent = team.root;
    let mut nodes = Vec::new();
    for name in ["a", "b", "c", "d"] {
        let node = w.folder(&olga, parent, name).await;
        parent = node.id;
        nodes.push(node);
    }
    // Phase-1 data: no relationship anywhere yet.
    sqlx::query("DELETE FROM relationship_outbox")
        .execute(w.db.pool())
        .await
        .unwrap();
    for r in w.rebac.relationships() {
        w.rebac
            .write(&batch(vec![RelationshipOp::Delete(r)]))
            .await
            .unwrap();
    }

    let job = RebacBackfill::new(w.services.uow.clone()).with_page(2);
    job.tick(&mut Dying { left: 2 }).await.unwrap();
    let partial = w.count("SELECT count(*) FROM relationship_outbox").await;
    job.tick(&mut Dying { left: 100 }).await.unwrap();
    assert!(w.count("SELECT count(*) FROM relationship_outbox").await > partial);
    run(Arc::new(RebacBackfill::new(w.services.uow.clone())))
        .await
        .unwrap();
    w.relay().await;

    let ops: Vec<RelationshipOp> = {
        let mut tx = w.services.uow.begin().await.unwrap();
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM relationship_outbox ORDER BY id")
            .fetch_all(w.db.pool())
            .await
            .unwrap();
        let mut ops = Vec::new();
        for id in ids {
            let entry = tx
                .outbox()
                .get(olga.tenant, rustdrive_application::ports::OutboxId(id));
            ops.extend(entry.await.unwrap().unwrap().batch.ops().to_vec());
        }
        ops
    };
    let unique: HashSet<&RelationshipOp> = ops.iter().collect();
    assert_eq!(unique.len(), ops.len(), "nothing enqueued twice");
    let mut expected: BTreeSet<Relationship> =
        nodes.iter().map(|n| parent_of(n).unwrap()).collect();
    expected.extend(rustdrive_application::outbox::tuples::new_drive(&team).unwrap());
    expected.extend(drive_role(&team, &SubjectId::new("bob"), DriveRole::Member).unwrap());
    let olga_home = drives::list_drives(&w.services, &olga).await.unwrap();
    for view in &olga_home {
        if view.drive.id != team.id {
            expected.extend(rustdrive_application::outbox::tuples::new_drive(&view.drive).unwrap());
        }
    }
    assert_eq!(w.graph(), expected);
    let deep = nodes.last().unwrap();
    let check = |who: &str, access| {
        Check::new(
            olga.tenant,
            SubjectId::new(who),
            access,
            ObjectRef::node(deep),
        )
        .unwrap()
    };
    assert_eq!(
        w.rebac.check(&check("bob", Access::Write)).await.unwrap(),
        Allowed
    );
    assert_eq!(
        w.rebac.check(&check("bob", Access::Manage)).await.unwrap(),
        Denied
    );
    assert_eq!(
        w.rebac.check(&check("olga", Access::Manage)).await.unwrap(),
        Allowed
    );
    assert_eq!(
        w.count("SELECT count(*) FROM rebac_backfill_progress WHERE NOT done")
            .await,
        0
    );
}

struct DropDatabase {
    admin_url: String,
    name: String,
}

impl Drop for DropDatabase {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

async fn fresh_db() -> Option<(Database, DropDatabase)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_outbox_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_outbox_` plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 16,
    })
    .unwrap();
    Some((db, DropDatabase { admin_url, name }))
}
