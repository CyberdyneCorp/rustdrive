//! Annotations against PostgreSQL: the `annotations` repository under the annotation use cases
//! over `PgAuthz`, with real uploads, so version 2 is a real new version (task 4.3). The KMS
//! and blob store are the in-memory fakes.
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
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::AnnotationFilter;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::annotations::{
    AnnotationRef, AnnotationView, CreateAnnotation, UpdateAnnotation, create_annotation,
    delete_annotation, get_annotation, list_annotations, update_annotation,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, Uploaded, simple_upload};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{RequestContext, Services, Settings};
use rustdrive_domain::{Node, NodeName, OrgId, Role, Scope, SubjectId, TenantId, UploadTarget};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use serde_json::{Value, json};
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
        "rd_test_annotations_{}_{}_{}",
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

/// Alice's drive holding `report.txt` at version 1.
struct World {
    db: TestDb,
    services: Services,
    alice: RequestContext,
    file: Node,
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
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let alice = sign_in(&services, "alice").await;
    let root = drives::list_drives(&services, &alice).await.unwrap()[0]
        .drive
        .root;
    let target = UploadTarget::NewFile {
        parent: root,
        name: NodeName::parse("report.txt").unwrap(),
    };
    let file = upload(&services, &alice, target, "version one").await.node;
    Some(World {
        db,
        services,
        alice,
        file,
    })
}

async fn upload(
    s: &Services,
    ctx: &RequestContext,
    target: UploadTarget,
    text: &'static str,
) -> Uploaded {
    let upload = SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(
            text.as_bytes(),
        ))])),
    };
    simple_upload(s, ctx, upload).await.unwrap()
}

fn text_range() -> Value {
    json!({"type": "text_range", "start": 1, "end": 4})
}

impl World {
    async fn create(&self, anchor: Value, text: &str) -> AnnotationView {
        let cmd = CreateAnnotation {
            file: self.file.id,
            anchor,
            body: json!({"text": text}),
        };
        create_annotation(&self.services, &self.alice, cmd)
            .await
            .unwrap()
    }

    fn at(&self, view: &AnnotationView) -> AnnotationRef {
        AnnotationRef {
            file: self.file.id,
            annotation: view.annotation.id,
        }
    }

    async fn list(&self, filter: AnnotationFilter) -> Vec<AnnotationView> {
        let page = PageRequest::first(100);
        list_annotations(&self.services, &self.alice, self.file.id, filter, &page)
            .await
            .unwrap()
            .items
    }

    async fn scalar(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn annotations_round_trip_and_survive_version_2() {
    let Some(w) = world().await else { return };
    let v1 = w.file.current_version.unwrap();
    let bbox = json!({"type": "bbox", "page": 3, "x": 0.12, "y": 0.4, "w": 0.2, "h": 0.05});
    let first = w.create(bbox.clone(), "on v1").await;
    let target = UploadTarget::NewVersion { file: w.file.id };
    let v2 = upload(&w.services, &w.alice, target, "version two")
        .await
        .version
        .id;
    let timed = json!({"type": "time_range", "start_ms": 0, "end_ms": 9});
    let second = w.create(timed, "on v2").await;

    let all = w.list(AnnotationFilter::default()).await;
    let summary: Vec<_> = all
        .iter()
        .map(|v| (v.annotation.id, v.annotation.version, v.on_current_version))
        .collect();
    assert_eq!(
        summary,
        [
            (first.annotation.id, v1, false),
            (second.annotation.id, v2, true)
        ]
    );
    assert_eq!(all[0].annotation, first.annotation, "stored as created");
    assert_eq!(all[0].annotation.anchor.to_json(), bbox);
    let on_v1 = AnnotationFilter {
        version: Some(v1),
        ..AnnotationFilter::default()
    };
    let listed = w.list(on_v1).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].annotation.id, first.annotation.id);
}

#[tokio::test]
async fn edits_resolutions_filters_and_pages_persist() {
    let Some(w) = world().await else { return };
    let mut created = Vec::new();
    for n in 0..3 {
        created.push(w.create(text_range(), &format!("n{n}")).await);
    }
    let s = &w.services;
    let change = UpdateAnnotation {
        body: Some(json!({"text": "fixed"})),
        resolved: Some(true),
    };
    let updated = update_annotation(s, &w.alice, w.at(&created[1]), change)
        .await
        .unwrap();
    let stored = get_annotation(s, &w.alice, w.at(&created[1]))
        .await
        .unwrap();
    assert_eq!(stored, updated);
    assert!(stored.annotation.edited_at.is_some());
    let resolved_by = stored.annotation.resolution.as_ref().map(|r| r.by.clone());
    assert_eq!(resolved_by, Some(SubjectId::new("alice")));

    let resolved = |state| AnnotationFilter {
        resolved: Some(state),
        ..AnnotationFilter::default()
    };
    assert_eq!(w.list(resolved(true)).await.len(), 1);
    assert_eq!(w.list(resolved(false)).await.len(), 2);

    let none = AnnotationFilter::default();
    let page = list_annotations(s, &w.alice, w.file.id, none, &PageRequest::first(2))
        .await
        .unwrap();
    let rest = PageRequest::after(page.next.clone().unwrap(), 2);
    let tail = list_annotations(s, &w.alice, w.file.id, none, &rest)
        .await
        .unwrap();
    let ids: Vec<_> = page
        .items
        .iter()
        .chain(&tail.items)
        .map(|v| v.annotation.id)
        .collect();
    let expected: Vec<_> = created.iter().map(|v| v.annotation.id).collect();
    assert_eq!(ids, expected, "oldest first across pages");
    assert_eq!(tail.next, None);

    let reopen = UpdateAnnotation {
        resolved: Some(false),
        ..UpdateAnnotation::default()
    };
    let reopened = update_annotation(s, &w.alice, w.at(&created[1]), reopen)
        .await
        .unwrap();
    assert_eq!(reopened.annotation.resolution, None);
    assert_eq!(w.list(resolved(true)).await.len(), 0);
}

#[tokio::test]
async fn events_name_each_change_without_the_body() {
    let Some(w) = world().await else { return };
    let view = w.create(text_range(), "secret").await;
    let change = UpdateAnnotation {
        body: Some(json!({"text": "also secret"})),
        resolved: Some(true),
    };
    let s = &w.services;
    update_annotation(s, &w.alice, w.at(&view), change)
        .await
        .unwrap();
    delete_annotation(s, &w.alice, w.at(&view)).await.unwrap();
    assert_eq!(w.scalar("SELECT count(*) FROM annotations").await, 0);

    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM events WHERE kind LIKE 'annotation.%' ORDER BY seq")
            .fetch_all(w.db.db.pool())
            .await
            .unwrap();
    assert_eq!(
        kinds,
        [
            "annotation.created",
            "annotation.updated",
            "annotation.resolved",
            "annotation.deleted"
        ]
    );
    let leaked = w
        .scalar("SELECT count(*) FROM events WHERE payload::text LIKE '%secret%'")
        .await;
    assert_eq!(leaked, 0);
    let audited = w
        .scalar("SELECT count(*) FROM events WHERE kind = 'annotation.deleted' AND audited")
        .await;
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn annotations_go_with_their_file_and_stay_in_their_tenant() {
    let Some(w) = world().await else { return };
    let view = w.create(text_range(), "x").await;
    let other = TenantId::from_uuid(uuid::Uuid::now_v7());
    let mut tx = w.services.uow.begin().await.unwrap();
    let foreign = tx
        .annotations()
        .get(other, w.file.id, view.annotation.id)
        .await
        .unwrap();
    assert_eq!(foreign, None);
    tx.rollback().await.unwrap();

    tree::delete_node(&w.services, &w.alice, w.file.id)
        .await
        .unwrap();
    assert_eq!(w.scalar("SELECT count(*) FROM annotations").await, 0);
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
