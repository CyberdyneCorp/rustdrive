//! Online tenant moves on PostgreSQL (phase 9, tasks 3.1, 3.5 and 3.6; decisions L7, L13, L16).
//!
//! Without logical replication (`RUSTDRIVE_TEST_DATABASE_URL`, a superuser; skipped when unset):
//! - the catalog records an online move's mode, verification, replication state and fence
//!   attempts, an unfence clears its fence time, and `running` lists unfinished moves;
//! - job claims pause and resume on the shard (`tenant_residency.claims_paused_at`);
//! - `rustdrive admin shard check-replication` names every missing prerequisite and exits 1,
//!   `admin tenant move --mode online` refuses naming them, and `--mode auto` (the default)
//!   runs a fenced move instead.
//!
//! With logical replication (`scripts/pg_logical_pair.sh up` and its `env`: the variables
//! `RUSTDRIVE_LOGICAL_PUBLISHER_URL`, `RUSTDRIVE_LOGICAL_SUBSCRIBER_URL` and
//! `RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO`; skipped when unset): shard `s0` (and the catalog) on
//! the publisher, `s1` on the subscriber, the replication role with its grants on `s0`, and a
//! tenant that keeps writing through the tenant gate while it moves, as routed requests do (an
//! ungated writer ignores the fence and commits after the final marker):
//! - `rustdrive admin tenant move --mode online`: every write that succeeded is on `s1`, the
//!   events keep their numbers (`moved_in`) and the next one follows them, the writes were
//!   refused as `tenant_moving` for under 2 s, the departed source refuses the writer, and
//!   neither database keeps a replication object of the move;
//! - task 3.1: a mover killed in each online step (its lease dropped at the step's first
//!   record, and at the record that ends it, as phase 8's mover tests kill it) is resumed by
//!   another node, on connections of its own, which repeats the step and finishes the move;
//!   killed fenced and resumed after `move.online.max_fence_seconds`, the next node counts the
//!   time already spent fenced and unfences before fencing again;
//! - task 3.2: a subscriber lagging over `fence_max_lag_bytes` keeps the move in
//!   `catching_up` without fencing; a job of the tenant still running keeps it in
//!   `quiescing`, its claims paused, without refusing a write; a fence lock not granted in
//!   time leaves the tenant unfenced and the move back in `catching_up`, and the next attempt
//!   fences.
//!
//! The exit gate's isolation and fallback tests (tasks 9.1 and 9.4) are in
//! `tenant_move_online/exit_gate.rs`; the fenced and online moves of a tenant with usage
//! counters, caps, a plan and snapshots (quotas tasks 7.1 and 7.2) in
//! `tenant_move_online/usage.rs`, those of a tenant with retention policies and legal holds
//! (retention task 6.1) in `tenant_move_online/retention.rs`, those of a tenant with ready,
//! refused and pending thumbnails (thumbnails task 6.1) in `tenant_move_online/thumbnails.rs`, and
//! those of a tenant with AI insights, a consent and files that wait (ai-metadata-pipeline task
//! 5.1) in `tenant_move_online/insights.rs`.
//!
//! The logical tests run one at a time and drop the replication objects a failure leaves;
//! `.github/workflows/online-move.yml` runs them.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[path = "tenant_move_online/exit_gate.rs"]
mod exit_gate;
#[path = "tenant_move_online/insights.rs"]
mod insights;
#[path = "tenant_move_online/retention.rs"]
mod retention;
mod support;
#[path = "tenant_move_online/thumbnails.rs"]
mod thumbnails;
#[path = "tenant_move_online/usage.rs"]
mod usage;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::FutureExt as _;
use rustdrive_application::AppError;
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeBlobStore, FakeHooks, FakeKms, FakeSingletonLock};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::shard_move_control::ShardMoveControl as _;
use rustdrive_application::ports::tenant_moves::{
    MoveId, MoveMode, MoveStep, MoveStore, NewMove, StepChange, TenantMove, VerifyMode,
};
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveRequest, MoveSettings, OnlineSettings, Progress, TenantMoves,
};
use rustdrive_application::usecases::drives::list_drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::shard::{MoveModeRequest, PlacementEpoch, PlacementState, Shard, ShardId};
use rustdrive_domain::{NodeId, OrgId, Role, Scope, SubjectId, TenantId, Timestamp};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::{
    MoverShard, PgMoveVerifier, PgTenantMover, PgTenantReplicator, ReplicationShard,
    ReplicatorSettings,
};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgUnitOfWork};
use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use support::node::TestDatabase;
use uuid::Uuid;

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

fn s0() -> ShardId {
    ShardId::single()
}

fn s1() -> ShardId {
    ShardId::parse("s1").unwrap()
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Two migrated shard databases, created through `s0_admin` and `s1_admin` (superusers), the
/// catalog in `s0`'s, both shards registered.
struct Shards {
    // Dropped last: the pools close first.
    _s1_db: TestDatabase,
    _s0_db: TestDatabase,
    urls: [String; 2],
    s0: Database,
    s1: Database,
    catalog: CatalogDb,
}

impl Shards {
    /// On the test server, or `None` (skipped) without `RUSTDRIVE_TEST_DATABASE_URL`.
    async fn local() -> Option<Self> {
        let Some(admin) = var("RUSTDRIVE_TEST_DATABASE_URL") else {
            eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
            return None;
        };
        Some(Self::new(&admin, &admin).await)
    }

    async fn new(s0_admin: &str, s1_admin: &str) -> Self {
        let (s0_db, s1_db) = (TestDatabase::new(s0_admin), TestDatabase::new(s1_admin));
        let connect = |url: &str| {
            Database::connect_lazy(&DbSettings {
                url: url.to_owned(),
                max_connections: 6,
            })
            .unwrap()
        };
        let (first, second) = (connect(&s0_db.url), connect(&s1_db.url));
        first.migrate().await.unwrap();
        second.migrate().await.unwrap();
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: s0_db.url.clone(),
            max_connections: 2,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let directory = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids));
        for id in [s0(), s1()] {
            directory.register_shard(&Shard::open(id)).await.unwrap();
        }
        Self {
            urls: [s0_db.url.clone(), s1_db.url.clone()],
            _s0_db: s0_db,
            _s1_db: s1_db,
            s0: first,
            s1: second,
            catalog,
        }
    }

    fn pool(&self, shard: &ShardId) -> &PgPool {
        if *shard == s0() {
            self.s0.pool()
        } else {
            self.s1.pool()
        }
    }

    /// Provisions `org` on `s0` and records its placement; returns its admin's context.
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

    /// `rustdrive admin <args>` against both shards, with `extra` environment.
    fn cli(&self, args: &[&str], extra: &[(&str, String)]) -> Output {
        Command::new(BIN)
            .arg("admin")
            .args(args)
            .env_clear()
            .env("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &self.urls[0])
            .env("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &self.urls[1])
            .env("RUSTDRIVE_MOVE__DRAIN_TIMEOUT_SECONDS", "5")
            .envs(extra.iter().map(|(k, v)| (*k, v.as_str())))
            .output()
            .expect("run rustdrive")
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

/// The ports of `db` for `tenant` at placement `epoch`, as the router hands them to a request
/// (`wiring::GatedPorts`): every transaction enters the shard's tenant gate, so a fence makes
/// its writes fail with `tenant_moving` and a departed source refuses them.
fn tenant_services(db: &Database, tenant: TenantId, epoch: PlacementEpoch) -> Services {
    let uow = PgUnitOfWork::new(db).for_tenant(tenant, epoch);
    Services {
        search: Arc::new(rustdrive_postgres::PgSearchIndex::over(uow.clone())),
        relationships: Relationships::without_graph(uow.clone()),
        uow,
        ..services(db)
    }
}

/// Chains every pending audited event of `db`, as the worker's audit writer does.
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

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

async fn root(services: &Services, ctx: &RequestContext) -> NodeId {
    list_drives(services, ctx)
        .await
        .unwrap()
        .remove(0)
        .drive
        .root
}

async fn folder(services: &Services, ctx: &RequestContext, parent: NodeId, name: &str) {
    let cmd = CreateFolder {
        parent,
        name: name.to_owned(),
    };
    create_folder(services, ctx, cmd).await.unwrap();
}

// ---------------------------------------------------------------------------------------------
// Without logical replication
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_records_an_online_moves_state_and_an_unfence_clears_its_fence() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let a = shards.tenant("org-a").await.tenant;
    let store = PgMoveStore::new(&shards.catalog);
    let new = NewMove {
        id: MoveId(Uuid::now_v7()),
        tenant: a,
        from: s0(),
        to: s1(),
        from_epoch: PlacementEpoch::FIRST,
        mode: MoveMode::Online,
        verify_mode: VerifyMode::Incremental,
        force: false,
        estimate_seconds: 0,
        started_by: "test".into(),
    };
    let created = store.create(&new).await.unwrap();
    assert_eq!(
        (created.mode, created.verify_mode, created.fence_attempts),
        (MoveMode::Online, VerifyMode::Incremental, 0)
    );
    assert_eq!(created.replication, None);
    let running = store.running().await.unwrap();
    assert_eq!(running.iter().map(|m| m.id).collect::<Vec<_>>(), [new.id]);

    let lease = Duration::from_secs(60);
    store
        .claim(Some(new.id), "n", lease)
        .await
        .unwrap()
        .unwrap();
    let mut step = MoveStep::Planned;
    for next in [
        MoveStep::Preparing,
        MoveStep::Syncing,
        MoveStep::CatchingUp,
        MoveStep::Quiescing,
        MoveStep::Fencing,
    ] {
        store
            .advance(new.id, "n", step, &StepChange::to(next))
            .await
            .unwrap()
            .unwrap();
        step = next;
    }
    let state = serde_json::json!({"name": "rd_move_x", "marker": "0/16B3"});
    let fenced = StepChange {
        fenced_at: Some(time::OffsetDateTime::now_utc()),
        fence_attempts: Some(1),
        replication: Some(state.clone()),
        ..StepChange::to(MoveStep::Draining)
    };
    let draining = store.advance(new.id, "n", step, &fenced).await.unwrap();
    let draining = draining.unwrap();
    assert!(draining.fenced_at.is_some());
    assert_eq!(draining.fence_attempts, 1);
    assert_eq!(draining.replication, Some(state.clone()));

    // An unfence back to `catching_up` clears the fence time and keeps what it does not set.
    let unfenced = StepChange {
        unfenced: true,
        ..StepChange::to(MoveStep::CatchingUp)
    };
    let back = store
        .advance(new.id, "n", MoveStep::Draining, &unfenced)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back.step, MoveStep::CatchingUp);
    assert_eq!(back.fenced_at, None);
    assert_eq!((back.fence_attempts, back.replication), (1, Some(state)));
    let aborting = store.request_abort(new.id, "test", None).await.unwrap();
    assert!(aborting.abort_requested);
}

#[tokio::test(flavor = "multi_thread")]
async fn claims_paused_at_is_set_and_cleared_on_the_shard() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let a = shards.tenant("org-a").await.tenant;
    let control = PgShardMoveControl::new([(s0(), shards.s0.clone())]);
    let paused_at = || async {
        let at: Option<time::OffsetDateTime> = sqlx::query_scalar(
            "SELECT claims_paused_at FROM tenant_residency WHERE tenant_id = $1",
        )
        .bind(a.as_uuid())
        .fetch_one(shards.pool(&s0()))
        .await
        .unwrap();
        at
    };
    assert_eq!(paused_at().await, None);
    control.pause_claims(&s0(), a, true).await.unwrap();
    let first = paused_at().await.expect("paused");
    control.pause_claims(&s0(), a, true).await.unwrap();
    assert_eq!(
        paused_at().await,
        Some(first),
        "a second pause keeps the first time"
    );
    control.pause_claims(&s0(), a, false).await.unwrap();
    assert_eq!(paused_at().await, None);
    control.pause_claims(&s0(), a, false).await.unwrap();
    let unknown = TenantId::from_uuid(Uuid::now_v7());
    control.pause_claims(&s0(), unknown, true).await.unwrap();
    let err = control.pause_claims(&s1(), a, true).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::ShardUnavailable,
        "no connection to s1"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_prerequisites_online_is_refused_and_auto_moves_fenced() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let admin = shards.tenant("org-a").await;
    let a = admin.tenant;
    chain(&shards.s0).await;

    let out = shards.cli(&["shard", "check-replication", "s0", "s1"], &[]);
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(shown.contains("PREREQUISITE"), "{shown}");
    assert!(
        shown.contains("is not possible") && shown.contains("s0:"),
        "{shown}"
    );

    let online = [
        "tenant", "move", "--org", "org-a", "--to", "s1", "--mode", "online",
    ];
    let out = shards.cli(&online, &[]);
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(
        shown.contains("an online move from s0 to s1 is not possible"),
        "{shown}"
    );
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "active".into()));

    let out = shards.cli(&["tenant", "move", "--org", "org-a", "--to", "s1"], &[]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("mode: fenced"), "{shown}");
    assert!(shown.contains("step: cleanup_pending"), "{shown}");
    assert_eq!(shards.placement(a).await, ("s1".into(), 2, "active".into()));
}

// ---------------------------------------------------------------------------------------------
// With logical replication
// ---------------------------------------------------------------------------------------------

/// The replication role of L12, created on the publisher server by these tests.
const ROLE: &str = "rustdrive_replication";

/// How long a move may take before a test fails.
const WAIT: Duration = Duration::from_secs(240);

/// The logical tests share the two servers and the replication role: one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The online steps, in order (L7).
const ONLINE_STEPS: [MoveStep; 10] = [
    MoveStep::Preparing,
    MoveStep::Syncing,
    MoveStep::CatchingUp,
    MoveStep::Quiescing,
    MoveStep::Fencing,
    MoveStep::Draining,
    MoveStep::FinalSync,
    MoveStep::Verifying,
    MoveStep::CuttingOver,
    MoveStep::PostVerifying,
];

/// The logical pair of `scripts/pg_logical_pair.sh`.
struct Pair {
    publisher_url: String,
    subscriber_url: String,
    /// The publisher as the subscriber server reaches it, `key=value` without `dbname`.
    conninfo: String,
}

impl Pair {
    /// From the environment, or `None` (skipped) when a variable is unset.
    fn from_env() -> Option<Self> {
        let pair = (|| {
            Some(Self {
                publisher_url: var("RUSTDRIVE_LOGICAL_PUBLISHER_URL")?,
                subscriber_url: var("RUSTDRIVE_LOGICAL_SUBSCRIBER_URL")?,
                conninfo: var("RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO")?,
            })
        })();
        if pair.is_none() {
            eprintln!("skipping: the RUSTDRIVE_LOGICAL_* variables are unset");
        }
        pair
    }

    /// `database` on the publisher, as the subscriber server reaches it with the replication
    /// role.
    fn replication_url(&self, database: &str) -> String {
        let field = |key: &str| {
            self.conninfo
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        let host = field("host").unwrap_or_default();
        let port = field("port").unwrap_or_else(|| "5432".to_owned());
        format!("postgres://{ROLE}:{ROLE}@{host}:{port}/{database}?sslmode=disable")
    }

    /// Shard `s0` (with the catalog) on the publisher, `s1` on the subscriber, and the
    /// replication role with its grants in `s0` (L12).
    async fn shards(&self) -> Shards {
        let shards = Shards::new(&self.publisher_url, &self.subscriber_url).await;
        exec(
            &self.publisher_url,
            &format!(
                "DO $$ BEGIN
                     IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{ROLE}') THEN
                         CREATE ROLE {ROLE} LOGIN REPLICATION PASSWORD '{ROLE}';
                     END IF;
                 END $$;
                 ALTER ROLE {ROLE} LOGIN REPLICATION NOSUPERUSER PASSWORD '{ROLE}'"
            ),
        )
        .await;
        exec(&shards.urls[0], "SELECT rustdrive_grant_replication()").await;
        shards
    }
}

async fn exec(url: &str, sql: &str) {
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&mut conn)
        .await
        .unwrap();
}

/// Runs `body`, then `after` even when `body` panics.
async fn finally<T>(body: impl Future<Output = T>, after: impl Future<Output = ()>) -> T {
    let outcome = AssertUnwindSafe(body).catch_unwind().await;
    after.await;
    outcome.unwrap_or_else(|panic| resume_unwind(panic))
}

impl Shards {
    fn database(&self, shard: &ShardId) -> &str {
        let url = if *shard == s0() {
            &self.urls[0]
        } else {
            &self.urls[1]
        };
        url.rsplit_once('/').unwrap().1
    }

    /// The catalog's move store.
    fn store(&self) -> Arc<PgMoveStore> {
        Arc::new(PgMoveStore::new(&self.catalog))
    }

    /// A mover on connections of its own, keeping a departed source's rows for an hour.
    async fn mover(&self) -> PgTenantMover {
        let mut shards = BTreeMap::new();
        for (shard, url) in [(s0(), &self.urls[0]), (s1(), &self.urls[1])] {
            let roles = MoverShard {
                api: pool_as(url, "rustdrive_api").await,
                audit: pool_as(url, "rustdrive_audit_writer").await,
            };
            shards.insert(shard, roles);
        }
        PgTenantMover::new(shards, Duration::from_hours(1))
    }

    /// The move use cases of one mover node, on adapters and connections of its own as each
    /// process has: a node that dies takes its connections with it, and the snapshot it
    /// exported for verification pass 3. Without a logical `pair` it can only move fenced.
    async fn node(
        &self,
        pair: impl Into<Option<&Pair>>,
        store: Arc<dyn MoveStore>,
        settings: MoveSettings,
    ) -> TenantMoves {
        let ids = Arc::new(UuidV7Ids);
        let replication = pair
            .into()
            .map(|pair| pair.replication_url(self.database(&s0())));
        let replicator = PgTenantReplicator::new(
            BTreeMap::from([
                (
                    s0(),
                    ReplicationShard::connect_lazy(&self.urls[0], replication).unwrap(),
                ),
                (
                    s1(),
                    ReplicationShard::connect_lazy(&self.urls[1], None).unwrap(),
                ),
            ]),
            ReplicatorSettings {
                allow_insecure_transport: true,
                failover: false,
            },
        );
        let deps = MoveDeps {
            directory: Arc::new(PgTenantDirectory::new(&self.catalog, ids.clone())),
            store,
            control: Arc::new(
                PgShardMoveControl::new([(s0(), self.s0.clone()), (s1(), self.s1.clone())])
                    .without_outbox_relay(),
            ),
            mover: Arc::new(self.mover().await),
            replicator: Arc::new(replicator),
            verifier: Arc::new(PgMoveVerifier::new(BTreeMap::from([
                (s0(), pool_as(&self.urls[0], "rustdrive_api").await),
                (s1(), pool_as(&self.urls[1], "rustdrive_api").await),
            ]))),
            clock: Arc::new(SystemClock),
            ids,
        };
        TenantMoves::new(deps, settings)
    }

    /// Drops what replication objects a failed test left: the subscriptions of `s1`'s
    /// database (detached first), then the slots of `s0`'s, so both databases can be dropped.
    async fn scrub(&self) {
        if let Ok(mut conn) = PgConnection::connect(&self.urls[1]).await {
            let subs: Vec<String> = sqlx::query_scalar(
                "SELECT subname::text FROM pg_subscription
                 WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_all(&mut conn)
            .await
            .unwrap_or_default();
            for sub in subs {
                for sql in [
                    format!("ALTER SUBSCRIPTION {sub} DISABLE"),
                    format!("ALTER SUBSCRIPTION {sub} SET (slot_name = NONE)"),
                    format!("DROP SUBSCRIPTION {sub}"),
                ] {
                    let _ = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut conn).await;
                }
            }
        }
        let Ok(mut conn) = PgConnection::connect(&self.urls[0]).await else {
            return;
        };
        for _ in 0..20 {
            let left: i64 = sqlx::query_scalar(
                "SELECT count(CASE WHEN active THEN pg_terminate_backend(active_pid)
                                   ELSE pg_drop_replication_slot(slot_name) IS NULL END)
                 FROM pg_replication_slots WHERE database = current_database()",
            )
            .fetch_one(&mut conn)
            .await
            .unwrap_or(1);
            if left == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn residency(&self, shard: &ShardId, tenant: TenantId) -> String {
        sqlx::query_scalar("SELECT state FROM tenant_residency WHERE tenant_id = $1")
            .bind(tenant.as_uuid())
            .fetch_one(self.pool(shard))
            .await
            .unwrap()
    }

    async fn claims_paused(&self, tenant: TenantId) -> bool {
        sqlx::query_scalar(
            "SELECT claims_paused_at IS NOT NULL FROM tenant_residency WHERE tenant_id = $1",
        )
        .bind(tenant.as_uuid())
        .fetch_one(self.s0.pool())
        .await
        .unwrap()
    }

    /// Runs `sql` (with `$1` the tenant) on the source in one transaction entered through the
    /// tenant gate, as a routed request or a job of the tenant writes.
    async fn gated(&self, tenant: TenantId, sql: &str) {
        let mut tx = self.s0.pool().begin().await.unwrap();
        sqlx::query("SELECT rustdrive_enter_tenant($1, 1)")
            .bind(tenant.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(AssertSqlSafe(sql.to_owned()))
            .bind(tenant.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// The tenant's folders and files on `shard`, only those named in `names` when given.
    async fn nodes(&self, shard: &ShardId, tenant: TenantId, names: Option<&[String]>) -> usize {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM nodes
             WHERE tenant_id = $1 AND ($2::text[] IS NULL OR name = ANY($2))",
        )
        .bind(tenant.as_uuid())
        .bind(names)
        .fetch_one(self.pool(shard))
        .await
        .unwrap();
        usize::try_from(n).unwrap()
    }

    /// Source WAL the move's main slot has not had confirmed.
    async fn slot_lag(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT coalesce(max(pg_current_wal_lsn() - confirmed_flush_lsn), 0)::bigint
             FROM pg_replication_slots
             WHERE database = current_database() AND slot_name LIKE 'rd\\_move\\_%'",
        )
        .fetch_one(self.s0.pool())
        .await
        .unwrap()
    }
}

/// A pool on `url` whose sessions run as `role`, as the mover's credentials do.
async fn pool_as(url: &str, role: &'static str) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                sqlx::Executor::execute(conn, AssertSqlSafe(format!("SET ROLE {role}"))).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap()
}

/// Short pauses, so a move runs in seconds.
fn quick() -> MoveSettings {
    MoveSettings {
        poll: Duration::from_millis(50),
        drain_timeout: Duration::from_secs(30),
        online: OnlineSettings {
            sample_interval: Duration::from_millis(100),
            recheck: Duration::from_millis(300),
            verify_chunk_rows: 50,
            ..OnlineSettings::default()
        },
        ..MoveSettings::default()
    }
}

/// Starts an online move of `org` to `s1`, verified as `verify`.
async fn start(moves: &TenantMoves, org: &str, verify: VerifyMode) -> TenantMove {
    let request = MoveRequest {
        mode: MoveModeRequest::Online,
        verify: Some(verify),
        force: false,
    };
    let org = OrgId::new(org);
    moves
        .start_with(&org, &s1(), &request, "test")
        .await
        .unwrap()
}

/// Runs `owner`'s steps of move `id` (claiming it again after a wait or a deferral) until
/// `stop` holds for the move as the catalog has it, checked before each step. The lease stays
/// with `owner`.
async fn drive_until(
    moves: &TenantMoves,
    owner: &str,
    id: MoveId,
    mut stop: impl FnMut(&TenantMove) -> bool,
) -> TenantMove {
    let node = moves.mover(owner);
    let deadline = Instant::now() + WAIT;
    loop {
        let current = moves.get(id).await.unwrap().unwrap();
        if stop(&current) {
            return current;
        }
        assert!(Instant::now() < deadline, "stuck at {current:?}");
        assert!(!current.step.is_finished(), "{current:?}");
        let Some(claimed) = node.claim(Some(id)).await.unwrap() else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        if let Progress::Wait(pause) = node.step(&claimed).await.unwrap() {
            tokio::time::sleep(pause).await;
        }
    }
}

/// Drives move `id` as `owner` until it cuts over and rests (or aborts), and releases it.
async fn finish(moves: &TenantMoves, store: &PgMoveStore, owner: &str, id: MoveId) -> TenantMove {
    let rested = drive_until(moves, owner, id, |m| {
        m.step.is_finished() || m.step >= MoveStep::CleanupPending
    })
    .await;
    store.release(id, owner).await.unwrap();
    rested
}

/// Which record of a step a [`Killing`] store kills its node at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillPoint {
    /// The step's first record: one it makes within the step when it makes one (`fencing`'s
    /// start, `final_sync`'s marker, pass 1's progress in `catching_up`), else its end.
    First,
    /// The record that ends the step, after every write of it.
    Leaving,
}

/// The catalog's move store, killing its node at a record of step `at`: the lease is dropped
/// mid-step (expired in the catalog) after the writes before that record and before the
/// record itself, as a node that dies there leaves the move.
#[derive(Debug)]
struct Killing {
    inner: PgMoveStore,
    catalog: PgPool,
    at: MoveStep,
    point: KillPoint,
    killed: AtomicBool,
}

impl Killing {
    fn new(shards: &Shards, at: MoveStep, point: KillPoint) -> Self {
        Self {
            inner: PgMoveStore::new(&shards.catalog),
            catalog: shards.s0.pool().clone(),
            at,
            point,
            killed: AtomicBool::new(false),
        }
    }

    /// Whether recording `change` from step `from` is where the node dies.
    fn kills_at(&self, from: MoveStep, change: &StepChange) -> bool {
        let leaving = change.step.is_some_and(|step| step != from);
        from == self.at && (self.point == KillPoint::First || leaving)
    }

    fn killed(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }
}

#[async_trait]
impl MoveStore for Killing {
    async fn create(&self, new: &NewMove) -> Result<TenantMove, AppError> {
        self.inner.create(new).await
    }

    async fn get(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        self.inner.get(id).await
    }

    async fn latest(&self, tenant: TenantId) -> Result<Option<TenantMove>, AppError> {
        self.inner.latest(tenant).await
    }

    async fn claim(
        &self,
        id: Option<MoveId>,
        owner: &str,
        lease: Duration,
    ) -> Result<Option<TenantMove>, AppError> {
        self.inner.claim(id, owner, lease).await
    }

    async fn renew(&self, id: MoveId, owner: &str, lease: Duration) -> Result<bool, AppError> {
        self.inner.renew(id, owner, lease).await
    }

    async fn advance(
        &self,
        id: MoveId,
        owner: &str,
        from: MoveStep,
        change: &StepChange,
    ) -> Result<Option<TenantMove>, AppError> {
        if self.kills_at(from, change) && !self.killed.swap(true, Ordering::AcqRel) {
            sqlx::query(
                "UPDATE rustdrive_catalog.tenant_moves
                 SET lease_until = now() - interval '1 second' WHERE id = $1",
            )
            .bind(id.0)
            .execute(&self.catalog)
            .await
            .unwrap();
        }
        self.inner.advance(id, owner, from, change).await
    }

    async fn release(&self, id: MoveId, owner: &str) -> Result<(), AppError> {
        self.inner.release(id, owner).await
    }

    async fn defer(&self, id: MoveId, owner: &str, until: Timestamp) -> Result<(), AppError> {
        self.inner.defer(id, owner, until).await
    }

    async fn request_abort(
        &self,
        id: MoveId,
        reason: &str,
        verification: Option<&Value>,
    ) -> Result<TenantMove, AppError> {
        self.inner.request_abort(id, reason, verification).await
    }

    async fn release_source(&self, id: MoveId, by: &str) -> Result<Option<TenantMove>, AppError> {
        self.inner.release_source(id, by).await
    }

    async fn unfinished(&self) -> Result<Vec<(MoveStep, u64)>, AppError> {
        self.inner.unfinished().await
    }

    async fn running(&self) -> Result<Vec<TenantMove>, AppError> {
        self.inner.running().await
    }

    async fn set_placement(
        &self,
        m: &TenantMove,
        owner: &str,
        shard: &ShardId,
        epoch: PlacementEpoch,
        state: PlacementState,
    ) -> Result<bool, AppError> {
        self.inner
            .set_placement(m, owner, shard, epoch, state)
            .await
    }
}

/// What the tenant's writer saw.
#[derive(Debug, Default)]
struct Ledger {
    /// Folders created.
    written: Vec<String>,
    /// When a write was refused as `tenant_moving`.
    fenced: Vec<Instant>,
}

impl Ledger {
    /// From the first refusal to the last: the write outage the tenant saw.
    fn fence_window(&self) -> Duration {
        match (self.fenced.first(), self.fenced.last()) {
            (Some(first), Some(last)) => *last - *first,
            _ => Duration::ZERO,
        }
    }
}

/// Creates a folder every 20 ms until `stop`, recording each outcome.
async fn write_until(
    services: Services,
    ctx: RequestContext,
    parent: NodeId,
    stop: Arc<AtomicBool>,
    ledger: Arc<Mutex<Ledger>>,
) {
    let mut n = 0;
    while !stop.load(Ordering::Acquire) {
        n += 1;
        let name = format!("during {n}");
        let cmd = CreateFolder {
            parent,
            name: name.clone(),
        };
        let result = create_folder(&services, &ctx, cmd).await;
        {
            let mut ledger = ledger.lock().unwrap();
            match result {
                Ok(_) => ledger.written.push(name),
                Err(err) if err.is(ErrorCode::TenantMoving) => ledger.fenced.push(Instant::now()),
                // After cut-over the source refuses the tenant: the writer is done.
                Err(_) => return,
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Chains the source's audited events every 100 ms until `stop`, as its worker would.
async fn audit_until(db: Database, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Acquire) {
        chain(&db).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A tenant on `s0` writing through the tenant gate while it moves, as routed requests do (an
/// ungated writer would go on committing under the fence, after the final marker), and the
/// source's audit writer chaining its events.
struct Writing {
    admin: RequestContext,
    parent: NodeId,
    stop: Arc<AtomicBool>,
    ledger: Arc<Mutex<Ledger>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Writing {
    async fn start(shards: &Shards, org: &str) -> Self {
        let admin = shards.tenant(org).await;
        let source = services(&shards.s0);
        let parent = root(&source, &admin).await;
        for n in 0..20 {
            folder(&source, &admin, parent, &format!("before {n}")).await;
        }
        chain(&shards.s0).await;
        let stop = Arc::new(AtomicBool::new(false));
        let ledger = Arc::new(Mutex::new(Ledger::default()));
        let writer = tokio::spawn(write_until(
            tenant_services(&shards.s0, admin.tenant, PlacementEpoch::FIRST),
            admin.clone(),
            parent,
            stop.clone(),
            ledger.clone(),
        ));
        let auditor = tokio::spawn(audit_until(shards.s0.clone(), stop.clone()));
        Self {
            admin,
            parent,
            stop,
            ledger,
            tasks: vec![writer, auditor],
        }
    }

    fn tenant(&self) -> TenantId {
        self.admin.tenant
    }

    /// Times the tenant's writes were refused so far.
    fn refusals(&self) -> Vec<Instant> {
        self.ledger.lock().unwrap().fenced.clone()
    }

    fn writes(&self) -> usize {
        self.ledger.lock().unwrap().written.len()
    }

    /// Stops the writer and the auditor; what the writer saw.
    async fn stop(mut self) -> Ledger {
        self.stop.store(true, Ordering::Release);
        for task in std::mem::take(&mut self.tasks) {
            task.await.unwrap();
        }
        std::mem::take(&mut *self.ledger.lock().unwrap())
    }
}

/// A test that failed before [`Writing::stop`] does not leave the writer running against a
/// database it drops.
impl Drop for Writing {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Every write that succeeded is on the destination, which holds the tenant at epoch 2, and
/// neither server keeps a replication object of the move.
async fn assert_moved(shards: &Shards, tenant: TenantId, ledger: &Ledger, context: &str) {
    assert_eq!(
        shards.placement(tenant).await,
        ("s1".into(), 2, "active".into()),
        "{context}"
    );
    assert_eq!(shards.residency(&s1(), tenant).await, "active", "{context}");
    assert_eq!(
        shards.residency(&s0(), tenant).await,
        "departed",
        "{context}"
    );
    assert!(!ledger.written.is_empty(), "{context}: the tenant wrote");
    let found = shards.nodes(&s1(), tenant, Some(&ledger.written)).await;
    assert_eq!(
        found,
        ledger.written.len(),
        "{context}: every write on the destination"
    );
    assert_eq!(move_objects(shards.pool(&s0())).await, 0, "{context}");
    assert_eq!(move_objects(shards.pool(&s1())).await, 0, "{context}");
}

/// The tenant's rows of each of `tables` on `shard`, as JSON.
async fn table_rows(
    shards: &Shards,
    shard: &ShardId,
    tenant: TenantId,
    tables: &[&str],
) -> BTreeMap<String, Value> {
    let mut rows = BTreeMap::new();
    for table in tables {
        let sql = format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]')
             FROM {table} t WHERE tenant_id = $1"
        );
        let found: Value = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .fetch_one(shards.pool(shard))
            .await
            .unwrap();
        rows.insert((*table).to_owned(), found);
    }
    rows
}

/// The move's verification compared the checksum of each of `tables`, none of them empty.
async fn assert_checksummed(shards: &Shards, tenant: TenantId, tables: &[&str]) {
    let verified = shards.store().latest(tenant).await.unwrap().unwrap();
    let report = verified.verification.unwrap();
    let compared = report["tables"].as_array().unwrap();
    for table in tables {
        let entry = compared.iter().find(|t| t["table"] == *table);
        let entry = entry.unwrap_or_else(|| panic!("{table} is not verified: {report}"));
        assert_eq!(entry["matches"], true, "{entry}");
        assert!(entry["digest"].is_string(), "{entry}");
        assert_ne!(entry["rows"], 0, "{entry}");
    }
}

/// Replication objects named after a move in the database of `pool`.
async fn move_objects(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM pg_publication WHERE pubname LIKE 'rd\\_move\\_%')
              + (SELECT count(*) FROM pg_subscription
                 WHERE subname LIKE 'rd\\_move\\_%'
                   AND subdbid = (SELECT oid FROM pg_database
                                  WHERE datname = current_database()))
              + (SELECT count(*) FROM pg_replication_slots
                 WHERE database = current_database()
                   AND (slot_name LIKE 'rd\\_move\\_%' OR slot_name LIKE 'pg\\_%\\_sync\\_%'))",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The tenant's event numbers on `pool`, with whether each was moved in.
async fn events(pool: &PgPool, tenant: TenantId) -> Vec<(i64, bool, String)> {
    sqlx::query_as("SELECT seq, moved_in, kind FROM events WHERE tenant_id = $1 ORDER BY seq")
        .bind(tenant.as_uuid())
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_of_a_writing_tenant_keeps_every_write_with_a_short_fence() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(cli_move(&pair, &shards), shards.scrub())).await;
}

async fn cli_move(pair: &Pair, shards: &Shards) {
    let writing = Writing::start(shards, "org-a").await;
    let (a, admin, parent) = (writing.tenant(), writing.admin.clone(), writing.parent);
    let extra = [
        (
            "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICATION_URL",
            pair.replication_url(shards.database(&s0())),
        ),
        (
            "RUSTDRIVE_MOVE__ONLINE__ALLOW_INSECURE_TRANSPORT",
            "true".to_owned(),
        ),
    ];
    let args = [
        "tenant", "move", "--org", "org-a", "--to", "s1", "--mode", "online",
    ];
    // The CLI runs the move in its own process; this one keeps writing meanwhile.
    let out = tokio::task::block_in_place(|| shards.cli(&args, &extra));
    let ledger = writing.stop().await;
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("mode: online"), "{shown}");
    assert!(shown.contains("step: cleanup_pending"), "{shown}");
    assert_moved(shards, a, &ledger, "cli").await;
    assert!(
        ledger.fence_window() < Duration::from_secs(2),
        "writes refused for {:?}",
        ledger.fence_window()
    );
    assert_events_continue(shards, &admin, parent).await;
}

/// Events keep their numbers and arrive moved in, the next ones follow them on the
/// destination, and the departed source refuses the tenant's gated writes.
async fn assert_events_continue(shards: &Shards, admin: &RequestContext, parent: NodeId) {
    let a = admin.tenant;
    let copied = events(shards.pool(&s0()), a).await;
    let moved = events(shards.pool(&s1()), a).await;
    let last = copied.last().unwrap().0;
    let replicated: Vec<_> = moved.iter().filter(|e| e.0 <= last).collect();
    assert_eq!(replicated.len(), copied.len());
    assert!(
        replicated.iter().all(|e| e.1),
        "replicated events are moved in"
    );
    assert!(moved.iter().any(|e| e.0 > last && e.2 == "tenant.moved"));
    let destination = tenant_services(&shards.s1, a, PlacementEpoch(2));
    folder(&destination, admin, parent, "after the move").await;
    let after = events(shards.pool(&s1()), a).await;
    assert!(after.last().unwrap().0 > moved.last().unwrap().0);
    let cmd = CreateFolder {
        parent,
        name: "on the departed source".into(),
    };
    let writer = tenant_services(&shards.s0, a, PlacementEpoch::FIRST);
    let refused = create_folder(&writer, admin, cmd).await.unwrap_err();
    assert!(refused.is(ErrorCode::TenantNotHere), "{refused:?}");
}

/// Steps move `id` for `period`, checking it stays at `step` and unfenced.
async fn hold(moves: &TenantMoves, id: MoveId, step: MoveStep, period: Duration) {
    let until = Instant::now() + period;
    drive_until(moves, "node", id, |m| {
        assert_eq!((m.step, m.fenced_at), (step, None), "{m:?}");
        Instant::now() >= until
    })
    .await;
}

/// The tenant is still served by the source and none of its writes was refused; it wrote
/// more than `before`.
async fn assert_writes_go_on(shards: &Shards, writing: &Writing, before: usize) {
    assert_eq!(shards.residency(&s0(), writing.tenant()).await, "active");
    assert!(writing.refusals().is_empty(), "no write refused");
    assert!(writing.writes() > before, "the tenant kept writing");
}

/// The move cut over after `attempts` fence attempts.
fn assert_cut_over(rested: &TenantMove, attempts: u32) {
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");
    assert_eq!(rested.fence_attempts, attempts, "{rested:?}");
}

/// Task 3.2: a subscriber that falls behind (its apply waiting on a lock of the destination)
/// keeps the move in `catching_up` with the tenant writing and never fences; once it catches
/// up, the move fences and finishes.
#[tokio::test(flavor = "multi_thread")]
async fn a_lag_above_the_threshold_never_fences() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(lag_scenario(&pair, &shards), shards.scrub())).await;
}

async fn lag_scenario(pair: &Pair, shards: &Shards) {
    const MAX_LAG: u64 = 1 << 20;
    let writing = Writing::start(shards, "org-a").await;
    let mut settings = quick();
    settings.online.fence_max_lag_bytes = MAX_LAG;
    let store = shards.store();
    let moves = shards.node(pair, store.clone(), settings).await;
    let started = start(&moves, "org-a", VerifyMode::Full).await;
    drive_until(&moves, "node", started.id, |m| {
        m.step == MoveStep::CatchingUp
    })
    .await;

    let stalled = stall(shards).await;
    assert!(shards.slot_lag().await > i64::try_from(MAX_LAG).unwrap());
    let before = writing.writes();
    hold(
        &moves,
        started.id,
        MoveStep::CatchingUp,
        Duration::from_secs(4),
    )
    .await;
    assert_writes_go_on(shards, &writing, before).await;

    resume(stalled).await;
    let rested = finish(&moves, &store, "node", started.id).await;
    let ledger = writing.stop().await;
    assert_cut_over(&rested, 1);
    assert_moved(shards, started.tenant, &ledger, "lag").await;
}

/// Stalls the destination's apply: a transaction locks `nodes`, which the writer keeps
/// inserting into, until the apply waits on it; then the source commits 2 MiB of WAL the
/// subscription cannot confirm (a commit, so the source's WAL position passes it). The lock
/// is held until [`resume`].
async fn stall(shards: &Shards) -> PgConnection {
    let mut conn = PgConnection::connect(&shards.urls[1]).await.unwrap();
    sqlx::raw_sql("BEGIN; LOCK TABLE nodes IN ACCESS EXCLUSIVE MODE")
        .execute(&mut conn)
        .await
        .unwrap();
    let deadline = Instant::now() + WAIT;
    while !apply_waits(shards).await {
        assert!(Instant::now() < deadline, "the apply never waited");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    exec(
        &shards.urls[0],
        "SELECT pg_logical_emit_message(true, 'rustdrive.test', repeat('x', 2097152))",
    )
    .await;
    conn
}

async fn resume(mut stalled: PgConnection) {
    sqlx::raw_sql("COMMIT").execute(&mut stalled).await.unwrap();
}

/// The destination's apply worker waits for a lock.
async fn apply_waits(shards: &Shards) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a USING (pid)
                        WHERE NOT l.granted AND a.backend_type LIKE 'logical replication%')",
    )
    .fetch_one(shards.s1.pool())
    .await
    .unwrap()
}

/// Task 3.2: a job of the tenant still running keeps the move in `quiescing`, its claims
/// paused, while the tenant's writes go on; the fence comes once the job is done.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_job_delays_the_fence_without_failing_writes() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(long_job_scenario(&pair, &shards), shards.scrub())).await;
}

async fn long_job_scenario(pair: &Pair, shards: &Shards) {
    let writing = Writing::start(shards, "org-a").await;
    let a = writing.tenant();
    // A worker runs a job of the tenant (an IPFS pin, say) for as long as the test wants.
    shards
        .gated(
            a,
            "INSERT INTO jobs (tenant_id, id, kind, state, attempts, max_attempts, locked_by,
                               locked_until)
             VALUES ($1, gen_random_uuid(), 'test.long', 'running', 1, 3, 'worker-x',
                     now() + interval '1 hour')",
        )
        .await;
    let store = shards.store();
    let moves = shards.node(pair, store.clone(), quick()).await;
    let started = start(&moves, "org-a", VerifyMode::Full).await;
    drive_until(&moves, "node", started.id, |m| {
        m.step == MoveStep::Quiescing
    })
    .await;

    let before = writing.writes();
    hold(
        &moves,
        started.id,
        MoveStep::Quiescing,
        Duration::from_secs(3),
    )
    .await;
    assert!(shards.claims_paused(a).await, "claims paused");
    assert_writes_go_on(shards, &writing, before).await;

    shards
        .gated(
            a,
            "UPDATE jobs SET state = 'succeeded', locked_by = NULL, locked_until = NULL
             WHERE tenant_id = $1 AND kind = 'test.long'",
        )
        .await;
    let done = Instant::now();
    let rested = finish(&moves, &store, "node", started.id).await;
    let ledger = writing.stop().await;
    assert_cut_over(&rested, 1);
    let early = ledger.fenced.iter().filter(|at| **at < done).count();
    assert_eq!(early, 0, "writes refused before the job finished");
    assert_moved(shards, a, &ledger, "long job").await;
}

/// Task 3.2: a fence lock not granted (a transaction of the tenant holds the gate) leaves
/// the tenant unfenced and the move back in `catching_up`; the next attempt fences.
#[tokio::test(flavor = "multi_thread")]
async fn a_fence_lock_timeout_retries_without_fencing() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(
        lock_timeout_scenario(&pair, &shards),
        shards.scrub(),
    ))
    .await;
}

async fn lock_timeout_scenario(pair: &Pair, shards: &Shards) {
    let writing = Writing::start(shards, "org-a").await;
    let a = writing.tenant();
    let mut settings = quick();
    settings.online.fence_lock_timeout = Duration::from_millis(200);
    settings.online.fence_lock_attempts = 2;
    let store = shards.store();
    let moves = shards.node(pair, store.clone(), settings).await;
    let started = start(&moves, "org-a", VerifyMode::Full).await;
    drive_until(&moves, "node", started.id, |m| m.step == MoveStep::Fencing).await;

    fence_not_granted(shards, &moves, started.id, &writing).await;

    let rested = finish(&moves, &store, "node", started.id).await;
    let ledger = writing.stop().await;
    assert_cut_over(&rested, 2);
    assert_moved(shards, a, &ledger, "lock timeout").await;
}

/// A fence attempt of move `id` while a transaction of the tenant holds the gate lock shared
/// (released afterwards): not granted, the tenant unfenced, the move back in `catching_up`.
async fn fence_not_granted(shards: &Shards, moves: &TenantMoves, id: MoveId, writing: &Writing) {
    let a = writing.tenant();
    let mut in_flight = shards.s0.pool().begin().await.unwrap();
    sqlx::query("SELECT rustdrive_enter_tenant($1, 1)")
        .bind(a.as_uuid())
        .execute(&mut *in_flight)
        .await
        .unwrap();
    let started = step_once(moves, id).await;
    assert_eq!(
        started.step,
        MoveStep::Fencing,
        "the attempt's start: {started:?}"
    );
    let back = step_once(moves, id).await;
    assert_eq!(back.step, MoveStep::CatchingUp, "{back:?}");
    assert_eq!((back.fenced_at, back.fence_attempts), (None, 1), "{back:?}");
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "active".into()));
    assert!(!shards.claims_paused(a).await, "claims resumed");
    assert_writes_go_on(shards, writing, 0).await;
    in_flight.commit().await.unwrap();
}

/// Runs one step of move `id` as `node`; the move as recorded.
async fn step_once(moves: &TenantMoves, id: MoveId) -> TenantMove {
    let node = moves.mover("node");
    let claimed = node.claim(Some(id)).await.unwrap().unwrap();
    match node.step(&claimed).await.unwrap() {
        Progress::Continue(recorded) => recorded,
        other => panic!("the step was not recorded: {other:?}"),
    }
}

/// A fence that outlasts `move.online.max_fence_seconds` in every attempt unfences (the
/// tenant writes again in between) and the last attempt aborts: the source active at its
/// epoch, nothing of the tenant on the destination, no replication object left. The budget
/// (1 ms) is spent before `draining` checks it, so no call under the fence runs (a call
/// cancelled mid-copy is `tenant_copy.rs`'s).
#[tokio::test(flavor = "multi_thread")]
async fn a_fence_over_the_budget_unfences_then_the_last_attempt_aborts() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(
        over_budget_scenario(&pair, &shards),
        shards.scrub(),
    ))
    .await;
}

async fn over_budget_scenario(pair: &Pair, shards: &Shards) {
    let writing = Writing::start(shards, "org-a").await;
    let (admin, parent) = (writing.admin.clone(), writing.parent);
    let mut settings = quick();
    settings.online.max_fence = Duration::from_millis(1);
    let store = shards.store();
    let moves = shards.node(pair, store.clone(), settings).await;
    let started = start(&moves, "org-a", VerifyMode::Incremental).await;
    let rested = finish(&moves, &store, "node", started.id).await;
    let ledger = writing.stop().await;
    assert_eq!(rested.step, MoveStep::Aborted, "{rested:?}");
    let error = rested.error.clone().unwrap_or_default();
    assert!(error.ends_with("in 3 attempts"), "{error}");
    assert_eq!(rested.fence_attempts, 3);
    assert_back_on_source(shards, admin.tenant, &ledger).await;
    // The source takes the tenant's writes again.
    let source = tenant_services(&shards.s0, admin.tenant, PlacementEpoch::FIRST);
    folder(&source, &admin, parent, "after the abort").await;
}

/// The tenant is `active` on its source at its first epoch with every write that succeeded,
/// and neither database holds anything of the move.
async fn assert_back_on_source(shards: &Shards, tenant: TenantId, ledger: &Ledger) {
    assert_eq!(
        shards.placement(tenant).await,
        ("s0".into(), 1, "active".into())
    );
    assert_eq!(shards.residency(&s0(), tenant).await, "active");
    assert_eq!(shards.nodes(&s1(), tenant, None).await, 0, "purged");
    let kept = shards.nodes(&s0(), tenant, Some(&ledger.written)).await;
    assert_eq!(kept, ledger.written.len(), "every write kept");
    assert_eq!(move_objects(shards.pool(&s0())).await, 0);
    assert_eq!(move_objects(shards.pool(&s1())).await, 0);
}

/// Task 3.1: a mover killed in each online step (its lease dropped at the step's first record
/// and, in another run, at the record that ends it, after all of its writes) is resumed by
/// another node, which repeats the step and finishes the move of a writing tenant. Killed
/// fenced (ending `fencing` through `verifying`) with the next node coming only after
/// `move.online.max_fence_seconds`, the time already spent fenced counts: the next node
/// unfences, and a second fence cuts over.
#[tokio::test(flavor = "multi_thread")]
async fn a_mover_killed_in_each_online_step_is_resumed_by_another_node() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(killed_in_each_step(&pair, &shards), shards.scrub())).await;
}

async fn killed_in_each_step(pair: &Pair, shards: &Shards) {
    let points = ONLINE_STEPS
        .into_iter()
        .flat_map(|step| [(step, KillPoint::First), (step, KillPoint::Leaving)]);
    for (n, (killed_in, point)) in points.enumerate() {
        killed_at(pair, shards, &format!("org-{n}"), killed_in, point).await;
    }
}

/// Moves `org`'s writing tenant with node A killed at `point` of step `killed_in`, then node B.
async fn killed_at(pair: &Pair, shards: &Shards, org: &str, killed_in: MoveStep, point: KillPoint) {
    let store = shards.store();
    let writing = Writing::start(shards, org).await;
    let killing = Arc::new(Killing::new(shards, killed_in, point));
    let a = shards.node(pair, killing.clone(), quick()).await;
    let started = start(&a, org, VerifyMode::Incremental).await;
    drive_until(&a, "node-a", started.id, |_| killing.killed()).await;
    // Node A is gone, with its connections; its lease expired. Node B takes the move over, at
    // once or once a fence A left has outlasted its budget, and repeats the step.
    drop(a);
    let fenced = point == KillPoint::Leaving
        && (MoveStep::Fencing..=MoveStep::Verifying).contains(&killed_in);
    if fenced {
        assert_eq!(shards.residency(&s0(), started.tenant).await, "fenced");
        tokio::time::sleep(quick().online.max_fence + Duration::from_millis(500)).await;
    }
    let b = shards.node(pair, store.clone(), quick()).await;
    let rested = finish(&b, &store, "node-b", started.id).await;
    let ledger = writing.stop().await;
    let context = format!("killed in {killed_in} at {point:?}");
    assert_resumed(&rested, fenced, &context);
    assert_moved(shards, started.tenant, &ledger, &context).await;
    // Pass 3 reads the snapshot exported at cut-over; one node A exported and recorded went
    // with it (A killed at cut-over's first record had not recorded it: B exports its own).
    let snapshot_lost = killed_in == MoveStep::PostVerifying
        || (killed_in, point) == (MoveStep::CuttingOver, KillPoint::Leaving);
    let expected = if snapshot_lost {
        "incomplete"
    } else {
        "matched"
    };
    let pass3 = &rested.verification.as_ref().unwrap()["post_verify"]["result"];
    assert_eq!(pass3, expected, "{context}");
}

/// The resumed move cut over without an error; killed `fenced`, B unfenced (the budget spent)
/// and fenced again.
fn assert_resumed(rested: &TenantMove, fenced: bool, context: &str) {
    assert_eq!(
        rested.step,
        MoveStep::CleanupPending,
        "{context}: {rested:?}"
    );
    assert_eq!(rested.error, None, "{context}");
    if fenced {
        assert_eq!(rested.fence_attempts, 2, "{context}");
    }
}
