//! The worker's move singletons (phase 8, decisions T11, T16 and T18; tasks 6.1 and 6.7):
//! `tenants.mover` on the catalog's lock and `tenants.departed_purge` on each shard's, copying
//! with `PgTenantMover` between two databases on the test server (the catalog in `s0`'s).
//!
//! - A mover that dies in any step (the step's writes done, its completion not recorded, the
//!   move's lease and the singleton's lock left behind) is resumed by the next holder of the
//!   `tenants.mover` lock once the lease expires: the step repeats and the move cuts over.
//! - Two `serve --role worker` processes serving both shards: one holds `tenants.mover` for the
//!   installation and drives a recorded move to its cut-over; each shard has one
//!   `tenants.departed_purge` holder, which deletes a departed tenant's rows once the retention
//!   is over; a move left in `draining` by a killed holder is resumed by the other worker.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser) and `psql`; skipped when unset. No blob
//! store is needed: a move and a purge never touch one (the workers get an unreachable one).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeBlobStore, FakeHooks, FakeKms, FakeSingletonLock};
use rustdrive_application::jobs::{SingletonRunner, SingletonTask};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_mover::TenantMover;
use rustdrive_application::ports::tenant_moves::{MoveId, MoveStep, TenantMove};
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveSettings, Mover, MoverTask, Progress, TenantMoves, UnwiredReplicator,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{ErrorCode, Services, Settings};
use rustdrive_domain::shard::{Shard, ShardId};
use rustdrive_domain::{OrgId, Role, SubjectId, TenantId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::{MoverShard, PgTenantMover};
use rustdrive_postgres::{
    Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgSingletonLock, PgUnitOfWork,
};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use support::node::{TestDatabase, free_port};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

/// The first key of every singleton advisory lock (`rustdrive_postgres::singleton`).
const SINGLETON_NAMESPACE: i64 = 0x5244_0001;

/// Every step a mover can die in before the move rests at `cleanup_pending`.
const STEPS: [MoveStep; 7] = [
    MoveStep::Planned,
    MoveStep::Preparing,
    MoveStep::Fencing,
    MoveStep::Draining,
    MoveStep::Copying,
    MoveStep::Verifying,
    MoveStep::CuttingOver,
];

fn s0() -> ShardId {
    ShardId::single()
}

fn s1() -> ShardId {
    ShardId::parse("s1").unwrap()
}

/// The installation the test shards claim.
const INSTALLATION: uuid::Uuid = uuid::Uuid::from_u128(0x9_0001);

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
        for (id, db) in [(s0(), &first), (s1(), &second)] {
            directory
                .register_shard(&Shard::open(id.clone()))
                .await
                .unwrap();
            // As `rustdrive admin shard add` does: a worker refuses a shard database that does
            // not claim its shard ID (T13).
            sqlx::query("SELECT rustdrive_claim_shard_identity($1, $2)")
                .bind(id.as_str())
                .bind(INSTALLATION)
                .execute(db.pool())
                .await
                .unwrap();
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

    fn pool(&self, shard: &ShardId) -> &PgPool {
        if *shard == s0() {
            self.s0.pool()
        } else {
            self.s1.pool()
        }
    }

    /// The copy of the binary, over both shards (the superuser stands in for both roles).
    fn mover(&self) -> Arc<PgTenantMover> {
        let shard = |db: &Database| MoverShard {
            api: db.pool().clone(),
            audit: db.pool().clone(),
        };
        let shards = BTreeMap::from([(s0(), shard(&self.s0)), (s1(), shard(&self.s1))]);
        Arc::new(PgTenantMover::new(shards, Duration::from_hours(1)))
    }

    /// The move use cases, copying with `mover`.
    fn moves(&self, mover: Arc<dyn TenantMover>, settings: MoveSettings) -> TenantMoves {
        let ids = Arc::new(UuidV7Ids);
        let deps = MoveDeps {
            directory: Arc::new(PgTenantDirectory::new(&self.catalog, ids.clone())),
            store: Arc::new(PgMoveStore::new(&self.catalog)),
            // The default backend (`postgres`): no relay, the outbox moves with the tenant.
            control: Arc::new(
                PgShardMoveControl::new([(s0(), self.s0.clone()), (s1(), self.s1.clone())])
                    .without_outbox_relay(),
            ),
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

    /// Provisions `org` on `s0` through the use cases and records its placement; then chains
    /// its audited events, as a worker would, so a move can drain. Its relationship outbox
    /// stays pending: without a graph nothing delivers it.
    async fn tenant(&self, org: &str) -> TenantId {
        let services = services(&self.s0);
        let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));
        let caller = Caller {
            org: OrgId::new(org),
            subject: SubjectId::new("root"),
            roles: BTreeSet::from([Role::Admin]),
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
        settle(&self.s0).await;
        tenant
    }

    async fn residency(&self, shard: &ShardId, tenant: TenantId) -> Option<String> {
        sqlx::query_scalar("SELECT state FROM tenant_residency WHERE tenant_id = $1")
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

    /// The step and lease owner of move `id`.
    async fn move_row(&self, id: MoveId) -> (String, Option<String>) {
        sqlx::query_as("SELECT step, lease_owner FROM rustdrive_catalog.tenant_moves WHERE id = $1")
            .bind(id.0)
            .fetch_one(self.s0.pool())
            .await
            .unwrap()
    }

    /// Puts move `id` back at `step`, as a node that did a step's writes and died before its
    /// completion was recorded leaves it. Its lease stays with that node.
    async fn rewind(&self, id: MoveId, step: MoveStep) {
        sqlx::query(
            "UPDATE rustdrive_catalog.tenant_moves SET step = $2, run_after = NULL
             WHERE id = $1",
        )
        .bind(id.0)
        .bind(step.as_str())
        .execute(self.s0.pool())
        .await
        .unwrap();
    }

    /// The tenant's rows in every table `mover` copies, on `shard`.
    async fn rows(&self, mover: &dyn TenantMover, shard: &ShardId, tenant: TenantId) -> u64 {
        let mut rows = 0;
        for table in mover.tables() {
            rows += mover.checksum(shard, tenant, &table).await.unwrap().rows;
        }
        rows
    }

    /// How many sessions of the database of `shard` hold the singleton lock `name`.
    async fn holders(&self, shard: &ShardId, name: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks
             WHERE locktype = 'advisory' AND granted AND objsubid = 2
               AND classid::bigint = $1 AND objid::bigint = $2
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .bind(SINGLETON_NAMESPACE)
        .bind(lock_key(name))
        .fetch_one(self.pool(shard))
        .await
        .unwrap()
    }
}

/// The second key of the lock named `name`, as `PgSingletonLock` derives it.
fn lock_key(name: &str) -> i64 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    i64::from(hash & 0x7fff_ffff)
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

/// Chains every pending audited event of `db`. A running worker chains the same events, so
/// a lost race (a conflict) only means it got there first: try again.
async fn settle(db: &Database) {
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
    for _ in 0..50 {
        match writer.tick().await {
            Ok(tick) if tick.appended == 0 => return,
            Ok(_) => {}
            Err(err) if err.code() == ErrorCode::Conflict => {}
            Err(err) => panic!("chaining the audit log failed: {err:?}"),
        }
    }
    panic!("the audit log did not settle");
}

/// `tenant`'s pending relationship writes on `shard`, in commit order.
async fn backlog(shards: &TwoShards, shard: &ShardId, tenant: TenantId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload::text FROM relationship_outbox
         WHERE tenant_id = $1 AND state = 'pending' ORDER BY id",
    )
    .bind(tenant.as_uuid())
    .fetch_all(shards.pool(shard))
    .await
    .unwrap()
}

/// A lock pool of its own on `url`, as each worker node has on the catalog.
fn lock_pool(url: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .connect_lazy(url)
        .unwrap()
}

/// Runs `node`'s steps of the claimed `m` until the move is at `target`.
async fn step_until(node: &Mover, mut m: TenantMove, target: MoveStep) -> TenantMove {
    while m.step < target {
        match node.step(&m).await.unwrap() {
            Progress::Continue(next) => m = next,
            other => panic!("stopped at {} with {other:?}", m.step),
        }
    }
    m
}

/// Steps `singleton` until move `id` rests at `cleanup_pending`, for up to `within`.
async fn resume(shards: &TwoShards, singleton: &mut SingletonRunner, id: MoveId, within: Duration) {
    let start = Instant::now();
    loop {
        singleton.step().await.unwrap();
        if shards.move_row(id).await.0 == MoveStep::CleanupPending.as_str() {
            return;
        }
        assert!(
            start.elapsed() < within,
            "move {id} not resumed in {within:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mover_killed_in_any_step_is_resumed_by_the_next_holder_of_the_singleton() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let copier = shards.mover();
    let settings = MoveSettings {
        lease: Duration::from_secs(2),
        poll: Duration::from_millis(50),
        ..MoveSettings::default()
    };
    let moves = shards.moves(copier.clone(), settings);
    for (n, killed_in) in STEPS.into_iter().enumerate() {
        let org = format!("org-{n}");
        let tenant = shards.tenant(&org).await;
        let source_rows = shards.rows(copier.as_ref(), &s0(), tenant).await;
        let started = moves
            .start(&OrgId::new(&org), &s1(), false, "test")
            .await
            .unwrap();

        // Node A leads `tenants.mover` and leases the move, runs up to `killed_in`, does that
        // step's writes and dies before the completion is recorded: its lock session ends,
        // its lease stays until it expires.
        let a_lock = PgSingletonLock::with_pool(lock_pool(&shards.urls[0]));
        let a_guard = a_lock.try_acquire(MoverTask::NAME).await.unwrap().unwrap();
        let a = moves.mover("node-a");
        let claimed = a.claim(Some(started.id)).await.unwrap().unwrap();
        let at = step_until(&a, claimed, killed_in).await;
        a.step(&at).await.unwrap();
        shards.rewind(started.id, killed_in).await;
        drop(a_guard);

        // Node B takes the lock at once and the move after A's lease: the step repeats.
        let b_lock: Arc<dyn SingletonLock> =
            Arc::new(PgSingletonLock::with_pool(lock_pool(&shards.urls[0])));
        let task: Arc<dyn SingletonTask> = Arc::new(MoverTask::new(
            moves.mover("node-b"),
            Duration::from_millis(100),
        ));
        let mut b = SingletonRunner::new(b_lock, task).with_standby_poll(Duration::from_millis(50));
        resume(&shards, &mut b, started.id, Duration::from_secs(30)).await;
        assert!(b.is_active(), "{killed_in}: node B leads the singleton");
        b.release().await.unwrap();

        let (step, owner) = shards.move_row(started.id).await;
        assert_eq!(step, "cleanup_pending", "{killed_in}");
        assert_eq!(owner, None, "{killed_in}: the lease is released");
        let placed = shards.placement(tenant).await;
        assert_eq!(placed, ("s1".into(), 2, "active".into()), "{killed_in}");
        assert_eq!(
            shards.residency(&s1(), tenant).await.as_deref(),
            Some("active")
        );
        assert_eq!(
            shards.residency(&s0(), tenant).await.as_deref(),
            Some("departed")
        );
        // Every copied row once, and the destination's `tenant.moved` event besides.
        let on_s1 = shards.rows(copier.as_ref(), &s1(), tenant).await;
        assert!(on_s1 > source_rows, "{killed_in}: {on_s1} > {source_rows}");
        let kept = shards.rows(copier.as_ref(), &s0(), tenant).await;
        assert_eq!(kept, source_rows, "{killed_in}: the source keeps its rows");
        let carried = backlog(&shards, &s1(), tenant).await;
        assert!(!carried.is_empty(), "{killed_in}: the outbox backlog moved");
        assert_eq!(
            carried,
            backlog(&shards, &s0(), tenant).await,
            "{killed_in}"
        );
    }
}

// ---- worker processes ----

/// A `serve --role worker` process serving both shards as `HOSTNAME=<name>`, killed when
/// dropped.
struct Worker {
    name: &'static str,
    child: Child,
}

impl Worker {
    fn start(shards: &TwoShards, dir: &std::path::Path, name: &'static str) -> Self {
        let key = dir.join("master.key");
        std::fs::write(&key, format!("{}\n", "ab".repeat(32))).unwrap();
        let owner_only = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        std::fs::set_permissions(&key, owner_only).unwrap();
        let child = Command::new(BIN)
            .args(["serve", "--role", "worker"])
            .env_clear()
            .env("HOSTNAME", name)
            .env("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &shards.urls[0])
            .env("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &shards.urls[1])
            // No blob store is reachable: a move and a purge never call one.
            .env("RUSTDRIVE_BLOB__ENDPOINT", "http://127.0.0.1:9")
            .env("RUSTDRIVE_BLOB__ALLOW_HTTP", "true")
            .env("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "test")
            .env("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "test-secret")
            .env("RUSTDRIVE_KMS__LOCAL_KEY_FILE", &key)
            .env("RUSTDRIVE_MOVE__DRAIN_TIMEOUT_SECONDS", "600")
            .env("RUSTDRIVE_MOVE__SOURCE_RETENTION_HOURS", "1")
            .env("RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS", "0")
            .env(
                "RUSTDRIVE_OBSERVABILITY__METRICS_ADDR",
                format!("127.0.0.1:{}", free_port()),
            )
            .env("RUSTDRIVE_LOG__LEVEL", "warn")
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn rustdrive");
        Self { name, child }
    }

    /// Kills the process at once (SIGKILL): no drain, no lock released.
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Waits until `check` holds, for up to `within`.
async fn until<F: Future<Output = bool>>(
    what: &str,
    within: Duration,
    mut check: impl FnMut() -> F,
) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < within, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The lease owner of move `id` once it waits in `draining`, within `within`.
async fn draining_owner(shards: &TwoShards, id: MoveId, within: Duration) -> String {
    let start = Instant::now();
    loop {
        if let (step, Some(owner)) = shards.move_row(id).await
            && step == "draining"
        {
            return owner;
        }
        assert!(start.elapsed() < within, "move {id} never drained");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// `tenant`'s outbox backlog moved to `s1` in commit order, starting with `pending` (the
/// workers' backfill may have enqueued more before the fence).
async fn assert_carried(shards: &TwoShards, tenant: TenantId, pending: &[String]) {
    let carried = backlog(shards, &s1(), tenant).await;
    assert_eq!(
        carried,
        backlog(shards, &s0(), tenant).await,
        "carried over"
    );
    assert!(carried.starts_with(pending), "{carried:?}");
}

/// A job of `tenant` running on another worker for an hour: the move's drain waits for it.
async fn running_job(db: &Database, tenant: TenantId) -> uuid::Uuid {
    sqlx::query_scalar(
        "INSERT INTO jobs (tenant_id, id, kind, state, max_attempts, locked_by, locked_until)
         VALUES ($1, gen_random_uuid(), 'test.slow', 'running', 1, 'elsewhere',
                 now() + interval '1 hour')
         RETURNING id",
    )
    .bind(tenant.as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_run_the_mover_once_per_installation_and_purge_each_shard() {
    let Some(shards) = TwoShards::new().await else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let copier = shards.mover();
    let moves = shards.moves(copier.clone(), MoveSettings::default());

    // `gone` moved before the workers start and left `s0` two hours ago (retention: 1 h).
    let gone = shards.tenant("org-gone").await;
    let started = moves
        .start(&OrgId::new("org-gone"), &s1(), false, "test")
        .await
        .unwrap();
    let rested = moves.mover("cli").drive(Some(started.id)).await.unwrap();
    assert_eq!(rested.unwrap().step, MoveStep::CleanupPending);
    sqlx::query(
        "UPDATE tenant_residency SET departed_at = now() - interval '2 hours'
         WHERE tenant_id = $1",
    )
    .bind(gone.as_uuid())
    .execute(shards.s0.pool())
    .await
    .unwrap();
    assert!(shards.rows(copier.as_ref(), &s0(), gone).await > 0);

    // `queued` is recorded for the workers to run.
    let queued = shards.tenant("org-moved").await;
    let recorded = moves
        .start(&OrgId::new("org-moved"), &s1(), false, "test")
        .await
        .unwrap();

    // No graph is configured (the default backend): no relay delivers the provisioning's
    // relationship writes, so the move must not wait for them; they move with the tenant.
    let pending = backlog(&shards, &s0(), queued).await;
    assert!(!pending.is_empty(), "provisioning enqueues relationships");
    let mut workers = [
        Worker::start(&shards, dir.path(), "worker-a"),
        Worker::start(&shards, dir.path(), "worker-b"),
    ];
    let within = Duration::from_secs(60);
    until("the recorded move to cut over", within, || async {
        shards.move_row(recorded.id).await.0 == "cleanup_pending"
    })
    .await;
    assert_eq!(
        shards.placement(queued).await,
        ("s1".into(), 2, "active".into())
    );
    assert_carried(&shards, queued, &pending).await;
    until(
        "the departed tenant's rows to be purged",
        within,
        || async { shards.rows(copier.as_ref(), &s0(), gone).await == 0 },
    )
    .await;
    assert_eq!(
        shards.residency(&s0(), gone).await.as_deref(),
        Some("departed")
    );
    assert!(
        shards.rows(copier.as_ref(), &s1(), gone).await > 0,
        "served on s1"
    );
    // One mover for the installation (its lock in the catalog's database), one purge per shard.
    assert_eq!(shards.holders(&s0(), MoverTask::NAME).await, 1);
    for shard in [s0(), s1()] {
        assert_eq!(
            shards.holders(&shard, DepartedPurge::NAME).await,
            1,
            "{shard}"
        );
    }

    // A move held in `draining` by a running job; its holder is killed there. The other
    // worker takes the singleton and, after the lease, resumes the move.
    let held = shards.tenant("org-held").await;
    let job = running_job(&shards.s0, held).await;
    let blocked = moves
        .start(&OrgId::new("org-held"), &s1(), false, "test")
        .await
        .unwrap();
    let owner = draining_owner(&shards, blocked.id, within).await;
    let holder = workers
        .iter()
        .position(|w| owner.starts_with(&format!("{}:", w.name)))
        .unwrap_or_else(|| panic!("{owner} is not a worker"));
    workers[holder].kill();
    sqlx::query("DELETE FROM jobs WHERE id = $1")
        .bind(job)
        .execute(shards.s0.pool())
        .await
        .unwrap();
    // The lease (60 s) runs out, then the other worker's next tick claims it.
    until(
        "the other worker to resume the move",
        Duration::from_secs(120),
        || async { shards.move_row(blocked.id).await.0 == "cleanup_pending" },
    )
    .await;
    let (_, lease) = shards.move_row(blocked.id).await;
    assert_eq!(lease, None);
    assert_eq!(
        shards.placement(held).await,
        ("s1".into(), 2, "active".into())
    );
    assert_eq!(shards.holders(&s0(), MoverTask::NAME).await, 1);
}
