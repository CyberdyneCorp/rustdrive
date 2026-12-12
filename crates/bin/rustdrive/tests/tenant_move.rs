//! Tenant moves between two PostgreSQL shards (phase 8, decisions T5 and T16): the catalog
//! lives in `s0`'s database, `s1` is a second database on the same server.
//!
//! - The fence waits for the tenant's in-flight transactions; while fenced, the tenant's
//!   transactions read but every write fails (SQLSTATE 25006, `tenant_moving`), and another
//!   tenant of the shard writes as before.
//! - A whole move (copied by a JSON stand-in for W2-MOVE-COPY's `PgTenantMover`): the tenant
//!   is served from `s1` at epoch 2, its audit chain there ends with `tenant.moved` after every
//!   copied entry and verifies, its next event number exceeds every copied one, and `s0`
//!   refuses it.
//! - A job running past the drain timeout aborts the move, and an abort during the copy
//!   leaves the source writable and the destination without a row of the tenant.
//! - `rustdrive admin tenant move|move-status|move-abort` end to end against both databases, and
//!   their argument checks and messages without any database (that test needs nothing).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser) and `psql`; skipped when unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[path = "../../../client/tests/support/json_mover.rs"]
mod json_mover;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use json_mover::JsonMover;
use rustdrive_application::audit::{
    AuditWriter, CheckpointPolicy, VerifyPolicy, WriterSettings, verify_chain,
};
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeBlobStore, FakeHooks, FakeKms, FakeSingletonLock};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::shard_move_control::{MoveLease, ShardMoveControl as _};
use rustdrive_application::ports::tenant_mover::{
    CopiedRows, PurgeProgress, TableChecksum, TenantMover,
};
use rustdrive_application::ports::tenant_moves::{MoveStep, MoveStore as _, TenantMove};
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveSettings, TenantMoves, UnwiredReplicator,
};
use rustdrive_application::usecases::drives::list_drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::shard::{PlacementEpoch, PlacementState, Shard, ShardId};
use rustdrive_domain::{OrgId, Role, Scope, SubjectId, TenantId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::PgPool;
use support::node::TestDatabase;

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

fn s0() -> ShardId {
    ShardId::single()
}

fn s1() -> ShardId {
    ShardId::parse("s1").unwrap()
}

/// Two migrated shard databases, the catalog in `s0`'s, both shards registered.
struct TwoShards {
    // Dropped last: the pools close first.
    _s1_db: TestDatabase,
    _s0_db: TestDatabase,
    urls: [String; 2],
    s0: Database,
    s1: Database,
    catalog: CatalogDb,
}

impl TwoShards {
    async fn new() -> Option<Self> {
        let Ok(admin) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
            eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
            return None;
        };
        let (s0_db, s1_db) = (TestDatabase::new(&admin), TestDatabase::new(&admin));
        let connect = |url: &str| {
            Database::connect_lazy(&DbSettings {
                url: url.to_owned(),
                max_connections: 8,
            })
            .unwrap()
        };
        let (first, second) = (connect(&s0_db.url), connect(&s1_db.url));
        first.migrate().await.unwrap();
        second.migrate().await.unwrap();
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: s0_db.url.clone(),
            max_connections: 4,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let directory = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids));
        for id in [s0(), s1()] {
            directory.register_shard(&Shard::open(id)).await.unwrap();
        }
        Some(Self {
            urls: [s0_db.url.clone(), s1_db.url.clone()],
            _s0_db: s0_db,
            _s1_db: s1_db,
            s0: first,
            s1: second,
            catalog,
        })
    }

    fn db(&self, shard: &ShardId) -> &Database {
        if *shard == s0() { &self.s0 } else { &self.s1 }
    }

    fn pool(&self, shard: &ShardId) -> &PgPool {
        self.db(shard).pool()
    }

    fn pools(&self) -> BTreeMap<ShardId, PgPool> {
        BTreeMap::from([
            (s0(), self.s0.pool().clone()),
            (s1(), self.s1.pool().clone()),
        ])
    }

    /// The move use cases, copying with `mover`.
    fn moves(&self, mover: Arc<dyn TenantMover>, settings: MoveSettings) -> TenantMoves {
        let ids = Arc::new(UuidV7Ids);
        let deps = MoveDeps {
            directory: Arc::new(PgTenantDirectory::new(&self.catalog, ids.clone())),
            store: Arc::new(PgMoveStore::new(&self.catalog)),
            control: Arc::new(PgShardMoveControl::new([
                (s0(), self.s0.clone()),
                (s1(), self.s1.clone()),
            ])),
            mover,
            replicator: Arc::new(UnwiredReplicator),
            verifier: Arc::new(rustdrive_postgres::moves::PgMoveVerifier::new(
                std::collections::BTreeMap::from([
                    (s0(), self.s0.pool().clone()),
                    (s1(), self.s1.pool().clone()),
                ]),
            )),
            clock: Arc::new(SystemClock),
            ids,
        };
        TenantMoves::new(deps, settings)
    }

    async fn json_mover(&self) -> Arc<dyn TenantMover> {
        Arc::new(JsonMover::new(self.pools(), self.s0.pool()).await)
    }

    /// Provisions `org` on `s0` through the use cases (tenant, KEK, personal drive) and
    /// records its placement in the catalog; returns its admin's context.
    async fn tenant(&self, org: &str) -> RequestContext {
        let services = services(&self.s0);
        let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));
        let roles = BTreeSet::from([Role::Admin]);
        let caller = Caller {
            org: OrgId::new(org),
            subject: SubjectId::new("root"),
            roles: roles.clone(),
        };
        let tenant = provisioner.resolve(&caller).await.unwrap();
        sqlx::query(
            "INSERT INTO rustdrive_catalog.tenant_placements
                 (tenant_id, org_id, short_id, shard_id, state)
             SELECT id, org_id, short_id, 's0', 'active' FROM tenants WHERE id = $1",
        )
        .bind(tenant.as_uuid())
        .execute(self.s0.pool())
        .await
        .unwrap();
        RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant,
            subject: SubjectId::new("root"),
            permissions: permissions_for(&roles),
            roles,
            scopes: Scope::ALL.into_iter().collect(),
            request_id: None,
        }
    }

    async fn residency(&self, shard: &ShardId, tenant: TenantId) -> Option<(String, i64)> {
        sqlx::query_as("SELECT state, epoch FROM tenant_residency WHERE tenant_id = $1")
            .bind(tenant.as_uuid())
            .fetch_optional(self.pool(shard))
            .await
            .unwrap()
    }

    async fn placement(&self, tenant: TenantId) -> (String, i64, String) {
        sqlx::query_as(
            "SELECT shard_id, epoch, state FROM rustdrive_catalog.tenant_placements
             WHERE tenant_id = $1",
        )
        .bind(tenant.as_uuid())
        .fetch_one(self.s0.pool())
        .await
        .unwrap()
    }

    /// The tenant's rows in every table `mover` copies, on `shard`.
    async fn rows(&self, mover: &dyn TenantMover, shard: &ShardId, tenant: TenantId) -> u64 {
        let mut rows = 0;
        for table in mover.tables() {
            rows += mover.checksum(shard, tenant, &table).await.unwrap().rows;
        }
        rows
    }
}

/// Every port over `db`, with the fake blob store and KMS.
fn services(db: &Database) -> Services {
    let kms = Arc::new(FakeKms);
    Services {
        uow: Arc::new(PgUnitOfWork::new(db)),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(PgAuditLog::new(db)),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(db))),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        settings: Settings::default(),
    }
}

fn settings() -> MoveSettings {
    MoveSettings {
        poll: Duration::from_millis(50),
        ..MoveSettings::default()
    }
}

/// Chains every pending audited event of `db`.
async fn chain(db: &Database) {
    let writer = AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(FakeSingletonLock::default()),
        Arc::new(FakeKms),
        Arc::new(SystemClock),
        WriterSettings {
            batch: 100,
            checkpoints: CheckpointPolicy {
                every_entries: 10_000,
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId("audit-key".into()),
        },
    );
    while writer.tick().await.unwrap().appended > 0 {}
}

/// What the worker does before a move can drain: chain the audited events and relay the
/// relationship outbox (no graph here, so the relay only marks the entries delivered).
async fn settle(db: &Database) {
    chain(db).await;
    sqlx::query("UPDATE relationship_outbox SET state = 'delivered', delivered_at = now() WHERE state = 'pending'")
        .execute(db.pool())
        .await
        .unwrap();
}

/// Enters the tenant gate in a new transaction of `pool` and runs `statement` there.
async fn gated(pool: &PgPool, tenant: TenantId, statement: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT rustdrive_enter_tenant($1, 1)")
        .bind(tenant.as_uuid())
        .execute(&mut *tx)
        .await?;
    sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
        .bind(tenant.as_uuid())
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

fn sqlstate(result: Result<(), sqlx::Error>) -> Option<String> {
    match result {
        Err(sqlx::Error::Database(db)) => db.code().map(std::borrow::Cow::into_owned),
        Err(other) => panic!("{other}"),
        Ok(()) => None,
    }
}

/// A write of the tenant's own rows, valid on any shard that holds it.
const WRITE: &str = "UPDATE tenants SET org_id = org_id WHERE id = $1";
/// A read of the tenant's rows.
const READ: &str = "SELECT count(*) FROM nodes WHERE tenant_id = $1";

#[tokio::test(flavor = "multi_thread")]
async fn the_fence_waits_for_the_tenant_then_keeps_reads_and_refuses_writes() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let a = shards.tenant("org-a").await.tenant;
    let b = shards.tenant("org-b").await.tenant;
    let control = PgShardMoveControl::new([(s0(), shards.s0.clone())]);
    let pool = shards.s0.pool();

    // An in-flight transaction of A holds the gate lock shared: the fence times out.
    let mut in_flight = pool.begin().await.unwrap();
    sqlx::query("SELECT rustdrive_enter_tenant($1, 1)")
        .bind(a.as_uuid())
        .execute(&mut *in_flight)
        .await
        .unwrap();
    let short = Duration::from_millis(200);
    let first = PlacementEpoch::FIRST;
    assert!(
        !control
            .fence(&s0(), a, first, short, &Lease(true))
            .await
            .unwrap()
    );
    // B's transactions never wait on A's fence.
    assert_eq!(sqlstate(gated(pool, b, WRITE).await), None);
    in_flight.commit().await.unwrap();
    // A node that lost its lease fences nothing.
    let lost = control.fence(&s0(), a, first, short, &Lease(false)).await;
    assert_eq!(lost.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(shards.residency(&s0(), a).await, Some(("active".into(), 1)));
    assert!(
        control
            .fence(&s0(), a, first, short, &Lease(true))
            .await
            .unwrap()
    );
    let again = control.fence(&s0(), a, first, short, &Lease(true)).await;
    assert!(again.unwrap(), "idempotent");

    assert_eq!(sqlstate(gated(pool, a, READ).await), None, "reads proceed");
    assert_eq!(
        sqlstate(gated(pool, a, WRITE).await).as_deref(),
        Some("25006"),
        "writes fail as read-only (tenant_moving)"
    );
    assert_eq!(
        sqlstate(gated(pool, b, WRITE).await),
        None,
        "B is unaffected"
    );

    // Nor does it unfence: the tenant stays fenced for the node that holds the move.
    let lost = control.unfence(&s0(), a, first, &Lease(false)).await;
    assert_eq!(lost.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(shards.residency(&s0(), a).await, Some(("fenced".into(), 1)));
    // An unfence for another epoch (another move) is refused too.
    let other = control
        .unfence(&s0(), a, PlacementEpoch(2), &Lease(true))
        .await;
    assert_eq!(other.unwrap_err().code(), ErrorCode::Conflict);

    control
        .unfence(&s0(), a, first, &Lease(true))
        .await
        .unwrap();
    assert_eq!(sqlstate(gated(pool, a, WRITE).await), None);
}

/// A [`MoveLease`] that is held (`true`) or lost.
struct Lease(bool);

#[async_trait]
impl MoveLease for Lease {
    async fn renew(&self) -> Result<bool, AppError> {
        Ok(self.0)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_placement_write_needs_the_move_lease_in_its_transaction() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let a = shards.tenant("org-a").await.tenant;
    let moves = shards.moves(shards.json_mover().await, settings());
    let started = moves
        .start(&OrgId::new("org-a"), &s1(), false, "test")
        .await
        .unwrap();
    let claimed = moves
        .mover("node-a")
        .claim(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    let store = PgMoveStore::new(&shards.catalog);
    let moving = (s0(), PlacementEpoch::FIRST, PlacementState::Moving);
    let write = |owner: &'static str| {
        let (store, m, moving) = (store.clone(), claimed.clone(), moving.clone());
        async move {
            store
                .set_placement(&m, owner, &moving.0, moving.1, moving.2)
                .await
        }
    };
    assert!(!write("node-b").await.unwrap(), "not the lease holder");
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "active".into()));
    assert!(write("node-a").await.unwrap());
    assert!(write("node-a").await.unwrap(), "idempotent");
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "moving".into()));

    // Once the lease expired, its former holder writes nothing.
    sqlx::query(
        "UPDATE rustdrive_catalog.tenant_moves SET lease_until = now() - interval '1 second'
         WHERE id = $1",
    )
    .bind(started.id.0)
    .execute(shards.s0.pool())
    .await
    .unwrap();
    let back = store
        .set_placement(
            &claimed,
            "node-a",
            &s0(),
            PlacementEpoch::FIRST,
            PlacementState::Active,
        )
        .await
        .unwrap();
    assert!(!back);
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "moving".into()));

    // A placement that another move changed is never overwritten.
    let claimed = moves
        .mover("node-c")
        .claim(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "UPDATE rustdrive_catalog.tenant_placements SET shard_id = 's1', epoch = 2
         WHERE tenant_id = $1",
    )
    .bind(a.as_uuid())
    .execute(shards.s0.pool())
    .await
    .unwrap();
    let err = store
        .set_placement(
            &claimed,
            "node-c",
            &s0(),
            PlacementEpoch::FIRST,
            PlacementState::Active,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_moves_to_the_other_shard_and_its_chain_ends_with_tenant_moved() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let admin = shards.tenant("org-a").await;
    let a = admin.tenant;
    let source = services(&shards.s0);
    let drive = list_drives(&source, &admin).await.unwrap().remove(0).drive;
    let folder = CreateFolder {
        parent: drive.root,
        name: "before the move".into(),
    };
    create_folder(&source, &admin, folder).await.unwrap();
    settle(&shards.s0).await;
    let log = PgAuditLog::new(&shards.s0);
    let source_head = log.head(a).await.unwrap().unwrap();

    let copier = shards.json_mover().await;
    let moves = shards.moves(copier.clone(), settings());
    let started = moves
        .start(&OrgId::new("org-a"), &s1(), false, "test")
        .await
        .unwrap();
    let rested = moves
        .mover("node-a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    assert_eq!(
        rested.verification.as_ref().unwrap()["audit_head"]["matches"],
        true
    );

    assert_eq!(shards.residency(&s1(), a).await, Some(("active".into(), 2)));
    assert_eq!(
        shards.residency(&s0(), a).await,
        Some(("departed".into(), 1))
    );
    assert_eq!(shards.placement(a).await, ("s1".into(), 2, "active".into()));
    let refused = sqlx::query("SELECT rustdrive_enter_tenant($1, 2)")
        .bind(a.as_uuid())
        .execute(shards.s0.pool())
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("tenant_not_here"), "{refused}");

    // The tenant is served from s1: its drives, through the use cases.
    let destination = services(&shards.s1);
    let drives = list_drives(&destination, &admin).await.unwrap();
    assert_eq!(drives[0].drive.id, drive.id);

    // The chain continues on s1: tenant.moved right after the copied head, and it verifies.
    chain(&shards.s1).await;
    let moved_log = PgAuditLog::new(&shards.s1);
    let entries = moved_log
        .entries(a, 1, &PageRequest::first(500))
        .await
        .unwrap()
        .items;
    let last = entries.last().unwrap();
    assert_eq!(last.action, "tenant.moved");
    assert_eq!(last.seq, source_head.seq + 1);
    assert_eq!(last.prev_hash, source_head.hash);
    assert_eq!(last.payload["from"], "s0");
    assert_eq!(last.payload["to"], "s1");
    let report = verify_chain(
        &moved_log,
        &FakeKms,
        &VerifyPolicy::default(),
        a,
        1,
        SystemClock.now(),
    )
    .await
    .unwrap();
    assert!(report.ok(), "{report:?}");

    // Every copied event keeps its number; the tenant's next one is higher.
    let copied_max: i64 =
        sqlx::query_scalar("SELECT max(seq) FROM events WHERE tenant_id = $1 AND moved_in")
            .bind(a.as_uuid())
            .fetch_one(shards.s1.pool())
            .await
            .unwrap();
    let folder = CreateFolder {
        parent: drive.root,
        name: "after the move".into(),
    };
    create_folder(&destination, &admin, folder).await.unwrap();
    let newest: i64 = sqlx::query_scalar("SELECT max(seq) FROM events WHERE tenant_id = $1")
        .bind(a.as_uuid())
        .fetch_one(shards.s1.pool())
        .await
        .unwrap();
    assert!(newest > copied_max, "{newest} > {copied_max}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_running_past_the_drain_timeout_aborts_and_gives_back_the_writes() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let a = shards.tenant("org-a").await.tenant;
    sqlx::query(
        "INSERT INTO jobs (tenant_id, id, kind, state, max_attempts, locked_by, locked_until)
         VALUES ($1, gen_random_uuid(), 'test.slow', 'running', 1, 'worker-1',
                 now() + interval '1 hour')",
    )
    .bind(a.as_uuid())
    .execute(shards.s0.pool())
    .await
    .unwrap();
    settle(&shards.s0).await;
    let copier = shards.json_mover().await;
    let quick = MoveSettings {
        drain_timeout: Duration::from_secs(1),
        ..settings()
    };
    let moves = shards.moves(copier.clone(), quick);
    let started = moves
        .start(&OrgId::new("org-a"), &s1(), false, "test")
        .await
        .unwrap();
    let ended = moves
        .mover("node-a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.step, MoveStep::Aborted);
    let error = ended.error.unwrap();
    assert!(
        error.contains("drain timed out") && error.contains("1 running jobs"),
        "{error}"
    );
    assert!(ended.fenced_at.is_some());

    assert_eq!(shards.residency(&s0(), a).await, Some(("active".into(), 1)));
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "active".into()));
    assert_eq!(sqlstate(gated(shards.s0.pool(), a, WRITE).await), None);
    assert_eq!(shards.rows(copier.as_ref(), &s1(), a).await, 0);
}

/// Copies like [`JsonMover`] but fails at the copy of `failing`, as a destination that goes
/// away in the middle of the copy.
#[derive(Debug)]
struct FailingAt {
    inner: Arc<dyn TenantMover>,
    failing: String,
}

#[async_trait]
impl TenantMover for FailingAt {
    fn tables(&self) -> Vec<String> {
        self.inner.tables()
    }

    async fn copy_table(
        &self,
        from: &ShardId,
        to: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<CopiedRows, AppError> {
        if table == self.failing {
            return Err(AppError::shard_unavailable());
        }
        self.inner.copy_table(from, to, tenant, table).await
    }

    async fn checksum(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        table: &str,
    ) -> Result<TableChecksum, AppError> {
        self.inner.checksum(shard, tenant, table).await
    }

    async fn advance_sequences(&self, from: &ShardId, to: &ShardId) -> Result<(), AppError> {
        self.inner.advance_sequences(from, to).await
    }

    async fn may_receive(&self, shard: &ShardId, tenant: TenantId) -> Result<bool, AppError> {
        self.inner.may_receive(shard, tenant).await
    }

    async fn departed(&self, shard: &ShardId) -> Result<Vec<TenantId>, AppError> {
        self.inner.departed(shard).await
    }

    async fn purge_departed(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        batch_rows: u32,
    ) -> Result<PurgeProgress, AppError> {
        self.inner.purge_departed(shard, tenant, batch_rows).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_failing_during_the_copy_aborts_and_leaves_it_empty() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let admin = shards.tenant("org-a").await;
    let a = admin.tenant;
    settle(&shards.s0).await;
    let inner = shards.json_mover().await;
    let tables = inner.tables();
    let failing = tables[tables.len() - 1].clone();
    let failing_copier: Arc<dyn TenantMover> = Arc::new(FailingAt {
        inner: inner.clone(),
        failing,
    });
    let moves = shards.moves(failing_copier, settings());
    let started = moves
        .start(&OrgId::new("org-a"), &s1(), false, "test")
        .await
        .unwrap();
    let ended = moves
        .mover("node-a")
        .drive(Some(started.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.step, MoveStep::Aborted);
    assert!(ended.error.unwrap().contains("shard_unavailable"));

    assert!(shards.rows(inner.as_ref(), &s0(), a).await > 0);
    assert_eq!(
        shards.rows(inner.as_ref(), &s1(), a).await,
        0,
        "s1 holds no row of A"
    );
    assert_eq!(shards.residency(&s0(), a).await, Some(("active".into(), 1)));
    assert_eq!(
        shards.residency(&s1(), a).await,
        Some(("departed".into(), 2))
    );
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "active".into()));
    // Writable on the source through the use cases again.
    let source = services(&shards.s0);
    let drive = list_drives(&source, &admin).await.unwrap().remove(0).drive;
    let folder = CreateFolder {
        parent: drive.root,
        name: "after the abort".into(),
    };
    create_folder(&source, &admin, folder).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_move_of_a_tenant_is_refused_while_one_runs() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    shards.tenant("org-a").await;
    let moves = shards.moves(shards.json_mover().await, settings());
    let org = OrgId::new("org-a");
    let first = moves.start(&org, &s1(), false, "test").await.unwrap();
    let second = moves.start(&org, &s1(), false, "test").await.unwrap_err();
    assert_eq!(second.code(), rustdrive_application::ErrorCode::Conflict);
    // Its lease: one node at a time.
    let node_a = moves.mover("node-a");
    let claimed: TenantMove = node_a.claim(Some(first.id)).await.unwrap().unwrap();
    assert!(
        moves
            .mover("node-b")
            .claim(Some(first.id))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(claimed.lease_owner.as_deref(), Some("node-a"));
}

// ---- the command line ----

fn cli(shards: &TwoShards, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["admin", "tenant"])
        .args(args)
        .env_clear()
        .env("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &shards.urls[0])
        .env("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &shards.urls[1])
        .env("RUSTDRIVE_MOVE__DRAIN_TIMEOUT_SECONDS", "5")
        .output()
        .expect("run rustdrive")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The command with nothing configured, so nothing can connect.
fn unconfigured(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["admin", "tenant"])
        .args(args)
        .env_clear()
        .output()
        .expect("run rustdrive")
}

#[test]
fn the_move_commands_check_their_arguments_before_connecting() {
    // clap's usage errors: exit 2, naming the missing argument.
    for (args, missing) in [
        (&["move", "--org", "acme"][..], "--to"),
        (&["move", "--to", "s1"][..], "--org"),
        (&["move-status"][..], "--org"),
        (&["move-abort"][..], "--org"),
    ] {
        let out = unconfigured(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
        assert!(text(&out).contains(missing), "{args:?}: {}", text(&out));
    }
    // A malformed destination is refused before the missing database is noticed.
    let out = unconfigured(&["move", "--org", "acme", "--to", "S_1"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("--to: invalid shard ID"),
        "{}",
        text(&out)
    );
    // Without a database the commands say what to set, and print no report.
    for args in [
        &["move", "--org", "acme", "--to", "s1"][..],
        &["move-status", "--org", "acme"][..],
        &["move-abort", "--org", "acme"][..],
    ] {
        let out = unconfigured(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", text(&out));
        assert!(out.stdout.is_empty(), "{args:?}: {}", text(&out));
        assert!(
            text(&out).contains("database.url is not set"),
            "{args:?}: {}",
            text(&out)
        );
    }
    let help = Command::new(BIN)
        .args(["admin", "tenant", "--help"])
        .env_clear()
        .output()
        .expect("run rustdrive");
    assert!(help.status.success());
    for command in ["move", "move-status", "move-abort"] {
        assert!(text(&help).contains(command), "{}", text(&help));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_tenant_move_runs_reports_and_aborts_a_move() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let a = shards.tenant("org-a").await.tenant;
    settle(&shards.s0).await;

    let out = cli(&shards, &["move-status", "--org", "org-a"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("org-a has never moved"),
        "{}",
        text(&out)
    );

    let out = cli(&shards, &["move-abort", "--org", "org-a"]);
    assert!(!out.status.success(), "nothing to abort");

    // A whole move in the CLI's process, copied by `PgTenantMover`: cut over to s1, the source
    // rows kept for the retention.
    let b = shards.tenant("org-b").await.tenant;
    settle(&shards.s0).await;
    let out = cli(&shards, &["move", "--org", "org-b", "--to", "s1"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("step: cleanup_pending"), "{shown}");
    assert_eq!(shards.placement(b).await, ("s1".into(), 2, "active".into()));
    assert_eq!(shards.residency(&s1(), b).await, Some(("active".into(), 2)));
    assert_eq!(
        shards.residency(&s0(), b).await,
        Some(("departed".into(), 1))
    );
    let out = cli(&shards, &["move-status", "--org", "org-b"]);
    assert!(
        text(&out).contains("source rows kept until"),
        "{}",
        text(&out)
    );
    assert_eq!(shards.residency(&s0(), a).await, Some(("active".into(), 1)));

    // A move to the tenant's own shard, an unknown shard and an unknown organization are
    // refused before anything changes.
    for (org, to) in [("org-a", "s0"), ("org-a", "s9"), ("org-x", "s1")] {
        let out = cli(&shards, &["move", "--org", org, "--to", to]);
        assert!(!out.status.success(), "{org} -> {to}: {}", text(&out));
    }
    let out = cli(&shards, &["move", "--org", "org-a", "--to", "S_1"]);
    assert!(text(&out).contains("invalid shard ID"), "{}", text(&out));

    // An abort requested while another node holds the move: recorded, carried out by it.
    let moves = shards.moves(shards.json_mover().await, settings());
    let started = moves
        .start(&OrgId::new("org-a"), &s1(), false, "test")
        .await
        .unwrap();
    let node = moves.mover("worker-1");
    node.claim(Some(started.id)).await.unwrap().unwrap();
    let out = cli(&shards, &["move-abort", "--org", "org-a"]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("abort requested"), "{}", text(&out));
    let aborted = node.drive(Some(started.id)).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
}

/// The tenant's pending relationship outbox entries on `shard`, oldest first.
async fn pending_outbox(shards: &TwoShards, shard: &ShardId, tenant: TenantId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload::text FROM relationship_outbox
         WHERE tenant_id = $1 AND state = 'pending' ORDER BY id",
    )
    .bind(tenant.as_uuid())
    .fetch_all(shards.pool(shard))
    .await
    .unwrap()
}

/// Without a graph (`authz.backend = "postgres"`, the default) nothing delivers the outbox:
/// the move does not wait for it (it used to time out in `draining`), and the pending entries
/// arrive on the destination in their order, numbered there, for a later switch to the graph
/// to deliver.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_without_a_graph_carries_the_pending_outbox_over() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    // A tenant of s1 holds s1's first outbox numbers, which the moved tenant's entries carry
    // on s0: copied with their numbers, they would collide.
    let s1_services = services(&shards.s1);
    let provisioner = Provisioner::new(&s1_services, KmsKeyId("test-master".into()));
    let resident = Caller {
        org: OrgId::new("org-s1"),
        subject: SubjectId::new("root"),
        roles: BTreeSet::from([Role::Admin]),
    };
    let resident = provisioner.resolve(&resident).await.unwrap();
    assert_ne!(
        pending_outbox(&shards, &s1(), resident).await,
        Vec::<String>::new()
    );
    let admin = shards.tenant("org-c").await;
    let c = admin.tenant;
    let source = services(&shards.s0);
    let drive = list_drives(&source, &admin).await.unwrap().remove(0).drive;
    for name in ["one", "two", "three"] {
        let folder = CreateFolder {
            parent: drive.root,
            name: name.into(),
        };
        create_folder(&source, &admin, folder).await.unwrap();
    }
    chain(&shards.s0).await;
    let pending = pending_outbox(&shards, &s0(), c).await;
    assert!(pending.len() >= 2, "{pending:?}");

    let out = cli(&shards, &["move", "--org", "org-c", "--to", "s1"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("step: cleanup_pending"), "{shown}");
    assert_eq!(pending_outbox(&shards, &s1(), c).await, pending);
    assert_ne!(
        pending_outbox(&shards, &s1(), resident).await,
        Vec::<String>::new()
    );
}
