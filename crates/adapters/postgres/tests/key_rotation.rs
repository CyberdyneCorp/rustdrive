//! KEK rotation and tenant shredding (tasks 10.1, 10.2) against PostgreSQL, through the real
//! tenant, blob and job repositories. The KMS and the blob store are the in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::jobs::{Backoff, Finished, JobRegistry, JobRunner, WorkerSettings};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::keys::testing::{read_blob, store_blob};
use rustdrive_application::usecases::keys::{KeyManager, RotationJob, ShredTarget, Step};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{ErrorCode, Services, Settings, UnitOfWork};
use rustdrive_domain::{BlobId, KekVersion, OrgId, RotationState, SubjectId, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;

/// A fresh database, dropped again when the test ends (pass or fail).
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
        "rd_test_keys_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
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
        max_connections: 4,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

struct World {
    db: TestDb,
    services: Services,
    store: Arc<FakeBlobStore>,
    tenant: TenantId,
}

/// A provisioned tenant (KEK v1 wrapped by the fake KMS) with `n` blobs of distinct content.
async fn world(n: u128) -> Option<(World, Vec<(BlobId, Vec<u8>)>)> {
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
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let tenant = Provisioner::new(&services, KmsKeyId("test-master".into()))
        .ensure_tenant(&OrgId::new("org-a"), &SubjectId::new("root"))
        .await
        .unwrap();
    let world = World {
        db,
        services,
        store,
        tenant,
    };
    let mut blobs = Vec::new();
    for id in 1..=n {
        let data = format!("content of blob {id} ").repeat(40).into_bytes();
        blobs.push((world.store(id, &data).await, data));
    }
    Some((world, blobs))
}

impl World {
    fn uow(&self) -> &dyn UnitOfWork {
        &*self.services.uow
    }

    async fn store(&self, id: u128, data: &[u8]) -> BlobId {
        let s = &self.services;
        store_blob(
            self.uow(),
            &s.keys,
            self.store.clone(),
            self.tenant,
            id,
            data,
        )
        .await
        .id
    }

    /// Reads a blob back with a cold key cache, as another node would.
    async fn read(&self, id: BlobId) -> Result<Vec<u8>, ErrorCode> {
        let keys = ContentKeys::new(self.services.kms.clone());
        read_blob(self.uow(), &keys, &*self.store, self.tenant, id)
            .await
            .map_err(|e| e.code())
    }

    /// A manager as another process would build it.
    fn manager(&self) -> KeyManager {
        let s = &self.services;
        KeyManager::new(
            s.uow.clone(),
            s.kms.clone(),
            ContentKeys::new(s.kms.clone()),
            s.clock.clone(),
            s.ids.clone(),
        )
    }

    fn runner(&self, batch: u16) -> JobRunner {
        let mut registry = JobRegistry::new();
        let job = RotationJob::new(self.manager()).with_batch_size(batch);
        registry.register(Arc::new(job), 1).unwrap();
        JobRunner::new(
            self.services.uow.clone(),
            self.services.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: "w".into(),
                lease: Duration::from_secs(30),
                backoff: Backoff::default(),
            },
        )
    }

    async fn kek_versions(&self) -> Vec<i32> {
        sqlx::query_scalar("SELECT kek_version FROM blobs WHERE state = 'active' ORDER BY id")
            .fetch_all(self.db.db.pool())
            .await
            .unwrap()
    }
}

async fn run_next(runner: &JobRunner) -> Option<Finished> {
    let job = runner.claim().await.unwrap()?;
    Some(runner.run_claimed(&job).await.unwrap())
}

#[tokio::test]
async fn a_killed_rotation_resumes_and_every_dek_names_the_new_version() {
    let Some((w, blobs)) = world(5).await else {
        return;
    };
    let actor = SubjectId::new("root");
    let rotation = w.manager().start_rotation(w.tenant, &actor).await.unwrap();
    assert_eq!((rotation.from, rotation.to), (KekVersion(1), KekVersion(2)));

    // A worker commits one batch, then dies.
    let step = w.manager().rotation_step(w.tenant, rotation.id, 2).await;
    assert_eq!(step.unwrap(), Step::More);
    let progress = w
        .manager()
        .status(w.tenant)
        .await
        .unwrap()
        .rotation
        .unwrap();
    assert_eq!(progress.rewrapped, 2);
    assert_eq!(progress.resume_after, Some(blobs[1].0));
    assert_eq!(w.kek_versions().await, [2, 2, 1, 1, 1]);
    // Content reads in the middle of a rotation, under either KEK.
    for (id, data) in &blobs {
        assert_eq!(&w.read(*id).await.unwrap(), data);
    }

    // The queued job runs on another worker and finishes.
    assert_eq!(run_next(&w.runner(2)).await, Some(Finished::Succeeded));
    assert_eq!(w.kek_versions().await, [2; 5]);
    for (id, data) in &blobs {
        assert_eq!(&w.read(*id).await.unwrap(), data);
    }
    let status = w.manager().status(w.tenant).await.unwrap();
    assert_eq!(status.active_version, KekVersion(2));
    let done = status.rotation.unwrap();
    assert_eq!((done.state, done.rewrapped), (RotationState::Completed, 5));
    assert!(done.finished_at.is_some());

    let events: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM events WHERE kind LIKE 'key.%' AND audited ORDER BY seq",
    )
    .fetch_all(w.db.db.pool())
    .await
    .unwrap();
    assert_eq!(events, ["key.rotation_started", "key.rotated"]);
}

#[tokio::test]
async fn a_second_start_resumes_the_running_rotation() {
    let Some((w, _)) = world(1).await else {
        return;
    };
    let actor = SubjectId::new("root");
    let first = w.manager().start_rotation(w.tenant, &actor).await.unwrap();
    let again = w.manager().start_rotation(w.tenant, &actor).await.unwrap();
    assert_eq!(again.id, first.id);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind = 'keys.rotate'")
        .fetch_one(w.db.db.pool())
        .await
        .unwrap();
    assert_eq!(jobs, 1);
}

#[tokio::test]
async fn shredding_the_tenant_makes_old_content_unreadable_and_keeps_writes_working() {
    let Some((w, blobs)) = world(2).await else {
        return;
    };
    let actor = SubjectId::new("root");
    let rotation = w.manager().start_rotation(w.tenant, &actor).await.unwrap();
    let target = ShredTarget::Tenant { confirm: w.tenant };
    w.manager().shred(w.tenant, &actor, target).await.unwrap();

    for (id, _) in &blobs {
        assert_eq!(w.read(*id).await, Err(ErrorCode::ContentDestroyed));
    }
    let keks: Vec<(i32, String, bool)> = sqlx::query_as(
        "SELECT version, state, wrapped IS NULL FROM tenant_keks WHERE tenant_id = $1 ORDER BY version",
    )
    .bind(w.tenant.as_uuid())
    .fetch_all(w.db.db.pool())
    .await
    .unwrap();
    let expected = [
        (1, "destroyed".to_owned(), true),
        (2, "destroyed".to_owned(), true),
        (3, "active".to_owned(), false),
    ];
    assert_eq!(keks, expected);
    let status = w.manager().status(w.tenant).await.unwrap();
    let failed = status.rotation.unwrap();
    assert_eq!(
        (failed.id, failed.state),
        (rotation.id, RotationState::Failed)
    );

    let fresh = w.store(50, b"after the shred").await;
    assert_eq!(w.read(fresh).await.unwrap(), b"after the shred");

    // A later rotation marks the unreadable blobs destroyed and re-wraps the new one. It has a
    // job of its own; the shredded rotation's job does nothing.
    w.manager().start_rotation(w.tenant, &actor).await.unwrap();
    let runner = w.runner(10);
    for _ in 0..2 {
        assert_eq!(run_next(&runner).await, Some(Finished::Succeeded));
    }
    assert_eq!(run_next(&runner).await, None);
    assert_eq!(w.kek_versions().await, [4]);
    assert_eq!(w.read(fresh).await.unwrap(), b"after the shred");
}
