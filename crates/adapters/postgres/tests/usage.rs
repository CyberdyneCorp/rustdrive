//! The usage counters on PostgreSQL (quotas tasks 2.1 and 2.8): each statement of `UsageRepo`
//! and `QuotaRepo`, and the conditional charge under real concurrency.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;
mod usage_support;

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeClock, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{InitialPlan, UsageDelta, UsageOutcome};
use rustdrive_application::quota::{PLAN_SYNC_TENANT_KIND, PlanLimits};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{self, CreateFolder};
use rustdrive_application::usecases::upload::{
    CreateUpload, SimpleUpload, create_upload, simple_upload, target_from,
};
use rustdrive_application::usecases::versions::{self, VersionRef};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings, UnitOfWork};
use rustdrive_domain::{
    Level, NodeId, OrgId, PlanName, PlanStatus, QuotaScope, Role, Scope, SubjectId, TenantId,
    Timestamp,
};
use rustdrive_postgres::{Database, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork};
use time::macros::datetime;
use uuid::Uuid;

use moves_support::{TestDb, shard_db};

const AT: Timestamp = datetime!(2026-12-14 12:00 UTC);

async fn insert_tenant(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(format!("{n:x}"))
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

/// A tenant with its quota rows as tenant creation writes them, limited to `limit` bytes.
async fn limited_tenant(db: &Database, n: u128, limit: Option<u64>) -> TenantId {
    let tenant = insert_tenant(db, n).await;
    let uow = PgUnitOfWork::new(db);
    let mut tx = uow.begin().await.unwrap();
    let plan = InitialPlan {
        plan: Some(PlanName::parse("free").unwrap()),
        limit_bytes: limit,
    };
    tx.quotas().init_tenant(tenant, &plan, AT).await.unwrap();
    tx.usage().init_tenant(tenant, true, AT).await.unwrap();
    tx.commit().await.unwrap();
    tenant
}

fn add(logical: i64, reserved: i64) -> UsageDelta {
    UsageDelta { logical, reserved }
}

/// Applies `delta` for `who` in its own transaction, committed unless refused.
async fn apply(
    db: &Database,
    tenant: TenantId,
    who: &str,
    delta: UsageDelta,
    enforce: bool,
) -> UsageOutcome {
    let uow = PgUnitOfWork::new(db);
    let mut tx = uow.begin().await.unwrap();
    let outcome = tx
        .usage()
        .apply(tenant, &SubjectId::new(who), delta, enforce, AT)
        .await
        .unwrap();
    if matches!(outcome, UsageOutcome::Applied { .. }) {
        tx.commit().await.unwrap();
    }
    outcome
}

/// The tenant's stored and reserved bytes.
async fn tenant_bytes(db: &Database, tenant: TenantId) -> (i64, i64) {
    sqlx::query_as("SELECT logical_bytes, reserved_bytes FROM tenant_usage WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

async fn user_bytes(db: &Database, tenant: TenantId, who: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT logical_bytes, reserved_bytes FROM user_usage
         WHERE tenant_id = $1 AND subject_id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(who)
    .fetch_optional(db.pool())
    .await
    .unwrap()
    .unwrap_or((0, 0))
}

fn refused(outcome: &UsageOutcome) -> rustdrive_domain::Refusal {
    match outcome {
        UsageOutcome::Refused(refusal) => *refusal,
        UsageOutcome::Applied { .. } => panic!("applied"),
    }
}

#[tokio::test]
async fn a_charge_within_the_limit_applies_and_past_it_is_refused_with_its_figures() {
    let Some(db) = shard_db().await else { return };
    let tenant = limited_tenant(&db, 1, Some(100)).await;
    let UsageOutcome::Applied {
        tenant: usage,
        user,
    } = apply(&db, tenant, "alice", add(60, 0), true).await
    else {
        panic!("refused")
    };
    assert_eq!(
        (usage.counters.logical, usage.counters.limit),
        (60, Some(100))
    );
    assert_eq!(usage.plan.unwrap().as_str(), "free");
    assert_eq!(user.unwrap().logical, 60);
    assert_eq!(usage.peak, 60);

    let refusal = refused(&apply(&db, tenant, "alice", add(0, 41), true).await);
    assert_eq!(refusal.scope, QuotaScope::Tenant);
    assert_eq!(
        (
            refusal.limit_bytes,
            refusal.used_bytes,
            refusal.required_bytes
        ),
        (100, 60, 41)
    );
    assert_eq!(tenant_bytes(&db, tenant).await, (60, 0));
    apply(&db, tenant, "alice", add(0, 40), true).await;
    assert_eq!(tenant_bytes(&db, tenant).await, (60, 40));
}

#[tokio::test]
async fn a_null_limit_and_an_unreconciled_tenant_are_never_refused() {
    let Some(db) = shard_db().await else { return };
    let open = limited_tenant(&db, 1, None).await;
    apply(&db, open, "alice", add(i64::MAX / 2, 0), true).await;
    assert_eq!(tenant_bytes(&db, open).await.0, i64::MAX / 2);

    let fresh = limited_tenant(&db, 2, Some(10)).await;
    sqlx::query("UPDATE tenant_usage SET reconciled_at = NULL WHERE tenant_id = $1")
        .bind(fresh.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let (alice, admin) = (SubjectId::new("alice"), SubjectId::new("admin"));
    tx.quotas()
        .set_cap(fresh, &alice, Some(1), &admin, AT)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Neither the limit nor the cap applies before the first reconcile.
    apply(&db, fresh, "alice", add(1_000, 0), true).await;
    assert_eq!(tenant_bytes(&db, fresh).await, (1_000, 0));
}

#[tokio::test]
async fn a_tenant_without_a_row_gets_one_unreconciled() {
    let Some(db) = shard_db().await else { return };
    let tenant = insert_tenant(&db, 1).await;
    apply(&db, tenant, "alice", add(5, 0), true).await;
    let (logical, unreconciled): (i64, bool) = sqlx::query_as(
        "SELECT logical_bytes, reconciled_at IS NULL FROM tenant_usage WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!((logical, unreconciled), (5, true));
}

#[tokio::test]
async fn a_cap_refuses_its_user_and_rolls_the_tenant_half_back() {
    let Some(db) = shard_db().await else { return };
    let tenant = limited_tenant(&db, 1, Some(1_000)).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let (alice, admin) = (SubjectId::new("alice"), SubjectId::new("admin"));
    tx.quotas()
        .set_cap(tenant, &alice, Some(10), &admin, AT)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let refusal = refused(&apply(&db, tenant, "alice", add(11, 0), true).await);
    assert_eq!(refusal.scope, QuotaScope::User);
    assert_eq!((refusal.limit_bytes, refusal.used_bytes), (10, 0));
    assert_eq!(tenant_bytes(&db, tenant).await, (0, 0), "rolled back");
    apply(&db, tenant, "bob", add(500, 0), true).await;

    let mut tx = uow.begin().await.unwrap();
    tx.quotas()
        .set_cap(tenant, &alice, None, &admin, AT)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    apply(&db, tenant, "alice", add(11, 0), true).await;
}

#[tokio::test]
async fn releases_and_settlements_are_never_refused_and_never_go_below_zero() {
    let Some(db) = shard_db().await else { return };
    let tenant = limited_tenant(&db, 1, Some(100)).await;
    apply(&db, tenant, "alice", add(0, 80), true).await;
    sqlx::query("UPDATE tenant_quotas SET plan_limit_bytes = 10")
        .execute(db.pool())
        .await
        .unwrap();
    // The settlement of the reserved session: stored, reservation ended, past the new limit.
    apply(&db, tenant, "alice", add(80, -80), false).await;
    assert_eq!(tenant_bytes(&db, tenant).await, (80, 0));
    assert_eq!(user_bytes(&db, tenant, "alice").await, (80, 0));
    // A release larger than the counter: floored.
    apply(&db, tenant, "alice", add(-200, 0), false).await;
    assert_eq!(tenant_bytes(&db, tenant).await, (0, 0));
    assert_eq!(user_bytes(&db, tenant, "alice").await, (0, 0));
    // A decrease for a user without a row creates none.
    let UsageOutcome::Applied { user, .. } = apply(&db, tenant, "carol", add(-1, 0), false).await
    else {
        panic!("refused")
    };
    assert_eq!(user, None);
}

#[tokio::test]
async fn levels_and_the_quota_row_read_back() {
    let Some(db) = shard_db().await else { return };
    let tenant = limited_tenant(&db, 1, Some(100)).await;
    apply(&db, tenant, "alice", add(5, 0), true).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let alice = SubjectId::new("alice");
    tx.usage()
        .set_tenant_level(tenant, Level::from_percent(80))
        .await
        .unwrap();
    tx.usage()
        .set_user_level(tenant, &alice, Level::EXCEEDED)
        .await
        .unwrap();
    let usage = tx.usage().tenant(tenant).await.unwrap().unwrap();
    assert_eq!(usage.counters.level, Level::from_percent(80));
    assert!(usage.enforced());
    let user = tx.usage().user(tenant, &alice).await.unwrap().unwrap();
    assert_eq!(user.level, Level::EXCEEDED);
    let quota = tx.quotas().get(tenant).await.unwrap().unwrap();
    assert_eq!(quota.plan_status, PlanStatus::Fallback);
    assert_eq!(quota.effective_limit(), Some(100));
    assert_eq!(quota.synced_at, None);
    tx.commit().await.unwrap();
    sqlx::query("UPDATE tenant_quotas SET override_bytes = 7, override_reason = 'test'")
        .execute(db.pool())
        .await
        .unwrap();
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.usage()
            .tenant(tenant)
            .await
            .unwrap()
            .unwrap()
            .counters
            .limit,
        Some(7),
        "the override wins"
    );
}

#[tokio::test]
async fn usage_reports_page_users_and_read_the_snapshots_beside_the_sync_state() {
    use rustdrive_application::ports::{PageCursor, PageRequest, UserSort};
    use time::macros::date;

    let Some(db) = shard_db().await else { return };
    let tenant = limited_tenant(&db, 1, Some(1000)).await;
    let other = limited_tenant(&db, 2, Some(1000)).await;
    for (who, bytes) in [("alice", 30), ("bob", 20), ("carol", 20), ("dave", 5)] {
        apply(&db, tenant, who, add(bytes, 0), true).await;
    }
    apply(&db, other, "mallory", add(99, 0), true).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    tx.quotas()
        .set_cap(
            tenant,
            &SubjectId::new("dave"),
            Some(50),
            &SubjectId::new("root"),
            AT,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let mut seen = Vec::new();
    let mut page = PageRequest::first(2);
    loop {
        let users = tx.usage_reports().users(tenant, UserSort::Used, &page);
        let users = users.await.unwrap();
        seen.extend(users.items.iter().map(|u| u.subject.as_str().to_owned()));
        let Some(next) = users.next else { break };
        page = PageRequest::after(next, 2);
    }
    assert_eq!(seen, ["alice", "bob", "carol", "dave"], "no tenant B row");
    let ten = PageRequest::first(10);
    let by_cap = tx.usage_reports().users(tenant, UserSort::Cap, &ten);
    let by_cap = by_cap.await.unwrap();
    assert_eq!(by_cap.items[0].subject.as_str(), "dave");
    assert_eq!(by_cap.items[0].cap, Some(50));
    let forged = PageRequest::after(PageCursor("nonsense".into()), 2);
    let err = tx.usage_reports().users(tenant, UserSort::Used, &forged);
    assert_eq!(err.await.unwrap_err().code(), ErrorCode::InvalidRequest);

    let quota = tx.quotas().get(tenant).await.unwrap();
    assert_eq!(quota.unwrap().sync_error, None);
    tx.commit().await.unwrap();
    sqlx::query("UPDATE tenant_quotas SET sync_error = 'pyloros: 503' WHERE tenant_id = $1;")
        .bind(tenant.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    for (t, day, bytes) in [
        (tenant, date!(2026 - 12 - 01), 10_i64),
        (tenant, date!(2026 - 12 - 02), 20),
        (tenant, date!(2026 - 12 - 09), 30),
        (other, date!(2026 - 12 - 02), 99),
    ] {
        sqlx::query(
            "INSERT INTO usage_snapshots (tenant_id, day, logical_bytes, peak_bytes,
                 reserved_bytes, physical_bytes, versions, plan, limit_bytes)
             VALUES ($1, $2, $3, $3, 0, 1, 2, 'free', 1000)",
        )
        .bind(t.as_uuid())
        .bind(day)
        .bind(bytes)
        .execute(db.pool())
        .await
        .unwrap();
    }
    let mut tx = uow.begin().await.unwrap();
    let quota = tx.quotas().get(tenant).await.unwrap();
    assert_eq!(quota.unwrap().sync_error.as_deref(), Some("pyloros: 503"));
    let days = tx
        .usage_reports()
        .snapshots(tenant, date!(2026 - 12 - 01), date!(2026 - 12 - 02));
    let days = days.await.unwrap();
    let figures: Vec<_> = days.iter().map(|d| (d.day, d.logical, d.limit)).collect();
    assert_eq!(
        figures,
        [
            (date!(2026 - 12 - 01), 10, Some(1000)),
            (date!(2026 - 12 - 02), 20, Some(1000))
        ]
    );
    assert_eq!(days[0].plan.as_ref().unwrap().as_str(), "free");
}

#[tokio::test]
async fn a_new_tenant_gets_its_quota_rows_and_its_first_plan_sync_job() {
    let Some(db) = shard_db().await else { return };
    let mut s = services(&db);
    let free = PlanName::parse("free").unwrap();
    s.settings.quotas.plans = [(
        free,
        PlanLimits {
            storage_bytes: 1_000,
        },
    )]
    .into();
    let (ctx, _) = sign_in(&s, "alice").await;
    let tenant = ctx.tenant.as_uuid();

    let quota: (String, String, Option<i64>, bool) = sqlx::query_as(
        "SELECT plan, plan_status, plan_limit_bytes, synced_at IS NULL
         FROM tenant_quotas WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(quota, ("free".into(), "fallback".into(), Some(1_000), true));
    let usage: (i64, i64, bool) = sqlx::query_as(
        "SELECT logical_bytes, reserved_bytes, reconciled_at IS NOT NULL
         FROM tenant_usage WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(usage, (0, 0, true), "a new tenant is enforced at once");
    let jobs: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind, state FROM jobs WHERE tenant_id = $1 AND kind LIKE 'quotas.%'",
    )
    .bind(tenant)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        jobs,
        [(PLAN_SYNC_TENANT_KIND.to_owned(), "queued".to_owned())]
    );
}

/// Stores `data` at `target` with a simple upload.
async fn put(
    s: &Services,
    ctx: &RequestContext,
    target: rustdrive_domain::UploadTarget,
    data: &'static [u8],
) -> rustdrive_application::usecases::upload::Uploaded {
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(data))]));
    let cmd = SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body,
    };
    simple_upload(s, ctx, cmd).await.unwrap()
}

/// The version use cases keep the counters exact (task 2.9's sweep for the versions suite,
/// whose own tests drive the repository below the accounting).
#[tokio::test]
async fn restored_and_deleted_versions_keep_the_counters_exact() {
    let Some(db) = shard_db().await else { return };
    let s = services(&db);
    let (ctx, root) = sign_in(&s, "alice").await;
    let first = put(
        &s,
        &ctx,
        target_from(Some(root), Some("a.txt".into()), None).unwrap(),
        b"one",
    )
    .await;
    let file = first.node.id;
    let second = put(
        &s,
        &ctx,
        target_from(None, None, Some(file)).unwrap(),
        b"second",
    )
    .await;
    let at = |version| VersionRef { file, version };

    versions::restore_version(&s, &ctx, at(first.version.id))
        .await
        .unwrap();
    assert_eq!(tenant_bytes(&db, ctx.tenant).await, (3 + 6 + 3, 0));
    versions::delete_version(&s, &ctx, at(second.version.id))
        .await
        .unwrap();

    assert_eq!(tenant_bytes(&db, ctx.tenant).await, (3 + 3, 0));
    assert_eq!(usage_support::drift(&db.url).await, Vec::<String>::new());
}

/// Pruning (retention R4) releases each deleted version's blob and bytes, and leaves a held
/// file alone, on PostgreSQL's clock and triggers.
#[tokio::test]
async fn pruned_versions_keep_the_counters_exact() {
    use rustdrive_application::jobs::SingletonTask;

    let Some(db) = shard_db().await else { return };
    let s = services(&db);
    let (ctx, root) = sign_in(&s, "alice").await;
    let mut files = Vec::new();
    for name in ["free.txt", "held.txt"] {
        let new = target_from(Some(root), Some(name.into()), None).unwrap();
        let file = put(&s, &ctx, new, b"first").await.node.id;
        for data in [b"second".as_slice(), b"third", b"fourth"] {
            put(&s, &ctx, target_from(None, None, Some(file)).unwrap(), data).await;
        }
        files.push(file);
    }
    let tenant = ctx.tenant.as_uuid();
    for sql in [
        "INSERT INTO retention_policies (tenant_id, id, revision, version_keep_last,
                                         effective_at, created_by, created_at)
         VALUES ($1, gen_random_uuid(), 1, 2, '2026-01-01', 'admin', '2026-01-01')",
        "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by)
         VALUES ($1, '00000000-0000-4000-8000-000000000001', 'Case', 'litigation', 'admin')",
        "INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, node_id, added_by)
         SELECT tenant_id, '00000000-0000-4000-8000-000000000001', 'file', id, 'admin'
         FROM nodes WHERE tenant_id = $1 AND name = 'held.txt'",
    ] {
        sqlx::query(sql)
            .bind(tenant)
            .execute(db.pool())
            .await
            .unwrap();
    }
    let interval = std::time::Duration::from_hours(1);
    let prune = versions::VersionPrune::new(s.uow.clone(), s.clock.clone(), interval).with_batch(1);

    prune.tick(&mut Always).await.unwrap();

    let left: Vec<(uuid::Uuid, i64)> = sqlx::query_as(
        "SELECT node_id, count(*) FROM versions WHERE tenant_id = $1 GROUP BY node_id",
    )
    .bind(tenant)
    .fetch_all(db.pool())
    .await
    .unwrap();
    let left: std::collections::BTreeMap<_, _> = left.into_iter().collect();
    assert_eq!(left[&files[0].as_uuid()], 2);
    assert_eq!(left[&files[1].as_uuid()], 4, "held");
    // 5 + 6 + 5 + 6 bytes held, 5 + 6 left of the other.
    assert_eq!(tenant_bytes(&db, ctx.tenant).await, (22 + 11, 0));
    assert_eq!(usage_support::drift(&db.url).await, Vec::<String>::new());
    let wrong_counts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM blobs b WHERE refcount <>
             (SELECT count(*) FROM versions v WHERE v.blob_id = b.id)",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(wrong_counts, 0);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE kind = 'version.deleted' AND audited
           AND actor_id IS NULL AND payload->>'reason' = 'version_retention'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(events, 2);
}

/// A singleton lock that is never lost.
#[derive(Debug)]
struct Always;

#[async_trait::async_trait]
impl rustdrive_application::ports::singleton_lock::SingletonGuard for Always {
    async fn still_held(&mut self) -> bool {
        true
    }

    async fn release(self: Box<Self>) -> Result<(), rustdrive_application::AppError> {
        Ok(())
    }
}

// --- the race near the limit (task 2.8) -------------------------------------------------------

/// The use cases over `db`, fakes outside PostgreSQL.
fn services(db: &Database) -> Services {
    let kms = Arc::new(FakeKms);
    Services {
        uow: Arc::new(PgUnitOfWork::new(db)),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: rustdrive_application::content::ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(FakeClock::default()),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(db))),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        search: Arc::new(PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        settings: Settings::default(),
    }
}

/// `subject` of organization `acme`, signed in (the tenant and their personal drive exist).
async fn sign_in(s: &Services, subject: &str) -> (RequestContext, NodeId) {
    let provisioner = Provisioner::new(s, KmsKeyId("test-master".into()));
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let tenant = provisioner.resolve(&caller).await.unwrap();
    let ctx = RequestContext {
        install_permissions: BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    };
    let root = drives::list_drives(s, &ctx).await.unwrap()[0].drive.root;
    (ctx, root)
}

/// Each simple upload's and each reservation's size: ten of them fill the free space.
const PIECE: usize = 64 * 1024;
const FREE: u64 = 10 * PIECE as u64;
const EACH: usize = 16;

/// What a race accepted (bytes stored by simple uploads plus bytes reserved by sessions) and
/// how many of each kind were refused.
#[derive(Debug, Default)]
struct Outcome {
    accepted: u64,
    simple_refused: usize,
    resumable_refused: usize,
}

/// A folder per upload: uploads into one folder serialize on its row, which would hide a
/// charge that is not atomic.
async fn folders(s: &Services, ctx: &RequestContext, root: NodeId) -> Vec<NodeId> {
    let mut folders = Vec::new();
    for i in 0..2 * EACH {
        let cmd = CreateFolder {
            parent: root,
            name: format!("f{i}"),
        };
        folders.push(tree::create_folder(s, ctx, cmd).await.unwrap().id);
    }
    folders
}

/// One resumable creation (`simple` false) or simple upload of [`PIECE`] bytes into `folder`;
/// `true` when it was accepted, `false` when refused for the quota.
async fn contend(s: Services, ctx: RequestContext, folder: NodeId, i: usize, simple: bool) -> bool {
    let result = if simple {
        let data = bytes::Bytes::from(vec![u8::try_from(i).unwrap(); PIECE]);
        let body: ByteStream = Box::pin(futures::stream::iter([Ok(data)]));
        let cmd = SimpleUpload {
            target: target_from(Some(folder), Some(format!("s{i}")), None).unwrap(),
            mime_type: "application/octet-stream".into(),
            body,
        };
        simple_upload(&s, &ctx, cmd).await.map(|_| ())
    } else {
        let cmd = CreateUpload {
            target: target_from(Some(folder), Some(format!("r{i}")), None).unwrap(),
            length: PIECE as u64,
            mime_type: "application/octet-stream".into(),
        };
        create_upload(&s, &ctx, cmd).await.map(|_| ())
    };
    match result {
        Ok(()) => true,
        Err(e) if e.code() == ErrorCode::QuotaExceeded => false,
        Err(e) => panic!("{e:?}"),
    }
}

/// 16 simple uploads, and 16 resumable creations when `resumable`, of [`PIECE`] bytes each,
/// all at once, by `ctx`, each into its own folder under `root`. Sessions are created faster
/// than bodies are stored, so the simple-only race is the one where simple uploads contend.
async fn race(s: &Services, ctx: &RequestContext, root: NodeId, resumable: bool) -> Outcome {
    let folders = folders(s, ctx, root).await;
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..EACH {
        let simple = contend(s.clone(), ctx.clone(), folders[2 * i], i, true);
        tasks.spawn(async move { (true, simple.await) });
        if resumable {
            let session = contend(s.clone(), ctx.clone(), folders[2 * i + 1], i, false);
            tasks.spawn(async move { (false, session.await) });
        }
    }
    let mut outcome = Outcome::default();
    while let Some(joined) = tasks.join_next().await {
        match joined.unwrap() {
            (_, true) => outcome.accepted += PIECE as u64,
            (true, false) => outcome.simple_refused += 1,
            (false, false) => outcome.resumable_refused += 1,
        }
    }
    outcome
}

/// The counters equal the recomputed sums: stored versions and open sessions.
async fn assert_exact(db: &TestDb, tenant: TenantId, who: &str) {
    let (stored, reserved): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COALESCE(sum(size), 0)::bigint FROM versions WHERE tenant_id = $1),
                (SELECT COALESCE(sum(length), 0)::bigint FROM uploads
                 WHERE tenant_id = $1 AND state IN ('active', 'committing'))",
    )
    .bind(tenant.as_uuid())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(tenant_bytes(db, tenant).await, (stored, reserved));
    assert_eq!(user_bytes(db, tenant, who).await, (stored, reserved));
}

/// Exactly the free space was accepted (each piece fits or not as a whole), never more, and
/// each kind that raced was refused at least once.
fn assert_raced(outcome: &Outcome, resumable: bool) {
    assert!(outcome.accepted <= FREE, "overshoot: {outcome:?}");
    assert_eq!(
        outcome.accepted, FREE,
        "the free space is used up: {outcome:?}"
    );
    assert!(outcome.simple_refused >= 1, "{outcome:?}");
    assert_eq!(outcome.resumable_refused >= 1, resumable, "{outcome:?}");
}

/// Signs alice in with `FREE` bytes left: as the tenant's limit, or as her cap.
async fn limited(db: &TestDb, s: &Services, cap: bool) -> (RequestContext, NodeId) {
    let (ctx, root) = sign_in(s, "alice").await;
    let free = i64::try_from(FREE).unwrap();
    if cap {
        let uow = PgUnitOfWork::new(db);
        let mut tx = uow.begin().await.unwrap();
        let admin = SubjectId::new("admin");
        tx.quotas()
            .set_cap(ctx.tenant, &ctx.subject, Some(FREE), &admin, AT)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    } else {
        sqlx::query("UPDATE tenant_quotas SET override_bytes = $1, override_reason = 'race'")
            .bind(free)
            .execute(db.pool())
            .await
            .unwrap();
    }
    (ctx, root)
}

async fn race_near_the_limit(cap: bool, resumable: bool) {
    let Some(db) = shard_db().await else { return };
    let s = services(&db);
    let (ctx, root) = limited(&db, &s, cap).await;

    let outcome = race(&s, &ctx, root, resumable).await;

    assert_raced(&outcome, resumable);
    assert_exact(&db, ctx.tenant, "alice").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_uploads_never_pass_the_tenant_limit() {
    race_near_the_limit(false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_uploads_never_pass_a_users_cap() {
    race_near_the_limit(true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_simple_uploads_never_pass_the_tenant_limit() {
    race_near_the_limit(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_simple_uploads_never_pass_a_users_cap() {
    race_near_the_limit(true, false).await;
}
