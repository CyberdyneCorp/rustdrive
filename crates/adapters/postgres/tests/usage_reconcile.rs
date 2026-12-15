//! The plan sync's and the reconcile's statements on PostgreSQL (quotas tasks 3.2 to 3.5):
//! the due listings and their residency filter, the plan cache writes, the corrections, the
//! snapshots, and a reconcile racing uploads (task 3.4).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;
mod usage_support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeClock, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{
    InitialPlan, SnapshotQuery, SyncedPlan, UsageDelta, UsageReconcileReader, UsageSnapshot,
};
use rustdrive_application::quota::{ReconcileSettings, UsageReconcile};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{self, CreateFolder};
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_application::{RequestContext, Services, Settings, UnitOfWork};
use rustdrive_domain::{
    LevelPolicy, NodeId, OrgId, PlanName, PlanStatus, Role, Scope, SubjectId, TenantId, Timestamp,
};
use rustdrive_postgres::{
    Database, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork, PgUsageReconcileReader,
};
use time::macros::{date, datetime};
use uuid::Uuid;

use moves_support::shard_db;

const AT: Timestamp = datetime!(2026-12-14 12:00 UTC);
const MINUTE: Duration = Duration::from_mins(1);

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
    let tenant = TenantId::from_uuid(id);
    let uow = PgUnitOfWork::new(db);
    let mut tx = uow.begin().await.unwrap();
    let plan = InitialPlan {
        plan: Some(PlanName::parse("free").unwrap()),
        limit_bytes: Some(1_000),
    };
    tx.quotas().init_tenant(tenant, &plan, AT).await.unwrap();
    tx.usage().init_tenant(tenant, false, AT).await.unwrap();
    tx.commit().await.unwrap();
    tenant
}

async fn set_residency(db: &Database, tenant: TenantId, state: &str) {
    sqlx::query("UPDATE tenant_residency SET state = $2 WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .bind(state)
        .execute(db.pool())
        .await
        .unwrap();
}

fn plan(name: &str) -> PlanName {
    PlanName::parse(name).unwrap()
}

#[tokio::test]
async fn the_plan_cache_writes_read_back_and_the_listings_skip_tenants_not_active_here() {
    let Some(db) = shard_db().await else { return };
    let (a, b, c) = (
        insert_tenant(&db, 1).await,
        insert_tenant(&db, 2).await,
        insert_tenant(&db, 3).await,
    );
    set_residency(&db, c, "fenced").await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let q = tx.quotas();

    // Never synced and without failures: due whatever the time.
    assert_eq!(q.sync_due(AT - MINUTE * 60, 10).await.unwrap(), [a, b]);
    let synced = SyncedPlan {
        plan: Some(plan("pro")),
        status: PlanStatus::Entitled,
        entitlement_id: Some("e-1".into()),
        entitlement_expires_at: Some(AT + MINUTE),
        limit_bytes: Some(5_000),
    };
    q.record_sync(a, &synced, AT).await.unwrap();
    q.record_sync_failure(b, "Pyloros answered 503", false, AT)
        .await
        .unwrap();
    q.record_sync_failure(b, "401", true, AT).await.unwrap();
    assert_eq!(
        q.sync_due(AT - MINUTE, 10).await.unwrap(),
        Vec::<TenantId>::new()
    );
    // Never synced first, then by the last write.
    assert_eq!(q.sync_due(AT, 10).await.unwrap(), [b, a]);
    assert_eq!(q.sync_due(AT, 1).await.unwrap(), [b]);

    let row = q.get(a).await.unwrap().unwrap();
    assert_eq!(row.plan, Some(plan("pro")));
    assert_eq!(row.plan_status, PlanStatus::Entitled);
    assert_eq!(row.plan_limit_bytes, Some(5_000));
    assert_eq!(row.entitlement_id.as_deref(), Some("e-1"));
    assert_eq!(row.synced_at, Some(AT));
    let row = q.get(b).await.unwrap().unwrap();
    assert_eq!(
        (row.sync_failures, row.plan_status),
        (2, PlanStatus::Unauthorized)
    );
    assert_eq!(row.sync_error.as_deref(), Some("401"));
    assert_eq!(row.plan, Some(plan("free")), "a failure keeps the plan");

    let operator = SubjectId::new("operator:cli");
    q.record_operator_plan(b, Some((&plan("team"), Some(AT))), &operator, AT)
        .await
        .unwrap();
    q.set_override(b, Some((7, "test")), &operator, AT)
        .await
        .unwrap();
    q.set_plan_limit(
        b,
        Some(&plan("team")),
        Some(9),
        Some(PlanStatus::Operator),
        AT,
    )
    .await
    .unwrap();
    let row = q.get(b).await.unwrap().unwrap();
    assert_eq!(row.operator_plan, Some(plan("team")));
    assert_eq!(row.operator_plan_expires_at, Some(AT));
    assert_eq!(
        (row.plan_limit_bytes, row.override_bytes),
        (Some(9), Some(7))
    );
    assert_eq!(row.effective_limit(), Some(7));
    q.set_override(b, None, &operator, AT).await.unwrap();
    q.record_operator_plan(b, None, &operator, AT)
        .await
        .unwrap();
    let row = q.get(b).await.unwrap().unwrap();
    assert_eq!((row.override_bytes, row.operator_plan), (None, None));

    let health = q.sync_health().await.unwrap();
    assert_eq!(health.tenants, 2, "the fenced tenant is not counted");
    assert_eq!(health.unknown_plan, 0);
    assert_eq!(health.oldest_sync, Some(AT));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn corrections_and_the_reconcile_listing() {
    let Some(db) = shard_db().await else { return };
    let (a, b, c) = (
        insert_tenant(&db, 1).await,
        insert_tenant(&db, 2).await,
        insert_tenant(&db, 3).await,
    );
    set_residency(&db, c, "importing").await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let alice = SubjectId::new("alice");

    assert_eq!(tx.usage().reconcile_due(AT, 0).await.unwrap(), [a, b]);
    let usage = tx
        .usage()
        .reconciled(
            a,
            UsageDelta {
                logical: 50,
                reserved: -3,
            },
            AT,
        )
        .await
        .unwrap();
    assert_eq!((usage.counters.logical, usage.counters.reserved), (50, 0));
    assert_eq!((usage.peak, usage.reconciled_at), (50, Some(AT)));
    assert_eq!(tx.usage().reconcile_due(AT, 5).await.unwrap(), [b, a]);
    assert_eq!(tx.usage().reconcile_due(AT - MINUTE, 5).await.unwrap(), [b]);

    let user = tx
        .usage()
        .correct_user(
            a,
            &alice,
            UsageDelta {
                logical: 50,
                reserved: 0,
            },
            AT,
        )
        .await
        .unwrap();
    assert_eq!(user.logical, 50);
    tx.usage()
        .correct_user(a, &SubjectId::new("ghost"), UsageDelta::default(), AT)
        .await
        .unwrap();
    assert_eq!(tx.usage().delete_idle_users(a).await.unwrap(), 1);
    tx.usage()
        .reconciled(
            a,
            UsageDelta {
                logical: -20,
                reserved: 0,
            },
            AT,
        )
        .await
        .unwrap();
    tx.usage().reset_peak(a).await.unwrap();
    assert_eq!(tx.usage().tenant(a).await.unwrap().unwrap().peak, 30);

    tx.commit().await.unwrap();
}

#[tokio::test]
async fn snapshots_insert_once_per_day_list_by_organization_and_prune() {
    let Some(db) = shard_db().await else { return };
    let (a, b) = (insert_tenant(&db, 1).await, insert_tenant(&db, 2).await);
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let snapshot = |day| UsageSnapshot {
        tenant: a,
        day,
        logical: 30,
        peak: 50,
        reserved: 0,
        physical: 25,
        versions: 2,
        plan: Some(plan("free")),
        limit: Some(1_000),
        taken_at: AT,
    };
    let snaps = tx.usage_snapshots();
    assert_eq!(snaps.latest_day(a).await.unwrap(), None);
    assert!(
        snaps
            .insert(&snapshot(date!(2026 - 12 - 13)))
            .await
            .unwrap()
    );
    assert!(
        !snaps
            .insert(&snapshot(date!(2026 - 12 - 13)))
            .await
            .unwrap(),
        "one per day"
    );
    assert!(
        snaps
            .insert(&snapshot(date!(2025 - 11 - 01)))
            .await
            .unwrap()
    );
    assert_eq!(
        snaps.latest_day(a).await.unwrap(),
        Some(date!(2026 - 12 - 13))
    );
    let all = SnapshotQuery {
        tenant: None,
        from: date!(2025 - 01 - 01),
        to: date!(2026 - 12 - 31),
    };
    let listed = snaps.list(&all).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].0, OrgId::new("org-1"));
    assert_eq!(listed[1].1, snapshot(date!(2026 - 12 - 13)));
    assert_eq!(snaps.prune(a, date!(2025 - 11 - 15)).await.unwrap(), 1);
    let only_b = SnapshotQuery {
        tenant: Some(b),
        ..all
    };
    assert_eq!(snaps.list(&only_b).await.unwrap(), Vec::new());
    tx.commit().await.unwrap();
}

// --- task 3.4: a reconcile racing uploads ------------------------------------------------------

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

/// A simple upload of `size` bytes into its own folder (folders serialize uploads).
async fn upload(s: Services, ctx: RequestContext, root: NodeId, i: usize) {
    let cmd = CreateFolder {
        parent: root,
        name: format!("f{i}"),
    };
    let folder = tree::create_folder(&s, &ctx, cmd).await.unwrap().id;
    let data = bytes::Bytes::from(vec![7; 1_000 + i]);
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(data)]));
    let cmd = SimpleUpload {
        target: target_from(Some(folder), Some(format!("u{i}")), None).unwrap(),
        mime_type: "application/octet-stream".into(),
        body,
    };
    simple_upload(&s, &ctx, cmd).await.unwrap();
}

/// Drift injected by hand on the tenant and on alice: the reconcile, run again and again while
/// twenty uploads commit, ends with the counters equal to the sums; the uploads all finish.
#[tokio::test]
async fn a_reconcile_racing_uploads_leaves_the_counters_exact() {
    let Some(db) = shard_db().await else { return };
    let s = services(&db);
    let (ctx, root) = sign_in(&s, "alice").await;
    upload(s.clone(), ctx.clone(), root, 100).await;
    sqlx::query(
        "UPDATE tenant_usage SET logical_bytes = logical_bytes + 12345 WHERE tenant_id = $1;",
    )
    .bind(ctx.tenant.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE user_usage SET logical_bytes = 0 WHERE tenant_id = $1")
        .bind(ctx.tenant.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    assert_ne!(usage_support::drift(&db.url).await, Vec::<String>::new());
    let reconcile = Arc::new(UsageReconcile::new(
        Arc::new(PgUnitOfWork::new(&db)),
        Arc::new(PgUsageReconcileReader::new(&db)),
        Arc::new(FakeClock::default()),
        LevelPolicy::default(),
        ReconcileSettings::default(),
    ));

    let mut uploads = tokio::task::JoinSet::new();
    for i in 0..20 {
        uploads.spawn(upload(s.clone(), ctx.clone(), root, i));
    }
    let racing = {
        let reconcile = reconcile.clone();
        let tenant = ctx.tenant;
        tokio::spawn(async move {
            for _ in 0..10 {
                reconcile.reconcile_tenant(tenant, false).await.unwrap();
            }
        })
    };
    let all = async {
        while let Some(done) = uploads.join_next().await {
            done.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(60), all)
        .await
        .expect("every upload finishes");
    racing.await.unwrap();
    // A last pass picks up whatever drift the race left between two snapshots (none
    // expected: each correction is the snapshot's own difference).
    reconcile.reconcile_tenant(ctx.tenant, false).await.unwrap();

    assert_eq!(usage_support::drift(&db.url).await, Vec::<String>::new());
}

/// The reconcile's read neither waits for nor blocks a writer: it completes while another
/// transaction holds the tenant's counter row and a user's row uncommitted.
#[tokio::test]
async fn the_reconcile_read_does_not_wait_on_an_open_charge() {
    let Some(db) = shard_db().await else { return };
    let tenant = insert_tenant(&db, 1).await;
    let uow = PgUnitOfWork::new(&db);
    let mut writer = uow.begin().await.unwrap();
    writer
        .usage()
        .apply(
            tenant,
            &SubjectId::new("alice"),
            UsageDelta {
                logical: 10,
                reserved: 0,
            },
            false,
            AT,
        )
        .await
        .unwrap();
    let reader = PgUsageReconcileReader::new(&db);

    let measured = tokio::time::timeout(
        Duration::from_secs(5),
        reader.measure(tenant, Duration::from_secs(5)),
    )
    .await
    .expect("the read does not wait on the open charge")
    .unwrap();

    assert_eq!(
        measured.tenant.counted.logical, 0,
        "the uncommitted charge is not seen"
    );
    writer.commit().await.unwrap();
    let measured = reader
        .measure(tenant, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(measured.tenant.counted.logical, 10);
    assert_eq!(measured.tenant.computed.logical, 0, "no version behind it");
}
