//! Quarantine (decision B9) and the `virus_scan` job against PostgreSQL: a quarantined node is
//! hidden from the tree repository and from `PgAuthz`, and the job releases or deletes it. The
//! KMS, blob store and scanner are the in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{
    EICAR, FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeSingletonLock, FakeVirusScan,
};
use rustdrive_application::jobs::{JobHandler, SingletonRunner, Step};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::job_queue::{Job, JobState};
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tree_repo::ChildQuery;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::usecases::virus_scan::{QuarantineSweep, VIRUS_SCAN_KIND, VirusScanJob};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    JobId, Node, NodeId, NodeName, OrgId, Role, Scope, SubjectId, UploadTarget,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use serde_json::json;
use sqlx::Connection;
use uuid::Uuid;

const DAY: std::time::Duration = std::time::Duration::from_hours(24);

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
        "rd_test_quarantine_{}_{}_{}",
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
    ctx: RequestContext,
    /// Alice's home folder and the quarantined file in it.
    root: NodeId,
    file: Node,
}

/// Alice with a file uploaded to her home folder and then quarantined, as a file-request
/// upload commits it.
async fn world(content: &[u8]) -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let services = Services {
        uow: Arc::new(PgUnitOfWork::new(&db.db)),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: Arc::new(FakeBlobStore::default()),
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
    let ctx = sign_in(&services, "alice").await;
    let root = drives::list_drives(&services, &ctx).await.unwrap()[0]
        .drive
        .root;
    let upload = SimpleUpload {
        target: UploadTarget::NewFile {
            parent: root,
            name: NodeName::parse("upload.bin").unwrap(),
        },
        mime_type: "application/octet-stream".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::copy_from_slice(content))])),
    };
    let file = simple_upload(&services, &ctx, upload).await.unwrap().node;
    let mut tx = services.uow.begin().await.unwrap();
    tx.tree().quarantine(ctx.tenant, file.id).await.unwrap();
    tx.commit().await.unwrap();
    Some(World {
        db,
        services,
        ctx,
        root,
        file,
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
    async fn run_scan(&self) {
        let s = &self.services;
        let handler = VirusScanJob::new(
            s.uow.clone(),
            s.blobs.clone(),
            s.keys.clone(),
            Arc::new(FakeVirusScan::default()),
        );
        let now = SystemClock.now();
        let job = Job {
            id: JobId::from_uuid(Uuid::now_v7()),
            tenant: self.ctx.tenant,
            kind: VIRUS_SCAN_KIND.into(),
            payload: json!({ "node": self.file.id.to_string() }),
            state: JobState::Running,
            attempts: 1,
            max_attempts: 5,
            run_at: now,
            locked_by: Some("w".into()),
            locked_until: None,
            last_error: None,
            created_at: now,
            updated_at: now,
            traceparent: None,
        };
        handler.run(&job).await.unwrap();
    }

    /// Names of the live children of alice's home folder.
    async fn listed(&self) -> Vec<String> {
        let mut tx = self.services.uow.begin().await.unwrap();
        let page = tx
            .tree()
            .list_children(
                self.ctx.tenant,
                self.root,
                &ChildQuery::default(),
                &PageRequest::first(50),
            )
            .await
            .unwrap();
        page.items.into_iter().map(|n| n.name.to_string()).collect()
    }

    async fn scalar(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .bind(self.file.id.as_uuid())
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_quarantined_node_is_hidden_from_the_tree_and_from_authz() {
    let Some(w) = world(b"clean content").await else {
        return;
    };
    let (tenant, id) = (w.ctx.tenant, w.file.id);
    let mut tx = w.services.uow.begin().await.unwrap();
    let repo = tx.tree();
    assert!(repo.get(tenant, id).await.unwrap().is_none());
    assert!(repo.get_for_update(tenant, id).await.unwrap().is_none());
    let name = w.file.name.clone();
    assert!(
        repo.find_child(tenant, w.root, &name)
            .await
            .unwrap()
            .is_none()
    );
    let subtree = repo
        .list_subtree(tenant, w.root, &PageRequest::first(50))
        .await
        .unwrap();
    assert_eq!(subtree.items.len(), 0);
    let held = repo.get_quarantined_for_update(tenant, id).await.unwrap();
    assert_eq!(held.map(|n| n.id), Some(id));
    drop(tx);
    assert_eq!(w.listed().await, Vec::<String>::new());

    let authz = &w.services.authz;
    assert_eq!(authz.node_access(&w.ctx, id).await.unwrap(), None);
    let both = authz.nodes_access(&w.ctx, &[w.root, id]).await.unwrap();
    assert!(both[0].is_some());
    assert_eq!(both[1], None);
    let err = tree::get_node(&w.services, &w.ctx, id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_clean_scan_releases_the_node_with_file_created() {
    let Some(w) = world(b"clean content").await else {
        return;
    };
    let created_before = w
        .scalar("SELECT count(*) FROM events WHERE kind = 'file.created' AND node_id = $1")
        .await;
    w.run_scan().await;
    assert_eq!(
        w.scalar("SELECT count(*) FROM nodes WHERE id = $1 AND NOT quarantined")
            .await,
        1
    );
    assert_eq!(w.listed().await, ["upload.bin"]);
    let created = w
        .scalar("SELECT count(*) FROM events WHERE kind = 'file.created' AND node_id = $1")
        .await;
    assert_eq!(created, created_before + 1);
    let access = w.services.authz.node_access(&w.ctx, w.file.id).await;
    assert!(access.unwrap().is_some());
}

#[tokio::test]
async fn an_infected_scan_deletes_the_node_and_releases_its_blob() {
    let Some(w) = world(EICAR.as_bytes()).await else {
        return;
    };
    let blob: Uuid = sqlx::query_scalar("SELECT blob_id FROM versions WHERE node_id = $1")
        .bind(w.file.id.as_uuid())
        .fetch_one(w.db.db.pool())
        .await
        .unwrap();
    w.run_scan().await;
    assert_eq!(
        w.scalar("SELECT count(*) FROM nodes WHERE id = $1").await,
        0
    );
    assert_eq!(
        w.scalar("SELECT count(*) FROM versions WHERE node_id = $1")
            .await,
        0
    );
    let refs: i64 = sqlx::query_scalar("SELECT refcount FROM blobs WHERE id = $1")
        .bind(blob)
        .fetch_one(w.db.db.pool())
        .await
        .unwrap();
    assert_eq!(refs, 0, "the blob reference is released");
    assert_eq!(
        w.scalar(
            "SELECT count(*) FROM events WHERE kind = 'file.infected' AND node_id = $1 AND audited"
        )
        .await,
        1
    );
    assert_eq!(w.listed().await, Vec::<String>::new());
}

#[tokio::test]
async fn the_sweep_deletes_uploads_quarantined_too_long() {
    let Some(w) = world(b"clean content").await else {
        return;
    };
    let now = SystemClock.now();
    let mut tx = w.services.uow.begin().await.unwrap();
    let stale = tx.tree().quarantined_before(now - DAY, 10).await.unwrap();
    assert_eq!(stale, [], "a fresh upload is not stale");
    drop(tx);
    sqlx::query("UPDATE nodes SET created_at = created_at - interval '4 days' WHERE id = $1")
        .bind(w.file.id.as_uuid())
        .execute(w.db.db.pool())
        .await
        .unwrap();
    let mut tx = w.services.uow.begin().await.unwrap();
    let stale = tx.tree().quarantined_before(now - DAY, 10).await.unwrap();
    assert_eq!(stale, [(w.ctx.tenant, w.file.id)]);
    drop(tx);

    let sweep = QuarantineSweep::new(w.services.uow.clone(), Arc::new(SystemClock), 3 * DAY);
    let lock = Arc::new(FakeSingletonLock::default());
    let mut runner = SingletonRunner::new(lock, Arc::new(sweep));
    assert_eq!(runner.step().await.unwrap(), Step::Ran);
    assert_eq!(
        w.scalar("SELECT count(*) FROM nodes WHERE id = $1").await,
        0
    );
    assert_eq!(
        w.scalar(
            "SELECT count(*) FROM events \
             WHERE kind = 'file.quarantine_expired' AND node_id = $1 AND audited"
        )
        .await,
        1
    );
    // The name is free again.
    let again = tree::CreateFolder {
        parent: w.root,
        name: "upload.bin".into(),
    };
    tree::create_folder(&w.services, &w.ctx, again)
        .await
        .unwrap();
}
