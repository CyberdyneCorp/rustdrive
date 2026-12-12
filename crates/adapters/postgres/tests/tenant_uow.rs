//! The tenant-bound unit of work (phase 8, W2-GATE: decisions T5, T13, T23) against
//! PostgreSQL: every transaction of `PgUnitOfWork::for_tenant` enters the shard's tenant gate,
//! the router retries a stale placement once on the shard that holds the tenant, and a pool
//! whose database is another shard's serves nothing.
//! A simple upload holds no gated transaction while it writes to the blob store (phase 9,
//! L16), so a move's fence gets the gate meanwhile.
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
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::blob_store::{
    BlobError, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo,
    UploadId as MultipartUploadId,
};
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tree_repo::ChildQuery;
use rustdrive_application::tenancy::{
    DirectoryCache, ROUTING_RETRIES, ShardServices, TenantPorts, TenantRouter, TenantServices,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{
    AppError, ErrorCode, HealthProbe, ReadConsistency, ReadTarget, RequestContext, Services,
    Settings, UnitOfWork,
};
use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState, Shard, ShardId};
use rustdrive_domain::{
    DriveRole, NodeId, NodeName, OrgId, Role, Scope, SubjectId, TenantId, UploadTarget,
};
use rustdrive_postgres::{
    Database, DbSettings, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork, ReplicaPool,
    ShardIdentity,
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

/// A fresh database name: a fixed prefix plus digits and underscores, so interpolating it into
/// SQL is safe.
fn fresh_name() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    format!(
        "rd_test_uow_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

/// Creates database `name` (`CREATE DATABASE {name} {suffix}`) and opens it.
async fn create_db(admin_url: &str, name: String, suffix: &str) -> TestDb {
    let mut admin = sqlx::PgConnection::connect(admin_url).await.unwrap();
    let sql = format!("CREATE DATABASE {name} {suffix}");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    TestDb {
        db: open(&url),
        url,
        admin_url: admin_url.to_owned(),
        name,
    }
}

fn open(url: &str) -> Database {
    Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: 8,
    })
    .unwrap()
}

/// A fresh database with every migration applied.
async fn migrated_db() -> Option<TestDb> {
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let db = create_db(&admin_url, fresh_name(), "").await;
    db.migrate().await.unwrap();
    Some(db)
}

/// A copy of every row of `origin`, as a move's copy leaves the target shard. Copying needs
/// `origin` without sessions, so its pool is closed and opened again: services built over
/// it before are unusable.
async fn fork(origin: &mut TestDb) -> TestDb {
    origin.db.pool().close().await;
    let template = format!("TEMPLATE {}", origin.name);
    let copy = create_db(&origin.admin_url, fresh_name(), &template).await;
    origin.db = open(&origin.url);
    copy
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
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        search: Arc::new(PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        settings: Settings::default(),
    }
}

/// Rebuilds the ports that read tenant rows over the tenant's unit of work, as the binary's
/// wiring does (`GatedPorts`): authorization and search then pass the gate and follow a retry.
#[derive(Debug)]
struct TenantReads;

impl TenantPorts for TenantReads {
    fn rebind(&self, services: &mut Services) {
        services.authz = Arc::new(PgAuthz::over(services.uow.clone()));
        services.search = Arc::new(PgSearchIndex::over(services.uow.clone()));
        services.relationships = Relationships::without_graph(services.uow.clone());
    }
}

/// Shard `id` over `db`, its transactions bound to each tenant through the gate.
fn gated_shard(id: &str, db: &Database) -> ShardServices {
    let binding = Arc::new(PgUnitOfWork::new(db));
    ShardServices::new(ShardId::parse(id).unwrap(), services(db), binding)
        .with_ports(Arc::new(TenantReads))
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
    member(tenant, "alice")
}

/// `subject`, a member of `tenant`'s organization.
fn member(tenant: TenantId, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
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
    let expect =
        |shard: &str| ShardIdentity::claimed(ShardId::parse(shard).unwrap(), Some(installation));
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
    let expected = ShardIdentity::claimed(ShardId::parse("s1").unwrap(), None);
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

/// A tenant moved from `s0` to `s1`: on the origin, alice's shared drive `team` with bob as a
/// member and folder `plans`; after the copy, bob was removed on `s1` and alice added folder
/// `after-move` there. Residency: `s1` active at epoch 2, the origin departed at epoch 1.
struct Moved {
    origin: TestDb,
    s1: TestDb,
    alice: RequestContext,
    bob: RequestContext,
    team_root: NodeId,
}

async fn moved_tenant() -> Option<Moved> {
    let mut origin = migrated_db().await?;
    let alice = sign_in(&origin).await;
    let bob = member(alice.tenant, "bob");
    let bound = gated_shard("s0", &origin).for_tenant(alice.tenant, PlacementEpoch::FIRST);
    let team = drives::create_shared_drive(&bound, &alice, "team".into());
    let team = team.await.unwrap().drive;
    let bob_id = bob.subject.clone();
    drives::put_member(&bound, &alice, team.id, bob_id, DriveRole::Member)
        .await
        .unwrap();
    create_folder(&bound, &alice, team.root, "plans").await;
    assert_eq!(list(&bound, &bob, team.root).await.unwrap(), 1);
    drop(bound);

    let s1 = fork(&mut origin).await;
    set_residency(&s1, alice.tenant, "active", 2).await;
    set_residency(&origin, alice.tenant, "departed", 1).await;
    sqlx::query("DELETE FROM drive_members WHERE tenant_id = $1 AND subject_id = 'bob'")
        .bind(alice.tenant.as_uuid())
        .execute(s1.pool())
        .await
        .unwrap();
    let on_s1 = gated_shard("s1", &s1).for_tenant(alice.tenant, PlacementEpoch(2));
    create_folder(&on_s1, &alice, team.root, "after-move").await;
    Some(Moved {
        origin,
        s1,
        alice,
        bob,
        team_root: team.root,
    })
}

async fn create_folder(services: &Services, ctx: &RequestContext, parent: NodeId, name: &str) {
    let cmd = tree::CreateFolder {
        parent,
        name: name.into(),
    };
    tree::create_folder(services, ctx, cmd).await.unwrap();
}

/// The tenant's services on a node whose placement cache still says `s0`, while the catalog
/// says `s1` at epoch 2; and that node's router.
async fn stale_services(
    s0: &Database,
    s1: &Database,
    tenant: TenantId,
) -> (TenantRouter, TenantServices) {
    let directory = Arc::new(FakeTenantDirectory::new(Arc::new(UuidV7Ids)));
    for id in ["s0", "s1"] {
        directory.add_shard(Shard::open(ShardId::parse(id).unwrap()));
    }
    directory.put_placement(placement(tenant, "s0", 1));
    let shards = [gated_shard("s0", s0), gated_shard("s1", s1)];
    let router = TenantRouter::cached(shards, DirectoryCache::new(directory.clone()));
    let services = router.services(tenant).await.unwrap();
    assert_eq!(services.shard().as_str(), "s0", "the cache says s0");
    directory.put_placement(placement(tenant, "s1", 2));
    (router, services)
}

/// The origin still holds the departed copy, in which bob is a member. The authorization
/// port reads through the tenant's unit of work, so its first read is refused on `s0` and
/// retried on `s1`: bob, removed there after the cutover, is denied, and alice's listing is
/// `s1`'s.
#[tokio::test]
async fn a_stale_placement_decides_access_on_the_tenants_shard_not_the_departed_copy() {
    let Some(moved) = moved_tenant().await else {
        return;
    };
    let tenant = moved.alice.tenant;
    let (_, as_bob) = stale_services(&moved.origin, &moved.s1, tenant).await;
    let err = list(&as_bob, &moved.bob, moved.team_root)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "revoked on s1");

    let (router, as_alice) = stale_services(&moved.origin, &moved.s1, tenant).await;
    let listed = list(&as_alice, &moved.alice, moved.team_root).await;
    assert_eq!(listed.unwrap(), 2, "served from s1");
    let again = router.services(tenant).await.unwrap();
    assert_eq!(again.shard().as_str(), "s1", "the stale entry was dropped");
}

/// The origin has purged the tenant: the first authorization read is refused there, not
/// answered with 404, so the listing is retried on `s1` and the cache follows.
#[tokio::test]
async fn a_stale_placement_on_a_purged_origin_is_served_from_the_tenants_shard() {
    let (Some(moved), Some(purged)) = (moved_tenant().await, migrated_db().await) else {
        return;
    };
    let tenant = moved.alice.tenant;
    set_residency(&purged, tenant, "departed", 1).await;
    let (router, services) = stale_services(&purged, &moved.s1, tenant).await;
    let listed = list(&services, &moved.alice, moved.team_root).await;
    assert_eq!(listed.unwrap(), 2, "served from s1");
    let again = router.services(tenant).await.unwrap();
    assert_eq!(again.shard().as_str(), "s1", "the stale entry was dropped");
}

/// `db` reading from a "replica" pool over `replica`'s database: a separate database, so its
/// residency rows can differ from the primary's as a lagging replica's do. Its sessions are
/// read-only, as a replica pool's always are.
fn with_replica(db: &Database, replica: &TestDb) -> Database {
    let settings = DbSettings {
        url: replica.url.clone(),
        max_connections: 2,
    };
    let pool = ReplicaPool::connect_lazy(&settings, std::time::Duration::ZERO).unwrap();
    db.clone().with_replica(pool)
}

fn reads(handle: &metrics_exporter_prometheus::PrometheusHandle, target: ReadTarget) -> u64 {
    let line = format!(
        "rustdrive_replica_reads_total{{target=\"{}\",shard=\"s0\"}} ",
        target.as_str()
    );
    handle
        .render()
        .lines()
        .find_map(|l| l.strip_prefix(&line).map(|v| v.parse().unwrap()))
        .unwrap_or(0)
}

/// The target of an `Eventual` read of `uow`, after reading the tenant's row through it.
async fn eventual_read(uow: &dyn UnitOfWork, tenant: TenantId) -> Result<ReadTarget, AppError> {
    let mut read = uow.begin_read(ReadConsistency::Eventual).await?;
    let found = read.repos().tenants().get(tenant).await.unwrap();
    assert_eq!(found.map(|t| t.id), Some(tenant));
    let target = read.target();
    read.finish().await.unwrap();
    Ok(target)
}

/// A tenant read enters the gate on the replica: it is served there while the replica holds
/// the tenant, goes to the primary (and is counted there) while the replica lacks or has not
/// replayed its residency, and is refused when neither holds the tenant.
#[tokio::test]
async fn a_replica_read_enters_the_gate_and_falls_back_to_the_primary() {
    let Some(mut primary) = migrated_db().await else {
        return;
    };
    let tenant = sign_in(&primary).await.tenant;
    let replica = fork(&mut primary).await;
    let db = with_replica(&primary, &replica);
    let bound = PgUnitOfWork::new(&db).for_tenant(tenant, PlacementEpoch::FIRST);
    let recorder = PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _local = metrics::set_default_local_recorder(&recorder);

    let target = eventual_read(&*bound, tenant).await.unwrap();
    assert_eq!(target, ReadTarget::Replica, "active on both");
    assert_eq!(reads(&handle, ReadTarget::Replica), 1);

    sqlx::query("DELETE FROM tenant_residency WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .execute(replica.pool())
        .await
        .unwrap();
    let target = eventual_read(&*bound, tenant).await.unwrap();
    assert_eq!(target, ReadTarget::Primary, "the replica lacks the row");
    set_residency(&replica, tenant, "departed", 1).await;
    let target = eventual_read(&*bound, tenant).await.unwrap();
    assert_eq!(target, ReadTarget::Primary, "departed on the replica only");
    assert_eq!(
        (
            reads(&handle, ReadTarget::Replica),
            reads(&handle, ReadTarget::Primary)
        ),
        (1, 2),
        "each read counted once, where it was served"
    );

    set_residency(&primary, tenant, "departed", 1).await;
    let err = eventual_read(&*bound, tenant).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::TenantNotHere);
    let consistent = bound.begin_read(ReadConsistency::Primary).await;
    assert_eq!(consistent.err().unwrap().code(), ErrorCode::TenantNotHere);
}

// --- uploads never hold the gate across the blob store (phase 9, L16) -------------------------

/// The fake blob store, trying a move's fence lock on the tenant's gate during every put and
/// copy and every staged part: exclusive, in a transaction, under a short `lock_timeout`, as
/// the fence takes it.
#[derive(Debug)]
struct FenceProbe {
    inner: FakeBlobStore,
    pool: sqlx::PgPool,
    tenant: Uuid,
    /// Each probed call and whether the fence got the gate during it.
    granted: std::sync::Mutex<Vec<(&'static str, bool)>>,
}

impl FenceProbe {
    async fn probe(&self, call: &'static str) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SET LOCAL lock_timeout = '300ms'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let fence = sqlx::query("SELECT pg_advisory_xact_lock($1, rustdrive_tenant_lock_key($2))")
            .bind(0x5244_0005_i32)
            .bind(self.tenant)
            .execute(&mut *tx)
            .await;
        tx.rollback().await.unwrap();
        self.granted.lock().unwrap().push((call, fence.is_ok()));
    }
}

#[async_trait::async_trait]
impl BlobStore for FenceProbe {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        self.probe("put").await;
        self.inner.put(key, body, len).await
    }
    async fn get(&self, key: &str) -> Result<ByteStream, BlobError> {
        self.inner.get(key).await
    }
    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        self.inner.get_range(key, range).await
    }
    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError> {
        self.inner.head(key).await
    }
    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.inner.delete(key).await
    }
    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        self.inner.list_prefix(prefix, next, limit).await
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        self.probe("copy").await;
        self.inner.copy(from, to).await
    }
    async fn create_multipart(&self, key: &str) -> Result<MultipartUploadId, BlobError> {
        self.inner.create_multipart(key).await
    }
    async fn upload_part(
        &self,
        key: &str,
        upload: &MultipartUploadId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        self.probe("upload_part").await;
        self.inner.upload_part(key, upload, number, body, len).await
    }
    async fn complete_multipart(
        &self,
        key: &str,
        upload: &MultipartUploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        self.inner.complete_multipart(key, upload, parts).await
    }
    async fn abort_multipart(
        &self,
        key: &str,
        upload: &MultipartUploadId,
    ) -> Result<(), BlobError> {
        self.inner.abort_multipart(key, upload).await
    }
}

/// Regression (task 8.4): a simple upload staged and copied its content inside its gated
/// transaction, so under load an online move's fence never got the tenant's gate.
#[tokio::test]
async fn a_fence_gets_the_gate_while_a_simple_upload_writes_to_the_blob_store() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let bound = gated_shard("s0", &db).for_tenant(ctx.tenant, PlacementEpoch::FIRST);
    let probe = Arc::new(FenceProbe {
        inner: FakeBlobStore::default(),
        pool: db.pool().clone(),
        tenant: ctx.tenant.as_uuid(),
        granted: std::sync::Mutex::new(Vec::new()),
    });
    let mut s = Services::clone(&bound);
    s.blobs = probe.clone();
    let parent = home(&s, &ctx).await;

    for name in ["first", "second"] {
        let body: ByteStream = Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(
            b"the same content",
        ))]));
        let cmd = SimpleUpload {
            target: UploadTarget::NewFile {
                parent,
                name: NodeName::parse(name).unwrap(),
            },
            mime_type: "text/plain".into(),
            body,
        };
        simple_upload(&s, &ctx, cmd).await.unwrap();
    }

    let granted = probe.granted.lock().unwrap().clone();
    assert_eq!(
        granted,
        vec![("upload_part", true), ("copy", true)],
        "the second upload dedups and writes nothing"
    );
}

// --- large deletes never hold the gate for their whole run (phase 9, L16, task 8.5) ------------

/// Subfolders of [`large_trash`]'s folder, and folders in each: 5,000 nodes below it.
const SUBFOLDERS: i64 = 50;
const PER_SUBFOLDER: i64 = 99;

/// Seeds `count` folders in each node of `tenant` that `parents` selects (`$2` is `big`).
async fn seed_folders(db: &Database, tenant: TenantId, big: NodeId, parents: &str, count: i64) {
    let sql = format!(
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, \
         created_by) \
         SELECT tenant_id, child, drive_id, id, 'folder', 'n' || i, \
                path || text2ltree(replace(child::text, '-', '')), depth + 1, 'alice' \
         FROM (SELECT p.*, gen_random_uuid() AS child, i \
               FROM nodes p CROSS JOIN generate_series(1, {count}) i \
               WHERE p.tenant_id = $1 AND {parents}) seeded"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.as_uuid())
        .bind(big.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
}

/// Folder `big` in the caller's home with [`SUBFOLDERS`] folders of [`PER_SUBFOLDER`] folders
/// each, trashed by the caller. Returns it and its node count.
async fn large_trash(s: &Services, ctx: &RequestContext, db: &Database) -> (NodeId, i64) {
    let cmd = tree::CreateFolder {
        parent: home(s, ctx).await,
        name: "big".into(),
    };
    let big = tree::create_folder(s, ctx, cmd).await.unwrap().id;
    seed_folders(db, ctx.tenant, big, "p.id = $2", SUBFOLDERS).await;
    seed_folders(db, ctx.tenant, big, "p.parent_id = $2", PER_SUBFOLDER).await;
    tree::trash_node(s, ctx, big).await.unwrap();
    (big, 1 + SUBFOLDERS * (1 + PER_SUBFOLDER))
}

/// The two large-delete tests run one at a time: each keeps a shard busy deleting 5,000 nodes,
/// and on a small CI runner running both at once slows each part of the other.
static LARGE_DELETES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Takes the fence's lock on `tenant`'s gate over and over until `work` ends, as the online
/// fence does (L16, `move.online` defaults): an attempt waits up to `fence_lock_attempts`
/// times `fence_lock_timeout` (3 x 500 ms) for the exclusive lock, in a transaction, and holds
/// it 20 ms when granted. Returns, per attempt, whether it was granted within those waits and
/// how many nodes of `big`'s trash were left then.
async fn fence_during<T>(
    pool: &sqlx::PgPool,
    tenant: TenantId,
    big: NodeId,
    work: &tokio::task::JoinHandle<T>,
) -> Vec<(bool, i64)> {
    let online = rustdrive_application::tenancy::moves::OnlineSettings::default();
    let lock_timeout = format!(
        "SET LOCAL lock_timeout = '{}ms'",
        online.fence_lock_timeout.as_millis()
    );
    let mut attempts = Vec::new();
    while !work.is_finished() {
        let mut granted = None;
        for _ in 0..online.fence_lock_attempts {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(lock_timeout.clone()))
                .execute(&mut *tx)
                .await
                .unwrap();
            let fence =
                sqlx::query("SELECT pg_advisory_xact_lock($1, rustdrive_tenant_lock_key($2))")
                    .bind(0x5244_0005_i32)
                    .bind(tenant.as_uuid())
                    .execute(&mut *tx)
                    .await;
            if fence.is_ok() {
                let left: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM nodes WHERE tenant_id = $1 AND trash_root_id = $2",
                )
                .bind(tenant.as_uuid())
                .bind(big.as_uuid())
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                granted = Some(left);
            }
            tx.rollback().await.unwrap();
            if granted.is_some() {
                break;
            }
        }
        attempts.push((granted.is_some(), granted.unwrap_or(-1)));
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    attempts
}

/// Every fence attempt got the gate within its waits, and at least one did while part of the
/// trash was gone and part was left. The second holds only if the delete commits in parts (one
/// transaction shows all of the trash or none of it), so it does not depend on the runner's
/// speed; the first is the fence's budget.
fn assert_fenced_midway(attempts: &[(bool, i64)], total: i64) {
    let refused = attempts.iter().filter(|(granted, _)| !granted).count();
    assert_eq!(refused, 0, "fence attempts refused: {attempts:?}");
    assert!(
        attempts.iter().any(|(_, left)| 0 < *left && *left < total),
        "no attempt while the delete ran: {attempts:?}"
    );
}

/// Regression (task 8.5): the trash purge deleted an expired folder with its whole subtree in
/// one gated transaction, so a fence waited for all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fence_gets_the_gate_while_a_large_trash_is_purged() {
    use rustdrive_application::fakes::FakeSingletonLock;
    use rustdrive_application::jobs::{SingletonRunner, Step};
    use rustdrive_application::usecases::tree::TrashPurge;

    let _serial = LARGE_DELETES.lock().await;

    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let bound = gated_shard("s0", &db).for_tenant(ctx.tenant, PlacementEpoch::FIRST);
    let (big, total) = large_trash(&bound, &ctx, &db).await;
    let clock = Arc::new(FakeClock::default());
    clock.advance(std::time::Duration::from_hours(24 * 31));
    let purge = TrashPurge::new(
        Arc::new(PgUnitOfWork::new(&db)),
        clock,
        bound.settings.trash_retention,
    );
    let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), Arc::new(purge));

    let work = tokio::spawn(async move { runner.step().await.unwrap() });
    let attempts = fence_during(db.pool(), ctx.tenant, big, &work).await;

    assert_eq!(work.await.unwrap(), Step::Ran);
    assert_eq!(
        folders(&db, ctx.tenant).await,
        1,
        "only the home folder is left"
    );
    assert_fenced_midway(&attempts, total);
}

/// Regression (task 8.5): emptying the trash deleted every trashed item with its subtree in
/// one gated transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fence_gets_the_gate_while_a_large_trash_is_emptied() {
    let _serial = LARGE_DELETES.lock().await;
    let Some(db) = migrated_db().await else {
        return;
    };
    let ctx = sign_in(&db).await;
    let bound = gated_shard("s0", &db).for_tenant(ctx.tenant, PlacementEpoch::FIRST);
    let (big, total) = large_trash(&bound, &ctx, &db).await;
    let drive = drives::list_drives(&bound, &ctx).await.unwrap()[0].drive.id;
    let s = Services::clone(&bound);
    let caller = ctx.clone();

    let work = tokio::spawn(async move { tree::empty_trash(&s, &caller, drive).await.unwrap() });
    let attempts = fence_during(db.pool(), ctx.tenant, big, &work).await;

    assert_eq!(work.await.unwrap(), 1);
    assert_eq!(
        folders(&db, ctx.tenant).await,
        1,
        "only the home folder is left"
    );
    assert_fenced_midway(&attempts, total);
}
