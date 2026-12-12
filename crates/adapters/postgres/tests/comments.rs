//! Comments against PostgreSQL: the `comments` repository under the comment use cases over
//! `PgAuthz`, and the thread keys of migration 0504 under concurrent deletion. The KMS and blob
//! store are the in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::comments::{
    CommentChange, NewComment, create_comment, delete_comment, get_comment, list_comments,
    update_comment,
};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::{
    ErrorCode, ProblemExtra, RequestContext, Services, Settings, UnitOfWork,
};
use rustdrive_domain::{
    Comment, CommentBody, CommentId, Node, NodeName, OrgId, Role, Scope, SubjectId, TenantId,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgUnitOfWork};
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
        "rd_test_comments_{}_{}_{}",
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

/// Alice's drive with `report.txt`; Nina signed in to the tenant too, without
/// access to Alice's drive.
struct World {
    db: TestDb,
    services: Services,
    uow: Arc<PgUnitOfWork>,
    alice: RequestContext,
    nina: RequestContext,
    report: Node,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let uow = Arc::new(PgUnitOfWork::new(&db.db));
    let services = Services {
        uow: uow.clone(),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(uow.clone()),
        rate_limiter: Arc::new(rustdrive_postgres::PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let alice = sign_in(&services, "alice").await;
    let nina = sign_in(&services, "nina").await;
    let root = drives::list_drives(&services, &alice).await.unwrap()[0]
        .drive
        .root;
    let upload = SimpleUpload {
        target: rustdrive_domain::UploadTarget::NewFile {
            parent: root,
            name: NodeName::parse("report.txt").unwrap(),
        },
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"numbers"))])),
    };
    let report = simple_upload(&services, &alice, upload).await.unwrap().node;
    Some(World {
        db,
        services,
        uow,
        alice,
        nina,
        report,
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
    async fn post(&self, body: &str, parent: Option<CommentId>) -> Comment {
        let cmd = NewComment {
            node: self.report.id,
            body: body.into(),
            anchor: None,
            parent,
        };
        create_comment(&self.services, &self.alice, cmd)
            .await
            .unwrap()
    }

    /// Every thread as `(root, replies)`, newest root first.
    async fn shape(&self, resolved: Option<bool>) -> Vec<(CommentId, Vec<CommentId>)> {
        let page = PageRequest::first(100);
        let threads = list_comments(&self.services, &self.alice, self.report.id, resolved, &page)
            .await
            .unwrap();
        threads
            .items
            .iter()
            .map(|t| (t.root.id, t.replies.iter().map(|r| r.id).collect()))
            .collect()
    }

    async fn scalar(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }

    fn tenant(&self) -> TenantId {
        self.alice.tenant
    }
}

#[tokio::test]
async fn threads_round_trip_with_replies_mentions_pages_and_resolution() {
    let Some(w) = world().await else { return };
    let first = w.post("first @alice", None).await;
    let reply = w.post("a reply", Some(first.id)).await;
    let nested = w.post("to the reply", Some(reply.id)).await;
    let second = w.post("second", None).await;
    assert_eq!(nested.thread, first.id);

    assert_eq!(
        w.shape(None).await,
        [(second.id, vec![]), (first.id, vec![reply.id, nested.id])]
    );
    let stored = get_comment(&w.services, &w.alice, w.report.id, first.id)
        .await
        .unwrap();
    assert_eq!(stored, first);
    assert_eq!(stored.mentions, [SubjectId::new("alice")]);

    let page = PageRequest::first(1);
    let one = list_comments(&w.services, &w.alice, w.report.id, None, &page)
        .await
        .unwrap();
    assert_eq!(one.items[0].root.id, second.id);
    let next = PageRequest::after(one.next.unwrap(), 1);
    let two = list_comments(&w.services, &w.alice, w.report.id, None, &next)
        .await
        .unwrap();
    assert_eq!(two.items[0].root.id, first.id);
    assert_eq!(two.items[0].replies.len(), 2);
    assert!(two.next.is_none());

    let resolve = CommentChange {
        body: Some("first, edited".into()),
        resolved: Some(true),
    };
    let updated = update_comment(&w.services, &w.alice, w.report.id, first.id, resolve)
        .await
        .unwrap();
    assert_eq!(updated.mentions, Vec::<SubjectId>::new());
    assert_eq!(
        w.shape(Some(true)).await,
        [(first.id, vec![reply.id, nested.id])]
    );
    assert_eq!(w.shape(Some(false)).await, [(second.id, vec![])]);
    let stored = get_comment(&w.services, &w.alice, w.report.id, first.id)
        .await
        .unwrap();
    assert_eq!(stored, updated);
    assert_eq!(
        w.scalar("SELECT count(*) FROM comment_mentions").await,
        0,
        "the edit dropped the mention"
    );
    let events = w
        .scalar(
            "SELECT count(*) FROM events WHERE kind IN \
             ('comment.created', 'comment.updated', 'comment.resolved')",
        )
        .await;
    assert_eq!(events, 6);
}

#[tokio::test]
async fn a_deleted_root_stays_for_its_replies_and_goes_with_the_last_one() {
    let Some(w) = world().await else { return };
    let root = w.post("root", None).await;
    let reply = w.post("reply", Some(root.id)).await;

    delete_comment(&w.services, &w.alice, w.report.id, root.id)
        .await
        .unwrap();
    assert_eq!(w.shape(None).await, [(root.id, vec![reply.id])]);
    let tombstone = get_comment(&w.services, &w.alice, w.report.id, root.id)
        .await
        .unwrap();
    assert_eq!(
        (tombstone.body, tombstone.deleted_at.is_some()),
        (None, true)
    );

    delete_comment(&w.services, &w.alice, w.report.id, reply.id)
        .await
        .unwrap();
    assert_eq!(w.shape(None).await, []);
    assert_eq!(w.scalar("SELECT count(*) FROM comments").await, 0);
    let audited = w
        .scalar("SELECT count(*) FROM events WHERE kind = 'comment.deleted' AND audited")
        .await;
    assert_eq!(audited, 2);
}

#[tokio::test]
async fn a_mention_of_a_non_reader_writes_nothing() {
    let Some(w) = world().await else { return };
    let cmd = NewComment {
        node: w.report.id,
        body: "@nina @zed please look".into(),
        anchor: None,
        parent: None,
    };
    let err = create_comment(&w.services, &w.alice, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidMention);
    let users = [SubjectId::new("nina"), SubjectId::new("zed")];
    assert_eq!(err.extra(), Some(&ProblemExtra::Users(users.to_vec())));
    assert_eq!(w.scalar("SELECT count(*) FROM comments").await, 0);
    assert_eq!(
        w.scalar("SELECT count(*) FROM events WHERE kind = 'comment.created'")
            .await,
        0
    );

    // Nina cannot read the file at all: 404, not 403.
    let cmd = NewComment {
        node: w.report.id,
        body: "hi".into(),
        anchor: None,
        parent: None,
    };
    let err = create_comment(&w.services, &w.nina, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

/// A reply inserted while its root is being deleted waits for the root's lock (taken by the
/// reply count) and then fails with 409: it is never silently lost with the root.
#[tokio::test]
async fn a_reply_racing_its_roots_deletion_fails_instead_of_vanishing() {
    let Some(w) = world().await else { return };
    let root = w.post("root", None).await;
    let (tenant, node) = (w.tenant(), w.report.id);

    let mut deleting = w.uow.begin().await.unwrap();
    assert_eq!(
        deleting
            .comments()
            .reply_count(tenant, node, root.id)
            .await
            .unwrap(),
        0
    );
    let reply = reply_to(&root, "late");
    let uow = w.uow.clone();
    let racing = tokio::spawn(async move {
        let mut tx = uow.begin().await.unwrap();
        let inserted = tx.comments().insert(&reply).await;
        if inserted.is_ok() {
            tx.commit().await.unwrap();
        }
        inserted
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!racing.is_finished(), "the reply waits for the root's lock");
    assert!(
        deleting
            .comments()
            .delete(tenant, node, root.id)
            .await
            .unwrap()
    );
    deleting.commit().await.unwrap();

    let err = racing.await.unwrap().unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert_eq!(w.scalar("SELECT count(*) FROM comments").await, 0);
}

/// A reply committed while the root's deletion waits for its lock is counted, so the root is
/// kept as a tombstone rather than failing or taking the reply with it.
#[tokio::test]
async fn a_reply_committed_first_is_counted_by_the_deletion() {
    let Some(w) = world().await else { return };
    let root = w.post("root", None).await;
    let (tenant, node) = (w.tenant(), w.report.id);

    let mut replying = w.uow.begin().await.unwrap();
    replying
        .comments()
        .insert(&reply_to(&root, "early"))
        .await
        .unwrap();
    let uow = w.uow.clone();
    let root_id = root.id;
    let counting = tokio::spawn(async move {
        let mut tx = uow.begin().await.unwrap();
        let count = tx.comments().reply_count(tenant, node, root_id).await;
        tx.rollback().await.unwrap();
        count
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!counting.is_finished(), "the count waits for the reply");
    replying.commit().await.unwrap();
    assert_eq!(counting.await.unwrap().unwrap(), 1);

    let err = {
        let mut tx = w.uow.begin().await.unwrap();
        tx.comments()
            .delete(tenant, node, root.id)
            .await
            .unwrap_err()
    };
    assert_eq!(err.code(), ErrorCode::Conflict);
}

fn reply_to(root: &Comment, body: &str) -> Comment {
    Comment {
        id: CommentId::from_uuid(uuid::Uuid::now_v7()),
        parent: Some(root.id),
        body: Some(CommentBody::parse(body).unwrap()),
        mentions: Vec::new(),
        ..root.clone()
    }
}
