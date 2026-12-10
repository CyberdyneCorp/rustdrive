//! The tenant-bound unit of work (phase 8, W2-GATE: decisions T5, T13, T23) against
//! PostgreSQL: every transaction of `PgUnitOfWork::for_tenant` enters the shard's tenant gate,
//! the router retries a stale placement once on the shard that holds the tenant, and a pool
//! whose database is another shard's serves nothing.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases); skipped otherwise.
//! Each test runs in fresh databases, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use metrics_exporter_prometheus::PrometheusBuilder;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeClock, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tree_repo::ChildQuery;
use rustdrive_application::tenancy::{
    DirectoryCache, ROUTING_RETRIES, ShardServices, TenantRouter, TenantServices,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{
    AppError, ErrorCode, HealthProbe, ReadConsistency, RequestContext, Services, Settings,
    UnitOfWork,
};
use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState, Shard, ShardId};
use rustdrive_domain::{NodeId, OrgId, Role, Scope, SubjectId, TenantId};
use rustdrive_postgres::{
    Database, DbSettings, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork, ShardIdentity,
};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    url: String,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
    }
}

impl Drop for TestDb {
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

/// A fresh database with every migration applied.
async fn migrated_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_uow_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    let db = Database::connect_lazy(&DbSettings {
        url: url.clone(),
        max_connections: 8,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        url,
        admin_url,
        name,
    })
}

/// The use cases' ports over `db`, with fakes for everything outside PostgreSQL.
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
        search: Arc::new(PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        settings: Settings::default(),
    }
}

/// Shard `id` over `db`, its transactions bound to each tenant through the gate.
fn gated_shard(id: &str, db: &Database) -> ShardServices {
    let binding = Arc::new(PgUnitOfWork::new(db));
    ShardServices::new(ShardId::parse(id).unwrap(), services(db), binding)
}

/// Provisions organization `acme` on `db` (shard-wide, as the authenticator does) and signs
/// `alice` in: the tenant is resident (`active`, epoch 1) from its creation.
async fn sign_in(db: &Database) -> RequestContext {
    let provisioner = Provisioner::new(&services(db), KmsKeyId("test-master".into()));
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new("alice"),
        roles: roles.clone(),
    };
    let tenant = provisioner.resolve(&caller).await.unwrap();
    RequestContext {
        tenant,
        subject: SubjectId::new("alice"),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    }
}

async fn set_residency(db: &Database, tenant: TenantId, state: &str, epoch: i64) {
    sqlx::query(
        "INSERT INTO tenant_residency (tenant_id, state, epoch) VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id) DO UPDATE SET state = $2, epoch = $3, changed_at = now()",
    )
    .bind(tenant.as_uuid())
    .bind(state)
    .bind(epoch)
    .execute(db.pool())
    .await
    .unwrap();
}

/// The caller's personal drive's root folder.
async fn home(services: &Services, ctx: &RequestContext) -> NodeId {
    let drives = drives::list_drives(services, ctx).await.unwrap();
    drives[0].drive.root
}

async fn list(
    services: &Services,
    ctx: &RequestContext,
    parent: NodeId,
) -> Result<usize, AppError> {
    let cmd = tree::ListChildren {
        parent,
        query: ChildQuery::default(),
        page: PageRequest::first(50),
    };
    Ok(tree::list_children(services, ctx, cmd).await?.items.len())
}

async fn create(services: &Services, ctx: &RequestContext, parent: NodeId, name: &str) -> AppError {
    let cmd = tree::CreateFolder {
        parent,
        name: name.into(),
    };
    tree::create_folder(services, ctx, cmd)
        .await
        .expect_err("refused")
}

async fn folders(db: &Database, tenant: TenantId) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM nodes WHERE tenant_id = $1 AND kind = 'folder'")
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// The error a transaction of `uow` begins with.
async fn refused(uow: &dyn UnitOfWork) -> AppError {
    uow.begin().await.err().expect("refused")
}

#[tokio::test]
async fn an_active_tenant_reads_and_writes_and_a_fenced_one_only_reads() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let shard = gated_shard("s0", &db);
    let bound = shard.for_tenant(ctx.tenant, PlacementEpoch::FIRST);
    let root = home(&bound, &ctx).await;
    let cmd = tree::CreateFolder {
        parent: root,
        name: "reports".into(),
    };
    tree::create_folder(&bound, &ctx, cmd).await.unwrap();
    assert_eq!(list(&bound, &ctx, root).await.unwrap(), 1);
    let before = folders(&db, ctx.tenant).await;

    set_residency(&db, ctx.tenant, "fenced", 1).await;
    assert_eq!(list(&bound, &ctx, root).await.unwrap(), 1, "reads proceed");
    let err = create(&bound, &ctx, root, "drafts").await;
    assert_eq!(err.code(), ErrorCode::TenantMoving);
    assert!(err.retry_after().is_some());
    assert_eq!(
        folders(&db, ctx.tenant).await,
        before,
        "nothing was written"
    );

    set_residency(&db, ctx.tenant, "active", 1).await;
    let cmd = tree::CreateFolder {
        parent: root,
        name: "drafts".into(),
    };
    tree::create_folder(&bound, &ctx, cmd).await.unwrap();
}

#[tokio::test]
async fn an_importing_departed_or_unknown_tenant_is_refused() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let shard = gated_shard("s0", &db);
    let bound = shard.for_tenant(ctx.tenant, PlacementEpoch::FIRST);
    let root = home(&bound, &ctx).await;
    for state in ["importing", "departed"] {
        set_residency(&db, ctx.tenant, state, 1).await;
        let err = list(&bound, &ctx, root).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::TenantNotHere, "{state}");
        assert_eq!(err.code().client_facing(), ErrorCode::ShardUnavailable);
        let err = create(&bound, &ctx, root, "x").await;
        assert_eq!(err.code(), ErrorCode::TenantNotHere, "{state}");
        let read = bound.uow.begin_read(ReadConsistency::Eventual).await;
        assert_eq!(read.err().unwrap().code(), ErrorCode::TenantNotHere);
    }
    let stranger = shard.for_tenant(TenantId::from_uuid(Uuid::new_v4()), PlacementEpoch::FIRST);
    assert_eq!(
        refused(&*stranger.uow).await.code(),
        ErrorCode::TenantNotHere
    );
}

#[tokio::test]
async fn a_placement_epoch_newer_than_the_shards_is_refused() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let uow = PgUnitOfWork::new(&db);
    set_residency(&db, ctx.tenant, "active", 2).await;
    for epoch in [1, 2] {
        let tx = uow
            .for_tenant(ctx.tenant, PlacementEpoch(epoch))
            .begin()
            .await;
        tx.unwrap().rollback().await.unwrap();
    }
    let ahead = uow.for_tenant(ctx.tenant, PlacementEpoch(3));
    assert_eq!(refused(&*ahead).await.code(), ErrorCode::TenantNotHere);
}

/// A refused begin leaves the connection clean for the next borrower: no transaction left
/// open, no tenant set.
#[tokio::test]
async fn a_refused_begin_leaves_no_transaction_open() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let single = Database::connect_lazy(&DbSettings {
        url: db.url.clone(),
        max_connections: 1,
    })
    .unwrap();
    let uow = PgUnitOfWork::new(&single);
    let stranger = uow.for_tenant(TenantId::from_uuid(Uuid::new_v4()), PlacementEpoch::FIRST);
    for _ in 0..3 {
        assert_eq!(refused(&*stranger).await.code(), ErrorCode::TenantNotHere);
    }
    let mut conn = single.pool().acquire().await.unwrap();
    let state: Option<String> =
        sqlx::query_scalar("SELECT current_setting('rustdrive.tenant', true)")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert!(
        state.as_deref().is_none_or(str::is_empty),
        "outside any gate: {state:?}"
    );
    // A savepoint outside a transaction block is refused with 25P01.
    let savepoint = sqlx::raw_sql("SAVEPOINT probe").execute(&mut *conn).await;
    let code = match savepoint {
        Err(sqlx::Error::Database(db)) => db.code().map(std::borrow::Cow::into_owned),
        other => panic!("inside a leftover transaction: {other:?}"),
    };
    assert_eq!(code.as_deref(), Some("25P01"));
    drop(conn);
    let bound = uow.for_tenant(ctx.tenant, PlacementEpoch::FIRST);
    bound.begin().await.unwrap().commit().await.unwrap();
}

fn placement(tenant: TenantId, on: &str, epoch: i64) -> Placement {
    Placement {
        tenant,
        org: OrgId::new("acme"),
        short_id: rustdrive_domain::shard::short_id_for(tenant),
        shard: ShardId::parse(on).unwrap(),
        epoch: PlacementEpoch(epoch),
        state: PlacementState::Active,
    }
}

/// The tenant moved from `s0` to `s1`; the node's cache still says `s0`. `s0`'s gate refuses,
/// the router reads the placement again and the listing is served from `s1`, once.
#[tokio::test]
async fn a_stale_placement_is_retried_once_and_served_from_the_tenants_shard() {
    let (Some(s0), Some(s1)) = (migrated_db().await, migrated_db().await) else {
        return;
    };
    let ctx = sign_in(&s1).await;
    set_residency(&s1, ctx.tenant, "active", 2).await;
    set_residency(&s0, ctx.tenant, "departed", 1).await;
    let directory = Arc::new(FakeTenantDirectory::new(Arc::new(UuidV7Ids)));
    for id in ["s0", "s1"] {
        directory.add_shard(Shard::open(ShardId::parse(id).unwrap()));
    }
    directory.put_placement(placement(ctx.tenant, "s0", 1));
    let shards = [gated_shard("s0", &s0), gated_shard("s1", &s1)];
    let router = TenantRouter::cached(shards, DirectoryCache::new(directory.clone()));
    let services: TenantServices = router.services(ctx.tenant).await.unwrap();
    assert_eq!(services.shard().as_str(), "s0", "the cache says s0");
    directory.put_placement(placement(ctx.tenant, "s1", 2));

    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let mut read = {
        let _guard = metrics::set_default_local_recorder(&recorder);
        services
            .uow
            .begin_read(ReadConsistency::Eventual)
            .await
            .unwrap()
    };
    // Only `s1` has the tenant's row: `s0` holds nothing but its departed residency.
    let found = read.repos().tenants().get(ctx.tenant).await.unwrap();
    assert_eq!(found.map(|t| t.id), Some(ctx.tenant), "served by s1");
    read.finish().await.unwrap();
    let retries = handle.render().lines().find_map(|line| {
        line.strip_prefix(&format!("{ROUTING_RETRIES} "))
            .map(str::to_owned)
    });
    assert_eq!(retries.as_deref(), Some("1"));
    let mut tx = services.uow.begin().await.unwrap();
    assert!(
        tx.tenants().get(ctx.tenant).await.unwrap().is_some(),
        "s1 again"
    );
    tx.rollback().await.unwrap();
    let again = router.services(ctx.tenant).await.unwrap();
    assert_eq!(again.shard().as_str(), "s1", "the stale entry was dropped");
}

/// The configured URL of `s1` points at `s0`'s database: no connection is admitted, every
/// transaction fails with `shard_unavailable`, and the probe names both shards.
#[tokio::test]
async fn a_shard_url_pointing_at_another_shards_database_serves_nothing() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let installation = Uuid::new_v4();
    sqlx::query("SELECT rustdrive_claim_shard_identity('s0', $1)")
        .bind(installation)
        .execute(db.pool())
        .await
        .unwrap();
    let settings = DbSettings {
        url: db.url.clone(),
        max_connections: 2,
    };
    let expect = |shard: &str| ShardIdentity {
        shard: ShardId::parse(shard).unwrap(),
        installation: Some(installation),
    };
    let wrong = Database::connect_shard_lazy(&settings, expect("s1")).unwrap();
    let problem = wrong.check().await.unwrap_err().0;
    assert!(problem.contains("expected shard s1"), "{problem}");
    assert!(problem.contains("found shard s0"), "{problem}");
    let shard = gated_shard("s1", &wrong);
    let tenant = sign_in(&db).await.tenant;
    for uow in [
        shard.for_tenant(tenant, PlacementEpoch::FIRST).uow.clone(),
        Arc::new(PgUnitOfWork::new(&wrong)),
    ] {
        assert_eq!(refused(&*uow).await.code(), ErrorCode::ShardUnavailable);
    }
    assert_eq!(wrong.pool().size(), 0, "no connection was admitted");

    let right = Database::connect_shard_lazy(&settings, expect("s0")).unwrap();
    right.check().await.unwrap();
    let bound = PgUnitOfWork::new(&right).for_tenant(tenant, PlacementEpoch::FIRST);
    bound.begin().await.unwrap().rollback().await.unwrap();
    assert_eq!(right.shard().as_str(), "s0");
}

/// A database that claimed no identity is no configured shard. The pool's own check finds
/// it on the first connection, before any probe ran: that transaction waits out the acquire
/// timeout, later ones fail at once.
#[tokio::test]
async fn a_database_that_claimed_no_identity_is_no_configured_shard() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let settings = DbSettings {
        url: db.url.clone(),
        max_connections: 2,
    };
    let expected = ShardIdentity {
        shard: ShardId::parse("s1").unwrap(),
        installation: None,
    };
    let unclaimed = Database::connect_shard_lazy(&settings, expected).unwrap();
    let uow = PgUnitOfWork::new(&unclaimed);
    assert_eq!(refused(&uow).await.code(), ErrorCode::Unavailable);
    let started = std::time::Instant::now();
    assert_eq!(refused(&uow).await.code(), ErrorCode::ShardUnavailable);
    assert!(started.elapsed() < std::time::Duration::from_millis(100));
    let problem = unclaimed.check().await.unwrap_err().0;
    assert!(problem.contains("found no identity"), "{problem}");
    assert_eq!(unclaimed.pool().size(), 0, "no connection was admitted");
}
