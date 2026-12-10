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
//! the publisher, `s1` on the subscriber, and `rustdrive admin tenant move --mode online` of a
//! tenant that keeps writing through the tenant gate, as a routed request does (an ungated
//! writer ignores the fence and commits after the final marker). Every write that succeeded is
//! on `s1`, the events keep their numbers (`moved_in`) and the next one follows them (cursor
//! continuity), the writes were refused as `tenant_moving` for under 2 s, the departed source
//! refuses the writer, and neither server keeps a replication object of the move. It needs the
//! logical-replication adapter (`PgTenantReplicator`, W2-LOGICAL) wired into
//! `wiring::moves::replicator`; `.github/workflows/online-move.yml` runs it.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::BTreeSet;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    MoveId, MoveMode, MoveStep, MoveStore as _, NewMove, StepChange, VerifyMode,
};
use rustdrive_application::usecases::drives::list_drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::shard::{PlacementEpoch, Shard, ShardId};
use rustdrive_domain::{NodeId, OrgId, Role, Scope, SubjectId, TenantId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::PgPool;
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

/// The logical pair of `scripts/pg_logical_pair.sh`.
struct Pair {
    publisher_url: String,
    subscriber_url: String,
    /// The publisher as the subscriber server reaches it, `key=value` without `dbname`.
    conninfo: String,
}

impl Pair {
    fn from_env() -> Option<Self> {
        let pair = Self {
            publisher_url: var("RUSTDRIVE_LOGICAL_PUBLISHER_URL")?,
            subscriber_url: var("RUSTDRIVE_LOGICAL_SUBSCRIBER_URL")?,
            conninfo: var("RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO")?,
        };
        Some(pair)
    }

    /// `database` on the publisher, as a URL the subscriber server can reach.
    fn replication_url(&self, database: &str) -> String {
        let field = |key: &str| {
            self.conninfo
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or_default()
                .to_owned()
        };
        let password = field("password");
        let credentials = if password.is_empty() {
            field("user")
        } else {
            format!("{}:{password}", field("user"))
        };
        format!(
            "postgres://{credentials}@{}:{}/{database}?sslmode=disable",
            field("host"),
            field("port")
        )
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

/// Replication objects named after a move, on the server of `pool`.
async fn move_objects(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM pg_publication WHERE pubname LIKE 'rd\\_move\\_%')
              + (SELECT count(*) FROM pg_subscription WHERE subname LIKE 'rd\\_move\\_%')
              + (SELECT count(*) FROM pg_replication_slots
                 WHERE slot_name LIKE 'rd\\_move\\_%' OR slot_name LIKE 'pg\\_%\\_sync\\_%')",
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
        eprintln!("skipping: the RUSTDRIVE_LOGICAL_* variables are unset");
        return;
    };
    let shards = Shards::new(&pair.publisher_url, &pair.subscriber_url).await;
    let admin = shards.tenant("org-a").await;
    let a = admin.tenant;
    let source = services(&shards.s0);
    let parent = root(&source, &admin).await;
    for n in 0..20 {
        folder(&source, &admin, parent, &format!("before {n}")).await;
    }
    chain(&shards.s0).await;

    let stop = Arc::new(AtomicBool::new(false));
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    // Through the tenant gate, as a routed request writes: an ungated writer would go on
    // committing under the fence, after the final marker.
    let writer = tokio::spawn(write_until(
        tenant_services(&shards.s0, a, PlacementEpoch::FIRST),
        admin.clone(),
        parent,
        stop.clone(),
        ledger.clone(),
    ));
    let auditor = tokio::spawn(audit_until(shards.s0.clone(), stop.clone()));

    let (_, s0_name) = shards.urls[0].rsplit_once('/').unwrap();
    let extra = [
        (
            "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICATION_URL",
            pair.replication_url(s0_name),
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
    stop.store(true, Ordering::Release);
    writer.await.unwrap();
    auditor.await.unwrap();
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("mode: online"), "{shown}");
    assert!(shown.contains("step: cleanup_pending"), "{shown}");
    assert_eq!(shards.placement(a).await, ("s1".into(), 2, "active".into()));

    // Every write that succeeded is on the destination.
    let ledger = std::mem::take(&mut *ledger.lock().unwrap());
    assert!(
        !ledger.written.is_empty(),
        "the tenant wrote during the move"
    );
    let found: i64 =
        sqlx::query_scalar("SELECT count(*) FROM nodes WHERE tenant_id = $1 AND name = ANY($2)")
            .bind(a.as_uuid())
            .bind(&ledger.written)
            .fetch_one(shards.pool(&s1()))
            .await
            .unwrap();
    assert_eq!(usize::try_from(found).unwrap(), ledger.written.len());
    assert!(
        ledger.fence_window() < Duration::from_secs(2),
        "writes refused for {:?}",
        ledger.fence_window()
    );

    // Events keep their numbers, arrive moved in, and the next ones follow them.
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
    folder(&destination, &admin, parent, "after the move").await;
    let after = events(shards.pool(&s1()), a).await;
    assert!(after.last().unwrap().0 > moved.last().unwrap().0);
    // The writer's path is gated: the departed source refuses it.
    let cmd = CreateFolder {
        parent,
        name: "on the departed source".into(),
    };
    let writer = tenant_services(&shards.s0, a, PlacementEpoch::FIRST);
    let refused = create_folder(&writer, &admin, cmd).await.unwrap_err();
    assert!(refused.is(ErrorCode::TenantNotHere), "{refused:?}");

    // Neither server keeps a publication, subscription or slot of the move.
    assert_eq!(move_objects(shards.pool(&s0())).await, 0);
    assert_eq!(move_objects(shards.pool(&s1())).await, 0);
}
