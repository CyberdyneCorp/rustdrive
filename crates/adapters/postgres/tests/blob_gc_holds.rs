//! Blob GC holds over Postgres (phase 7, streams.md S11, tasks 2.2 and 2.7): site snapshots,
//! pins in `pinning`, archives in `pending` and building sites keep an unreferenced blob past
//! the grace period, while finished pins and archives do not; a deleted file of a published
//! Rustdrive-target site is still served after a sweep; skips count per source.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards (pass or fail).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::content::gc::{
    BlobGc, BlobHolds, GcDeps, GcMode, GcSettings, HoldSource, register_metrics,
};
use rustdrive_application::fakes::{
    FakeAuditLog, FakeBlobStore, FakeClock, FakeHooks, FakeKms, FakeWorld,
};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::sites::serve::{Resolved, SiteServer};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::delete_node;
use rustdrive_application::usecases::upload::{SimpleUpload, Uploaded, simple_upload};
use rustdrive_application::{BlobStore, ErrorCode, RequestContext, Services, Settings, UnitOfWork};
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekVersion, NodeId, NodeName, OrgId, Role, Scope, Site,
    SiteId, SitePath, SiteSlug, SiteSnapshot, SiteState, SiteTarget, SnapshotFile, SnapshotId,
    SubjectId, TenantId, UploadTarget,
};
use rustdrive_postgres::{
    Database, DbSettings, PgAuthz, PgBlobHolds, PgRateLimiter, PgSearchIndex, PgUnitOfWork,
};
use sqlx::Connection;
use sqlx::types::time::OffsetDateTime;
use uuid::Uuid;

const DAY: Duration = Duration::from_hours(24);
const CID: &str = "bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi";
const ITEM: &str = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";

/// A fresh migrated database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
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

async fn fresh_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_gc_holds_{}_{}_{}",
        OffsetDateTime::now_utc().unix_timestamp_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 6,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

/// A local Prometheus recorder for this test's thread (tokio tests run on one thread).
fn recorder() -> (metrics::LocalRecorderGuard<'static>, PrometheusHandle) {
    let recorder = Box::leak(Box::new(PrometheusBuilder::new().build_recorder()));
    let handle = recorder.handle();
    let guard = metrics::set_default_local_recorder(recorder);
    register_metrics();
    (guard, handle)
}

fn held_total(handle: &PrometheusHandle, source: HoldSource) -> f64 {
    let series = format!("rustdrive_gc_held_total{{source=\"{}\"}} ", source.as_str());
    let rendered = handle.render();
    let line = rendered.lines().find(|l| l.starts_with(&series)).unwrap();
    line[series.len()..].parse().unwrap()
}

/// Enforcing GC over `uow` and `store`, with the Postgres holds and a clock a grace period
/// (7 days) and a day past the real time, so blobs marked now are due.
fn enforcing(uow: Arc<dyn UnitOfWork>, store: Arc<FakeBlobStore>, mode: GcMode) -> BlobGc {
    let clock = FakeClock::default();
    clock.set(OffsetDateTime::now_utc() + 8 * DAY);
    BlobGc::new(GcDeps {
        uow,
        store,
        clock: Arc::new(clock),
        holds: Arc::new(PgBlobHolds),
        settings: GcSettings {
            mode,
            ..GcSettings::default()
        },
    })
}

// --- a published site keeps a deleted file's blob --------------------------------------------

struct World {
    db: TestDb,
    services: Services,
    store: Arc<FakeBlobStore>,
    ctx: RequestContext,
    root: NodeId,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let store = Arc::new(FakeBlobStore::default());
    let services = Services {
        uow: Arc::new(PgUnitOfWork::new(&db.db)),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: store.clone(),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(&db.db))),
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let ctx = sign_in(&services, "alice").await;
    let root = drives::list_drives(&services, &ctx).await.unwrap()[0]
        .drive
        .root;
    Some(World {
        db,
        services,
        store,
        ctx,
        root,
    })
}

async fn sign_in(services: &Services, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let tenant = Provisioner::new(services, KmsKeyId("test-master".into()))
        .resolve(&caller)
        .await
        .unwrap();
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

impl World {
    async fn upload(&self, name: &str, content: &'static [u8]) -> Uploaded {
        let upload = SimpleUpload {
            target: UploadTarget::NewFile {
                parent: self.root,
                name: NodeName::parse(name).unwrap(),
            },
            mime_type: "text/html".into(),
            body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(content))])),
        };
        simple_upload(&self.services, &self.ctx, upload)
            .await
            .unwrap()
    }

    /// Publishes `file` at `index.html` as the Rustdrive-target site `blog`.
    async fn publish(&self, file: &Uploaded) {
        let tenant = self.ctx.tenant;
        let snapshot = SnapshotId::from_uuid(Uuid::now_v7());
        let site = Site {
            id: SiteId::from_uuid(Uuid::now_v7()),
            tenant,
            folder: self.root,
            slug: SiteSlug::parse("blog", &[]).unwrap(),
            target: SiteTarget::Rustdrive,
            state: SiteState::Published,
            current_snapshot: Some(snapshot),
            spa_fallback: false,
            listings: false,
            csp: None,
            custom_domain: None,
            sealed_ipns_key: None,
            ipns_kek_version: None,
            ipns_name: None,
            ipfs_root_cid: None,
            arweave_manifest_id: None,
            arns_name: None,
            published_by: self.ctx.subject.clone(),
            published_at: OffsetDateTime::now_utc(),
            unpublished_at: None,
        };
        let files = [SnapshotFile {
            tenant,
            snapshot,
            path: SitePath::from_request("/index.html").unwrap(),
            node: file.node.id,
            version: file.version.id,
            blob: file.version.blob,
            size: file.version.size,
            mime_type: "text/html".into(),
        }];
        let row = SiteSnapshot {
            id: snapshot,
            tenant,
            site: site.id,
            file_count: 1,
            total_bytes: file.version.size,
            created_by: self.ctx.subject.clone(),
            created_at: OffsetDateTime::now_utc(),
        };
        let mut tx = self.services.uow.begin().await.unwrap();
        tx.sites().insert(&site).await.unwrap();
        tx.site_snapshots().insert(&row, &files).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn blob(&self, id: BlobId) -> Option<Blob> {
        let mut tx = self.services.uow.begin().await.unwrap();
        tx.blobs().get(self.ctx.tenant, id).await.unwrap()
    }

    /// The plaintext the `sites` role serves at `path` of site `blog`.
    async fn served(&self, path: &str) -> Vec<u8> {
        let server = SiteServer::from_services(&self.services, Duration::ZERO);
        let resolved = server.resolve("blog", path).await.unwrap();
        let Resolved::File(file) = resolved.resolved else {
            panic!("{path} is not a file");
        };
        let (_, body) = server.open(&file, None).await.unwrap();
        let chunks: Vec<Bytes> = body.try_collect().await.unwrap();
        chunks.concat()
    }
}

#[tokio::test]
async fn a_published_snapshot_keeps_a_deleted_files_blob_and_the_site_still_serves_it() {
    let Some(w) = world().await else {
        return;
    };
    let (_guard, metrics) = recorder();
    let page = w.upload("index.html", b"<h1>still here</h1>").await;
    let other = w.upload("draft.html", b"<h1>gone</h1>").await;
    w.publish(&page).await;
    delete_node(&w.services, &w.ctx, page.node.id)
        .await
        .unwrap();
    delete_node(&w.services, &w.ctx, other.node.id)
        .await
        .unwrap();
    for blob in [page.version.blob, other.version.blob] {
        assert_eq!(w.blob(blob).await.unwrap().refcount, 0);
    }

    let gc = enforcing(w.services.uow.clone(), w.store.clone(), GcMode::Enforce);
    let report = gc.run_once().await.unwrap();

    assert_eq!((report.candidates, report.held), (2, 1));
    assert_eq!((report.collected, report.deleted_objects), (1, 1));
    let kept = w.blob(page.version.blob).await.unwrap();
    assert_eq!(kept.state, BlobState::Active);
    assert!(w.store.object(&kept.object_key).is_some());
    assert!(
        w.blob(other.version.blob).await.is_none(),
        "unheld: collected"
    );
    assert_eq!(w.served("/index.html").await, b"<h1>still here</h1>");
    assert_eq!(held_total(&metrics, HoldSource::SiteSnapshot), 1.0);
    drop(w.db);
}

// --- every hold source -----------------------------------------------------------------------

/// A tenant with KEK version 1, inserted directly (the tenant repository is not under test).
async fn seed_tenant(db: &Database) -> TenantId {
    let id = Uuid::now_v7();
    let short = format!("gh{}", &Uuid::new_v4().simple().to_string()[..12]);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $1::text, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(&short)
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         VALUES ($1, 1, '\\x01', 'k', 'active')",
    )
    .bind(id)
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

fn blob_id(tenant: TenantId, n: u8) -> BlobId {
    let mut bytes = *tenant.as_uuid().as_bytes();
    bytes[15] = n;
    BlobId::from_uuid(Uuid::from_bytes(bytes))
}

/// Unreferenced blob `n` of `tenant`, stored in `store`, marked eight days ago.
async fn seed_blob(db: &Database, store: &FakeBlobStore, tenant: TenantId, n: u8) -> Blob {
    let blob = Blob {
        id: blob_id(tenant, n),
        tenant,
        confidential: true,
        locator: None,
        object_key: format!("t/{}/{n}", tenant.as_uuid().simple()),
        size: 1000 + u64::from(n),
        refcount: 0,
        wrapped_dek: Some(vec![7; 74]),
        kek_version: KekVersion(1),
        cipher: Cipher::Aes256Gcm,
        segment_size: 1 << 16,
        state: BlobState::Active,
        created_at: OffsetDateTime::now_utc(),
    };
    let uow = PgUnitOfWork::new(db);
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().insert_or_get(&blob).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE blobs SET gc_candidate_at = now() - interval '8 days' WHERE id = $1")
        .bind(blob.id.as_uuid())
        .execute(db.pool())
        .await
        .unwrap();
    let body = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"cipher"))]));
    store.put(&blob.object_key, body, 6).await.unwrap();
    blob
}

async fn pin(db: &Database, tenant: TenantId, blob: BlobId, state: &str) {
    sqlx::query(
        "INSERT INTO ipfs_pins (tenant_id, id, node_id, version_id, blob_id, cid, state,
                                reason, requested_by)
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 = 'pinned' THEN $7 END, $6,
                 CASE WHEN $6 = 'failed' THEN 'cid_mismatch' END, 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(blob.as_uuid())
    .bind(state)
    .bind(CID)
    .execute(db.pool())
    .await
    .unwrap();
}

async fn archive(db: &Database, tenant: TenantId, blob: BlobId, state: &str) {
    sqlx::query(
        "INSERT INTO arweave_archives (tenant_id, id, node_id, version_id, blob_id, mode, state,
                                       cost, item_id, requested_by)
         VALUES ($1, $2, $3, $4, $5, 'full', $6, 10,
                 CASE WHEN $6 <> 'pending' THEN $7 END, 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(blob.as_uuid())
    .bind(state)
    .bind(ITEM)
    .execute(db.pool())
    .await
    .unwrap();
}

/// A Rustdrive-target site in `state` whose current snapshot names `current`.
async fn site(db: &Database, tenant: TenantId, slug: &str, state: &str, current: &[BlobId]) {
    let mut tx = db.pool().begin().await.unwrap();
    let (site, snapshot) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO sites (tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                            published_by, unpublished_at)
         VALUES ($1, $2, $3, $4, 'rustdrive', $5, $6, 'alice',
                 CASE WHEN $5 = 'unpublished' THEN now() END)",
    )
    .bind(tenant.as_uuid())
    .bind(site)
    .bind(Uuid::now_v7())
    .bind(slug)
    .bind(state)
    .bind(snapshot)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO site_snapshots (tenant_id, id, site_id, file_count, total_bytes, created_by)
         VALUES ($1, $2, $3, 0, 0, 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(snapshot)
    .bind(site)
    .execute(&mut *tx)
    .await
    .unwrap();
    for (i, blob) in current.iter().enumerate() {
        sqlx::query(
            "INSERT INTO site_snapshot_files (tenant_id, snapshot_id, path, node_id, version_id,
                                              blob_id, size, mime_type)
             VALUES ($1, $2, $3, $4, $5, $6, 1, 'text/html')",
        )
        .bind(tenant.as_uuid())
        .bind(snapshot)
        .bind(format!("f{i}.html"))
        .bind(Uuid::now_v7())
        .bind(Uuid::now_v7())
        .bind(blob.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn pins_being_made_archives_pending_and_site_snapshots_hold_their_blobs() {
    let Some(db) = fresh_db().await else {
        return;
    };
    let (_guard, metrics) = recorder();
    let store = Arc::new(FakeBlobStore::default());
    let tenant = seed_tenant(&db.db).await;
    let other = seed_tenant(&db.db).await;
    let mut blobs = Vec::new();
    for n in 1..=8 {
        blobs.push(seed_blob(&db.db, &store, tenant, n).await);
    }
    let id = |n: usize| blobs[n - 1].id;
    pin(&db.db, tenant, id(1), "pinning").await;
    pin(&db.db, tenant, id(2), "pinned").await;
    archive(&db.db, tenant, id(3), "pending").await;
    archive(&db.db, tenant, id(4), "submitted").await;
    site(&db.db, tenant, "building", "building", &[id(5)]).await;
    site(&db.db, tenant, "old", "unpublished", &[id(6)]).await;
    // Blob 1 is also in a published snapshot: it counts once, as a pin.
    site(&db.db, tenant, "live", "published", &[id(1)]).await;
    // Another tenant's holds never name this tenant's blobs.
    pin(&db.db, other, id(7), "pinning").await;
    archive(&db.db, other, id(7), "pending").await;
    // Blob 8's only pin failed: nothing reads it any more.
    pin(&db.db, tenant, id(8), "failed").await;
    let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(&db.db));

    let mut tx = uow.begin().await.unwrap();
    let all: Vec<BlobId> = blobs.iter().map(|b| b.id).collect();
    let held = PgBlobHolds.held(tx.as_mut(), tenant, &all).await.unwrap();
    drop(tx);
    let expected = HashMap::from([
        (id(1), HoldSource::IpfsPin),
        (id(3), HoldSource::ArweaveArchive),
        (id(5), HoldSource::SiteBuild),
        (id(6), HoldSource::SiteSnapshot),
    ]);
    assert_eq!(held, expected);

    let dry = enforcing(uow.clone(), store.clone(), GcMode::DryRun);
    let report = dry.run_once().await.unwrap();
    let listed: HashSet<BlobId> = report.would_collect.iter().map(|b| b.id).collect();
    assert_eq!(listed, HashSet::from([id(2), id(4), id(7), id(8)]));
    let bytes: u64 = [2, 4, 7, 8].iter().map(|n| blobs[n - 1].size).sum();
    assert_eq!(report.would_collect_bytes(), bytes);
    assert_eq!(store.keys().len(), 8, "a dry run deletes nothing");

    let report = enforcing(uow.clone(), store.clone(), GcMode::Enforce)
        .run_once()
        .await
        .unwrap();

    assert_eq!((report.held, report.collected), (4, 4));
    let mut tx = uow.begin().await.unwrap();
    for blob in &blobs {
        let row = tx.blobs().get(tenant, blob.id).await.unwrap();
        let object = store.object(&blob.object_key);
        let kept = held.contains_key(&blob.id);
        assert_eq!(row.is_some(), kept, "row of {}", blob.id);
        assert_eq!(object.is_some(), kept, "object of {}", blob.id);
    }
    drop(tx);
    // Both passes (dry run, enforce) counted every held blob once, under one source; the
    // direct lookup counts nothing.
    for source in [
        HoldSource::IpfsPin,
        HoldSource::ArweaveArchive,
        HoldSource::SiteBuild,
        HoldSource::SiteSnapshot,
    ] {
        assert_eq!(held_total(&metrics, source), 2.0, "{source:?}");
    }
}

#[tokio::test]
async fn a_hold_released_later_lets_the_next_pass_collect_the_blob() {
    let Some(db) = fresh_db().await else {
        return;
    };
    let store = Arc::new(FakeBlobStore::default());
    let tenant = seed_tenant(&db.db).await;
    let blob = seed_blob(&db.db, &store, tenant, 1).await;
    pin(&db.db, tenant, blob.id, "pinning").await;
    let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(&db.db));
    let gc = enforcing(uow, store.clone(), GcMode::Enforce);
    assert_eq!(gc.run_once().await.unwrap().held, 1);

    sqlx::query("UPDATE ipfs_pins SET state = 'pinned', cid = $1 WHERE blob_id = $2")
        .bind(CID)
        .bind(blob.id.as_uuid())
        .execute(db.db.pool())
        .await
        .unwrap();
    let report = gc.run_once().await.unwrap();

    assert_eq!((report.held, report.collected), (0, 1));
    assert!(store.object(&blob.object_key).is_none());
}

#[tokio::test]
async fn the_holds_need_a_postgres_transaction() {
    let holds = PgBlobHolds;
    let world = FakeWorld::new();
    let mut tx = world.uow.begin().await.unwrap();
    let tenant = world.tenant();
    let none = holds.held(tx.as_mut(), tenant, &[]).await.unwrap();
    assert!(none.is_empty(), "nothing to look up");
    let err = holds
        .held(tx.as_mut(), tenant, &[blob_id(tenant, 1)])
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
}

#[tokio::test]
async fn the_hold_lookups_have_their_partial_indexes() {
    let Some(db) = fresh_db().await else {
        return;
    };
    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname, indexdef FROM pg_indexes
          WHERE indexname IN ('ipfs_pins_pinning_blob', 'arweave_archives_pending_blob',
                              'blobs_gc_revived')
          ORDER BY indexname",
    )
    .fetch_all(db.db.pool())
    .await
    .unwrap();
    let names: Vec<&str> = indexes.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "arweave_archives_pending_blob",
            "blobs_gc_revived",
            "ipfs_pins_pinning_blob"
        ]
    );
    assert!(
        indexes[0].1.contains("WHERE (state = 'pending'::text)"),
        "{indexes:?}"
    );
    assert!(
        indexes[2].1.contains("WHERE (state = 'pinning'::text)"),
        "{indexes:?}"
    );
}

#[tokio::test]
async fn a_pass_counts_revivals_from_the_trigger() {
    let Some(db) = fresh_db().await else {
        return;
    };
    let store = Arc::new(FakeBlobStore::default());
    let tenant = seed_tenant(&db.db).await;
    let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(&db.db));
    let clock = Arc::new(FakeClock::default());
    clock.set(OffsetDateTime::now_utc() - DAY);
    let gc = BlobGc::new(GcDeps {
        uow: uow.clone(),
        store: store.clone(),
        clock: clock.clone(),
        holds: Arc::new(PgBlobHolds),
        settings: GcSettings::default(),
    });
    let blob = seed_blob(&db.db, &store, tenant, 1).await;
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().add_refs(tenant, blob.id, 1).await.unwrap();
    tx.commit().await.unwrap();

    clock.set(OffsetDateTime::now_utc() + DAY);
    assert_eq!(gc.run_once().await.unwrap().revived, 1);
    clock.advance(DAY);
    assert_eq!(gc.run_once().await.unwrap().revived, 0);
}
