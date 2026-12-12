//! File requests against PostgreSQL: the repository (paging, creator filter, totals), and the
//! upload flow end to end: a taken name gets the next suffix after the unique violation, every
//! upload is quarantined until the `virus_scan` job releases it with
//! `file_request.upload_received`, and an infected one is deleted with its record. The KMS,
//! blob store and scanner are the in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{
    EICAR, FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeRateLimiter, FakeVirusScan,
};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::job_queue::{Job, JobState};
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tree_repo::ChildQuery;
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::file_requests::{
    self as requests, CreatedRequest, NewFileRequest, RequestChanges, RequestUploadCmd,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::virus_scan::{VIRUS_SCAN_KIND, VirusScanJob};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    JobId, Node, NodeId, OrgId, RequestUpload, Role, Scope, SubjectId, UploadLimits,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgUnitOfWork};
use serde_json::json;
use sqlx::Connection;
use uuid::Uuid;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";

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
        "rd_test_file_requests_{}_{}_{}",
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

/// Alice and her home folder, where her requests point.
struct World {
    db: TestDb,
    services: Services,
    ctx: RequestContext,
    root: NodeId,
}

async fn world() -> Option<World> {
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
        rate_limiter: Arc::new(FakeRateLimiter::new(Arc::new(SystemClock))),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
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

fn secret(token: &str) -> [u8; requests::TOKEN_BYTES] {
    URL_SAFE_NO_PAD.decode(token).unwrap().try_into().unwrap()
}

impl World {
    async fn create(&self, title: &str) -> CreatedRequest {
        let cmd = NewFileRequest {
            folder: self.root,
            title: title.into(),
            instructions: None,
            limits: UploadLimits::default(),
            require_sign_in: false,
            expires_at: None,
        };
        requests::create_request(&self.services, &self.ctx, cmd)
            .await
            .unwrap()
    }

    async fn upload(&self, token: &str, name: &str, content: &[u8]) -> RequestUpload {
        let cmd = RequestUploadCmd {
            secret: secret(token),
            client_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            name: name.into(),
            uploader_name: Some("Ann".into()),
            declared_type: None,
            body: Box::pin(futures::stream::iter([Ok(Bytes::copy_from_slice(content))])),
            routed_to: None,
        };
        requests::upload_to_request(&self.services, None, cmd)
            .await
            .unwrap()
    }

    async fn scan(&self, node: NodeId) {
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
            payload: json!({ "node": node.to_string() }),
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

    /// The live children of `parent`.
    async fn children(&self, parent: NodeId) -> Vec<Node> {
        let mut tx = self.services.uow.begin().await.unwrap();
        let page = tx
            .tree()
            .list_children(
                self.ctx.tenant,
                parent,
                &ChildQuery::default(),
                &PageRequest::first(50),
            )
            .await
            .unwrap();
        page.items
    }

    async fn names(&self, parent: NodeId) -> Vec<String> {
        let mut names: Vec<_> = self
            .children(parent)
            .await
            .into_iter()
            .map(|n| n.name.to_string())
            .collect();
        names.sort();
        names
    }

    /// Ann's subfolder in the home folder.
    async fn subfolder(&self) -> NodeId {
        let children = self.children(self.root).await;
        let folder = children
            .iter()
            .find(|n| n.name.as_str().starts_with("Ann (unverified) "))
            .expect("the uploader's subfolder");
        folder.id
    }

    async fn totals(&self, request: &CreatedRequest) -> (u32, u64) {
        let mut tx = self.services.uow.begin().await.unwrap();
        let stored = tx
            .file_requests()
            .get(self.ctx.tenant, request.request.id)
            .await
            .unwrap()
            .unwrap();
        (stored.uploads, stored.bytes)
    }

    async fn count(&self, sql: &'static str, id: Uuid) -> i64 {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn requests_are_paged_newest_first_changed_closed_and_deleted() {
    let Some(w) = world().await else {
        return;
    };
    let mut created = Vec::new();
    for title in ["one", "two", "three"] {
        created.push(w.create(title).await);
    }
    let first = requests::list_requests(&w.services, &w.ctx, w.root, &PageRequest::first(2))
        .await
        .unwrap();
    let next = PageRequest::after(first.next.clone().expect("a second page"), 2);
    let second = requests::list_requests(&w.services, &w.ctx, w.root, &next)
        .await
        .unwrap();
    assert!(second.next.is_none());
    let titles: Vec<_> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|r| r.title.as_str())
        .collect();
    assert_eq!(titles, ["three", "two", "one"]);
    let mut tx = w.services.uow.begin().await.unwrap();
    let others = SubjectId::new("bob");
    let page = tx
        .file_requests()
        .list_for_folder(w.ctx.tenant, w.root, Some(&others), &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 0, "only bob's requests");
    drop(tx);

    let one = &created[0];
    let edit = RequestChanges {
        title: Some("renamed".into()),
        max_files: Some(3),
        ..RequestChanges::default()
    };
    let changed = requests::update_request(&w.services, &w.ctx, one.request.id, edit)
        .await
        .unwrap();
    let opened = requests::open_request(&w.services, None, &secret(&one.token), None)
        .await
        .unwrap();
    assert_eq!(opened.title, "renamed");
    assert_eq!(opened.limits.max_files, Some(3));
    assert_eq!(changed, opened);

    let close = RequestChanges {
        closed: Some(true),
        ..RequestChanges::default()
    };
    requests::update_request(&w.services, &w.ctx, one.request.id, close)
        .await
        .unwrap();
    let err = requests::open_request(&w.services, None, &secret(&one.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);

    requests::delete_request(&w.services, &w.ctx, one.request.id)
        .await
        .unwrap();
    let err = requests::open_request(&w.services, None, &secret(&one.token), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_taken_name_gets_the_next_suffix_and_the_totals_follow_the_records() {
    let Some(w) = world().await else {
        return;
    };
    let request = w.create("Receipts").await;
    let first = w.upload(&request.token, "report.pdf", PDF).await;
    // The first upload is still quarantined: hidden, but its name is taken.
    let second = w.upload(&request.token, "report.pdf", PDF).await;
    let folder = w.subfolder().await;
    assert_eq!(w.names(folder).await.len(), 0, "both are quarantined");
    let size = u64::try_from(PDF.len()).unwrap();
    assert_eq!(w.totals(&request).await, (2, 2 * size));

    w.scan(first.node).await;
    w.scan(second.node).await;
    assert_eq!(w.names(folder).await, ["report (1).pdf", "report.pdf"]);
    let received = "SELECT count(*) FROM events \
                    WHERE kind = 'file_request.upload_received' AND payload->>'request' = $1::text";
    assert_eq!(w.count(received, request.request.id.as_uuid()).await, 2);

    let mut tx = w.services.uow.begin().await.unwrap();
    let found = tx
        .file_requests()
        .upload_for_node(w.ctx.tenant, second.node)
        .await
        .unwrap();
    assert_eq!(found.as_ref(), Some(&second));
    assert!(tx.file_requests().remove_upload(&second).await.unwrap());
    assert!(!tx.file_requests().remove_upload(&second).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(w.totals(&request).await, (1, size));
}

#[tokio::test]
async fn an_infected_upload_is_deleted_with_its_record_and_never_listed() {
    let Some(w) = world().await else {
        return;
    };
    let request = w.create("Receipts").await;
    let upload = w
        .upload(&request.token, "eicar.txt", EICAR.as_bytes())
        .await;
    let folder = w.subfolder().await;
    w.scan(upload.node).await;
    assert_eq!(w.names(folder).await.len(), 0);
    let node = upload.node.as_uuid();
    let nodes = "SELECT count(*) FROM nodes WHERE id = $1";
    assert_eq!(w.count(nodes, node).await, 0);
    let records = "SELECT count(*) FROM file_request_uploads WHERE node_id = $1";
    assert_eq!(w.count(records, node).await, 0);
    assert_eq!(w.totals(&request).await, (0, 0), "it no longer counts");
    let received = "SELECT count(*) FROM events \
                    WHERE kind = 'file_request.upload_received' AND node_id = $1";
    assert_eq!(w.count(received, node).await, 0);
}
