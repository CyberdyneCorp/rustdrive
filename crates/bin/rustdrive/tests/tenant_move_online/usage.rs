//! Moves of a tenant with usage counters, caps, a plan cache and snapshots (quotas tasks 7.1
//! and 7.2, decision Q18), fenced and online:
//!
//! - task 7.1: the tenant uploads while `rustdrive admin tenant move` (fenced) or a mover
//!   (online) carries it to `s1`. The four quota tables arrive row for row, each with a matching
//!   checksum in the move's verification; the destination's counters equal the sums of the
//!   versions and upload sessions there; an upload past the tenant's free space, or past a
//!   user's cap, is refused with the same limits, and one that fits exactly is stored;
//! - task 7.2: the plan sync and the reconcile, all due and with something to change, write
//!   nothing on the destination that imports the tenant, on the source that fenced it, or on
//!   the source it departed; once it is `active` on the destination, the same calls sync its
//!   plan and correct its counters there;
//! - `rustdrive admin quota` acts on the shard that holds the tenant, and is refused while a
//!   move fences it.
//!
//! The fenced tests and the last one need `RUSTDRIVE_TEST_DATABASE_URL` and run with the
//! workspace tests (`ci.yml`); the online ones need the logical pair (`online-move.yml`).

#[path = "../../../../adapters/postgres/tests/usage_support/mod.rs"]
mod usage_support;

use super::*;

use rustdrive_application::fakes::FakeClock;
use rustdrive_application::jobs::{SingletonRunner, SingletonTask};
use rustdrive_application::ports::Clock as _;
use rustdrive_application::quota::operator::{RecordedPlan, record_plan};
use rustdrive_application::quota::{
    Drift, OperatorPlans, PlanLimits, PlanSync, QuotaSettings, ReconcileSettings, SyncOutcome,
    SyncSettings, UsageReconcile,
};
use rustdrive_application::usecases::upload::{
    CreateUpload, SimpleUpload, create_upload, simple_upload, target_from,
};
use rustdrive_application::usecases::usage::{UsageView, set_cap, view};
use rustdrive_domain::{PlanName, QuotaScope};
use rustdrive_postgres::PgUsageReconcileReader;

/// The quota tables, each tenant rows that move with the tenant.
const TABLES: [&str; 4] = [
    "tenant_quotas",
    "tenant_usage",
    "usage_snapshots",
    "user_usage",
];

/// The tenant's plan limit, well above what it uploads while it moves.
const LIMIT: u64 = 8 << 20;
/// alice's cap.
const CAP: u64 = 10_000;
/// The declared length of alice's open upload session.
const RESERVED: u64 = 2_000;
const DAY: Duration = Duration::from_hours(24);

/// The plan table with `pro` at `bytes`.
fn plans(bytes: u64) -> QuotaSettings {
    let mut quotas = QuotaSettings::default();
    for (name, storage_bytes) in [("free", 1_000), ("pro", bytes)] {
        let limits = PlanLimits { storage_bytes };
        quotas.plans.insert(PlanName::parse(name).unwrap(), limits);
    }
    quotas
}

/// `bytes` bytes, the first ones `stamp`, as a new file `name` in `parent`.
async fn upload(
    services: &Services,
    ctx: &RequestContext,
    (parent, name): (NodeId, &str),
    (stamp, bytes): (u64, u64),
) -> Result<(), AppError> {
    let mut data = vec![0; usize::try_from(bytes).unwrap()];
    for (byte, value) in data.iter_mut().zip(stamp.to_le_bytes()) {
        *byte = value;
    }
    let cmd = SimpleUpload {
        target: target_from(Some(parent), Some(name.to_owned()), None).unwrap(),
        mime_type: "application/octet-stream".into(),
        body: Box::pin(futures::stream::iter([Ok(data.into())])),
    };
    simple_upload(services, ctx, cmd).await.map(|_| ())
}

/// A tenant on `s0` on plan `pro`, with stored bytes of its admin and of alice, alice's cap
/// and open upload session, and a daily snapshot.
struct Metered {
    admin: RequestContext,
    root: NodeId,
    alice: RequestContext,
    alice_root: NodeId,
}

impl Metered {
    async fn seed(shards: &Shards) -> Self {
        let admin = shards.tenant("org-a").await;
        let source = services(&shards.s0);
        let recorded = RecordedPlan {
            plan: PlanName::parse("pro").unwrap(),
            expires_at: None,
        };
        let target = (&OrgId::new("org-a"), Some(&recorded));
        let operator = SubjectId::new("operator:cli");
        let now = source.clock.now();
        record_plan(&*source.uow, &plans(LIMIT), target, &operator, now)
            .await
            .unwrap();

        let alice = alice(&source, &admin).await;
        let metered = Self {
            root: root(&source, &admin).await,
            alice_root: root(&source, &alice).await,
            admin,
            alice,
        };
        for n in 0..3 {
            let target = (metered.root, &*format!("before {n}"));
            upload(&source, &metered.admin, target, (n, 1_000))
                .await
                .unwrap();
        }
        let target = (metered.alice_root, "of alice");
        upload(&source, &metered.alice, target, (9, 3_000))
            .await
            .unwrap();
        set_cap(&source, &metered.admin, &metered.alice.subject, Some(CAP))
            .await
            .unwrap();
        let session = CreateUpload {
            target: target_from(Some(metered.alice_root), Some("session".into()), None).unwrap(),
            length: RESERVED,
            mime_type: "application/octet-stream".into(),
        };
        create_upload(&source, &metered.alice, session)
            .await
            .unwrap();
        // The first reconcile after midnight writes the day's snapshot.
        let quotas = Singletons::over(&shards.s0, LIMIT, DAY);
        quotas.reconcile(metered.tenant()).await.unwrap();
        chain(&shards.s0).await;
        metered
    }

    fn tenant(&self) -> TenantId {
        self.admin.tenant
    }
}

/// alice, a member of `admin`'s organization, signed in.
async fn alice(services: &Services, admin: &RequestContext) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("org-a"),
        subject: SubjectId::new("alice"),
        roles: roles.clone(),
    };
    let provisioner = Provisioner::new(services, KmsKeyId("test-master".into()));
    provisioner.resolve(&caller).await.unwrap();
    RequestContext {
        subject: caller.subject,
        permissions: permissions_for(&roles),
        roles,
        ..admin.clone()
    }
}

/// The admin uploading through the tenant gate every 20 ms, and the source's audit writer.
struct Uploading {
    stop: Arc<AtomicBool>,
    ledger: Arc<Mutex<Ledger>>,
    tasks: tokio::task::JoinSet<()>,
}

impl Uploading {
    fn start(shards: &Shards, metered: &Metered) -> Self {
        let (stop, ledger) = (Arc::<AtomicBool>::default(), Arc::default());
        let source = tenant_services(&shards.s0, metered.tenant(), PlacementEpoch::FIRST);
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn(upload_until(
            source,
            (metered.admin.clone(), metered.root),
            Arc::clone(&stop),
            Arc::clone(&ledger),
        ));
        tasks.spawn(audit_until(shards.s0.clone(), stop.clone()));
        Self {
            stop,
            ledger,
            tasks,
        }
    }

    async fn stop(mut self) -> Ledger {
        self.stop.store(true, Ordering::Release);
        while let Some(done) = self.tasks.join_next().await {
            done.unwrap();
        }
        std::mem::take(&mut *self.ledger.lock().unwrap())
    }
}

/// Uploads 200 new bytes every 20 ms until `stop` or the source refuses the departed tenant.
async fn upload_until(
    services: Services,
    (ctx, parent): (RequestContext, NodeId),
    stop: Arc<AtomicBool>,
    ledger: Arc<Mutex<Ledger>>,
) {
    for n in 100.. {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let name = format!("during {n}");
        let result = upload(&services, &ctx, (parent, &name), (n, 200)).await;
        {
            let mut ledger = ledger.lock().unwrap();
            match result {
                Ok(()) => ledger.written.push(name),
                Err(err) if err.is(ErrorCode::TenantMoving) => ledger.fenced.push(Instant::now()),
                Err(err) if err.is(ErrorCode::TenantNotHere) => return,
                Err(err) => panic!("{name}: {err:?}"),
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The tenant's rows of each quota table on `shard`, as JSON.
async fn quota_rows(shards: &Shards, shard: &ShardId, tenant: TenantId) -> BTreeMap<String, Value> {
    let mut rows = BTreeMap::new();
    for table in TABLES {
        let sql = format!(
            "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]')
             FROM {table} t WHERE tenant_id = $1"
        );
        let found: Value = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .fetch_one(shards.pool(shard))
            .await
            .unwrap();
        rows.insert(table.to_owned(), found);
    }
    rows
}

/// Task 7.1 once the tenant cut over: the quota rows are the source's, checksummed, and
/// count what the destination stores, which enforces the same limits.
async fn assert_usage_moved(shards: &Shards, metered: &Metered, ledger: &Ledger) {
    let tenant = metered.tenant();
    assert_moved(shards, tenant, ledger, "usage").await;
    let (source, moved) = (
        quota_rows(shards, &s0(), tenant).await,
        quota_rows(shards, &s1(), tenant).await,
    );
    assert_eq!(moved, source);
    for (table, rows) in &moved {
        assert!(!rows.as_array().unwrap().is_empty(), "{table} is empty");
    }
    assert_checksummed(shards, tenant).await;
    for url in &shards.urls {
        assert_eq!(usage_support::drift(url).await, Vec::<String>::new());
    }
    assert_limits_enforced(shards, metered, ledger.written.len()).await;
    let drift = usage_support::drift(&shards.urls[1]).await;
    assert_eq!(drift, Vec::<String>::new(), "after uploads on s1");
}

/// The move's verification compared the checksum of every quota table.
async fn assert_checksummed(shards: &Shards, tenant: TenantId) {
    let verified = shards.store().latest(tenant).await.unwrap().unwrap();
    let report = verified.verification.unwrap();
    let tables = report["tables"].as_array().unwrap();
    for table in TABLES {
        let entry = tables.iter().find(|t| t["table"] == table);
        let entry = entry.unwrap_or_else(|| panic!("{table} is not verified: {report}"));
        assert_eq!(entry["matches"], true, "{entry}");
        assert!(entry["digest"].is_string(), "{entry}");
        assert_ne!(entry["rows"], 0, "{entry}");
    }
}

/// The figures the destination answers are the moved ones, and it refuses what passes them.
async fn assert_limits_enforced(shards: &Shards, metered: &Metered, uploads: usize) {
    let destination = tenant_services(&shards.s1, metered.tenant(), PlacementEpoch(2));
    let usage: UsageView = view(&destination, &metered.alice).await.unwrap();
    let stored = 6_000 + 200 * uploads as u64;
    assert_eq!(
        (usage.tenant.used, usage.tenant.pending, usage.tenant.limit),
        (stored, RESERVED, Some(LIMIT))
    );
    assert_eq!(
        (usage.caller.used, usage.caller.pending, usage.caller.limit),
        (3_000, RESERVED, Some(CAP))
    );
    assert!(usage.enforced);

    let free_of_cap = CAP - 3_000 - RESERVED;
    let target = (metered.alice_root, "past the cap");
    let refused = upload(&destination, &metered.alice, target, (1, free_of_cap + 1)).await;
    assert_refused(refused, QuotaScope::User, CAP);

    let free = LIMIT - stored - RESERVED;
    let target = (metered.root, "past the limit");
    let refused = upload(&destination, &metered.admin, target, (2, free + 1)).await;
    assert_refused(refused, QuotaScope::Tenant, LIMIT);
    let target = (metered.root, "the last free byte");
    upload(&destination, &metered.admin, target, (3, free))
        .await
        .unwrap();
}

fn assert_refused(result: Result<(), AppError>, scope: QuotaScope, limit: u64) {
    let refusal = result.unwrap_err().quota_refusal().unwrap();
    assert_eq!((refusal.scope, refusal.limit_bytes), (scope, limit));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_move_carries_the_usage_of_an_uploading_tenant() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let metered = Metered::seed(&shards).await;
    let uploading = Uploading::start(&shards, &metered);
    let args = [
        "tenant", "move", "--org", "org-a", "--to", "s1", "--mode", "fenced",
    ];
    // The CLI moves the tenant in its own process; this one keeps uploading meanwhile.
    let out = tokio::task::block_in_place(|| shards.cli(&args, &[]));
    let ledger = uploading.stop().await;
    assert!(out.status.success(), "{}", text(&out));
    assert_usage_moved(&shards, &metered, &ledger).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_carries_the_usage_of_an_uploading_tenant() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(online_usage(&pair, &shards), shards.scrub())).await;
}

async fn online_usage(pair: &Pair, shards: &Shards) {
    let metered = Metered::seed(shards).await;
    let uploading = Uploading::start(shards, &metered);
    let store = shards.store();
    let moves = shards.node(pair, store.clone(), quick()).await;
    // `full`: the final verification compares every table's checksum, not only its count.
    let id = start(&moves, "org-a", VerifyMode::Full).await.id;
    let rested = finish(&moves, &store, "node", id).await;
    let ledger = uploading.stop().await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");
    assert_usage_moved(shards, &metered, &ledger).await;
}

/// The quota singletons of one shard's worker, `ahead` of now, with `pro` at `limit` bytes.
struct Singletons {
    sync: Arc<PlanSync>,
    reconcile: Arc<UsageReconcile>,
}

impl Singletons {
    fn over(db: &Database, limit: u64, ahead: Duration) -> Self {
        let uow = Arc::new(PgUnitOfWork::new(db));
        let quotas = plans(limit);
        let clock = Arc::new(FakeClock::default());
        clock.set(SystemClock.now() + ahead);
        let reconcile = UsageReconcile::new(
            uow.clone(),
            Arc::new(PgUsageReconcileReader::new(db)),
            clock.clone(),
            quotas.levels.clone(),
            ReconcileSettings::default(),
        );
        let plans = Arc::new(OperatorPlans::new(uow.clone()));
        let sync = PlanSync::new(uow, plans, clock, quotas, SyncSettings::default());
        Self {
            sync: Arc::new(sync),
            reconcile: Arc::new(reconcile),
        }
    }

    async fn reconcile(&self, tenant: TenantId) -> Option<Drift> {
        self.reconcile
            .reconcile_tenant(tenant, false)
            .await
            .unwrap()
    }

    /// One tick of each singleton.
    async fn tick(&self) {
        let tasks: [Arc<dyn SingletonTask>; 2] = [self.sync.clone(), self.reconcile.clone()];
        for task in tasks {
            let lock = Arc::new(FakeSingletonLock::default());
            let mut runner = SingletonRunner::new(lock, task);
            runner.step().await.unwrap();
            runner.release().await.unwrap();
        }
    }
}

/// How many events `tenant` has on `shard`.
async fn event_count(shards: &Shards, shard: &ShardId, tenant: TenantId) -> usize {
    events(shards.pool(shard), tenant).await.len()
}

/// Task 7.2: on `shard`, which does not hold `tenant` active, the due singletons' ticks and a
/// sync and a reconcile that name the tenant (its queued job, the operator command) all leave
/// its rows alone and write no event.
async fn assert_left_alone(shards: &Shards, shard: &ShardId, tenant: TenantId) {
    let state = shards.residency(shard, tenant).await;
    let before = (
        quota_rows(shards, shard, tenant).await,
        event_count(shards, shard, tenant).await,
    );
    assert_ne!(before.0["tenant_usage"], Value::Array(vec![]), "{state}");
    let quotas = Singletons::due(shards, shard);
    quotas.tick().await;
    let outcome = quotas.sync.sync_tenant(tenant).await.unwrap();
    assert_eq!(outcome, SyncOutcome::Skipped, "{state}");
    assert_eq!(quotas.reconcile(tenant).await, None, "{state}");
    let after = (
        quota_rows(shards, shard, tenant).await,
        event_count(shards, shard, tenant).await,
    );
    assert_eq!(after, before, "{state} on {shard}");
}

impl Singletons {
    /// Singletons with work to do: every tenant due, and `pro` twice as large since its last
    /// sync.
    fn due(shards: &Shards, shard: &ShardId) -> Self {
        let db = if *shard == s0() {
            &shards.s0
        } else {
            &shards.s1
        };
        Self::over(db, 2 * LIMIT, 3 * DAY)
    }
}

/// Seven bytes counted that no version backs, for a reconcile to correct.
async fn inject_drift(shards: &Shards, tenant: TenantId) {
    let sql = "UPDATE tenant_usage SET logical_bytes = logical_bytes + 7 WHERE tenant_id = $1";
    shards.gated(tenant, sql).await;
}

/// Runs the move `id` to its end, with the singletons of both shards ticking once while the
/// destination imports and the source is fenced, then on the departed source and on the
/// destination.
async fn singletons_follow_residency(
    shards: &Shards,
    moves: &TenantMoves,
    id: MoveId,
    tenant: TenantId,
) {
    drive_until(moves, "node", id, |m| m.step >= MoveStep::Verifying).await;
    let states = (
        shards.residency(&s0(), tenant).await,
        shards.residency(&s1(), tenant).await,
    );
    assert_eq!(states, ("fenced".to_owned(), "importing".to_owned()));
    assert_left_alone(shards, &s0(), tenant).await;
    assert_left_alone(shards, &s1(), tenant).await;

    let rested = finish(moves, &shards.store(), "node", id).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");
    assert_left_alone(shards, &s0(), tenant).await;
    assert_taken_up(shards, tenant).await;
}

/// The first ticks on the now active destination correct the drift and sync the plan.
async fn assert_taken_up(shards: &Shards, tenant: TenantId) {
    let drift = || usage_support::drift(&shards.urls[1]);
    assert_ne!(drift().await, Vec::<String>::new(), "the drift moved too");
    Singletons::due(shards, &s1()).tick().await;
    assert_eq!(drift().await, Vec::<String>::new());
    let rows = quota_rows(shards, &s1(), tenant).await;
    assert_eq!(rows["tenant_quotas"][0]["plan_limit_bytes"], 2 * LIMIT);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_quota_singletons_skip_a_tenant_not_active_in_a_fenced_move() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let tenant = Metered::seed(&shards).await.tenant();
    inject_drift(&shards, tenant).await;
    let moves = shards.node(None, shards.store(), quick()).await;
    let request = MoveRequest {
        mode: MoveModeRequest::Fenced,
        verify: None,
        force: false,
    };
    let org = OrgId::new("org-a");
    let started = moves.start_with(&org, &s1(), &request, "test").await;
    singletons_follow_residency(&shards, &moves, started.unwrap().id, tenant).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_quota_singletons_skip_a_tenant_importing_in_an_online_move() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(online_singletons(&pair, &shards), shards.scrub())).await;
}

async fn online_singletons(pair: &Pair, shards: &Shards) {
    let tenant = Metered::seed(shards).await.tenant();
    inject_drift(shards, tenant).await;
    let moves = shards.node(pair, shards.store(), quick()).await;
    let id = start(&moves, "org-a", VerifyMode::Incremental).await.id;
    // Synced and following the source, which still serves the tenant.
    drive_until(&moves, "node", id, |m| m.step >= MoveStep::CatchingUp).await;
    assert_eq!(shards.residency(&s0(), tenant).await, "active");
    assert_left_alone(shards, &s1(), tenant).await;
    singletons_follow_residency(shards, &moves, id, tenant).await;
}

/// The plan table for the operator commands.
fn cli_plans() -> [(&'static str, String); 2] {
    [
        (
            "RUSTDRIVE_QUOTAS__PLANS__FREE__STORAGE_BYTES",
            "1000".into(),
        ),
        (
            "RUSTDRIVE_QUOTAS__PLANS__PRO__STORAGE_BYTES",
            LIMIT.to_string(),
        ),
    ]
}

/// `quota override` of the tenant's limit on `shard`.
async fn override_on(shards: &Shards, shard: &ShardId, tenant: TenantId) -> Option<i64> {
    sqlx::query_scalar("SELECT override_bytes FROM tenant_quotas WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .fetch_one(shards.pool(shard))
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn quota_commands_act_on_the_shard_that_holds_the_tenant() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let tenant = Metered::seed(&shards).await.tenant();
    let set = |bytes: &str| {
        let args = [
            "quota", "override", "--tenant", "org-a", "--bytes", bytes, "--reason", "test",
        ];
        shards.cli(&args, &cli_plans())
    };
    // Fenced: refused, nothing written to a source about to be left.
    let residency = |state: &'static str| {
        sqlx::query("UPDATE tenant_residency SET state = $2 WHERE tenant_id = $1")
            .bind(tenant.as_uuid())
            .bind(state)
            .execute(shards.s0.pool())
    };
    residency("fenced").await.unwrap();
    let refused = set("5000");
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(text(&refused).contains("moved"), "{}", text(&refused));
    assert_eq!(override_on(&shards, &s0(), tenant).await, None);
    residency("active").await.unwrap();

    let args = [
        "tenant", "move", "--org", "org-a", "--to", "s1", "--mode", "fenced",
    ];
    chain(&shards.s0).await;
    let moved = shards.cli(&args, &[]);
    assert!(moved.status.success(), "{}", text(&moved));
    let done = set("6000");
    assert!(done.status.success(), "{}", text(&done));
    assert_eq!(override_on(&shards, &s1(), tenant).await, Some(6_000));
    assert_eq!(override_on(&shards, &s0(), tenant).await, None);
    let status = shards.cli(&["quota", "status", "--tenant", "org-a"], &cli_plans());
    assert!(text(&status).contains("6000 bytes"), "{}", text(&status));
    let args = ["usage", "reconcile", "--tenant", "org-a"];
    let reconciled = shards.cli(&args, &cli_plans());
    assert!(
        text(&reconciled).contains("no drift"),
        "{}",
        text(&reconciled)
    );
}
