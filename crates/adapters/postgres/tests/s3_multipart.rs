//! S3 multipart uploads against PostgreSQL (task 2.5): parts out of order through two nodes, a
//! resent part, completion, abort, the expiry sweep, and the staged objects of parts whose rows
//! went with their bucket's root (migration 0730's trigger). The KMS and blob store are the
//! in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::naming::is_staging_key;
use rustdrive_application::content::{ContentKeys, MIN_PART_SIZE};
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::fakes::{
    FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeSingletonLock,
};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::blob_store::ByteStream;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{MultipartPart, SingletonLock};
use rustdrive_application::usecases::download::{locate, open};
use rustdrive_application::usecases::s3_multipart::{
    CompleteError, CompleteMultipart, MultipartExpiry, NewMultipart, NewPart, ObjectMetadata,
    RequestedPart, UploadRef, abort_multipart, complete_multipart, create_multipart,
    finish_completion, list_parts, prepare_completion, upload_part,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{KeyId, MultipartId, Node, OrgId, Role, Scope, SubjectId};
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
        "rd_test_s3mp_{}_{}_{}",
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

/// Two nodes over one database and one blob store, and alice's bucket: a folder of her drive.
struct World {
    db: TestDb,
    nodes: [Services; 2],
    blobs: Arc<FakeBlobStore>,
    alice: Principal,
    bucket: Node,
}

fn services(db: &Database, blobs: Arc<FakeBlobStore>) -> Services {
    let kms = Arc::new(FakeKms);
    Services {
        uow: Arc::new(PgUnitOfWork::new(db)),
        authz: Arc::new(PgAuthz::new(db)),
        blobs,
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(db))),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings {
            // Completion takes the streaming resumable path above this.
            simple_upload_max_bytes: 1024 * 1024,
            ..Settings::default()
        },
    }
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let blobs = Arc::new(FakeBlobStore::default());
    let nodes = [
        services(&db.db, blobs.clone()),
        services(&db.db, blobs.clone()),
    ];
    let ctx = sign_in(&nodes[0], "alice").await;
    let root = drives::list_drives(&nodes[0], &ctx).await.unwrap()[0]
        .drive
        .root;
    let cmd = tree::CreateFolder {
        parent: root,
        name: "bucket".into(),
    };
    let bucket = tree::create_folder(&nodes[0], &ctx, cmd).await.unwrap();
    let alice = Principal {
        ctx,
        scope: CredentialScope::UNRESTRICTED,
        key_id: KeyId::generate(&[1; KeyId::RANDOM_BYTES]),
    };
    Some(World {
        db,
        nodes,
        blobs,
        alice,
        bucket,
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

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i % 251).unwrap().wrapping_add(seed))
        .collect()
}

fn body(data: &[u8]) -> ByteStream {
    let pieces: Vec<_> = data
        .chunks(64 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures::stream::iter(pieces))
}

impl World {
    async fn create(&self, key: &str) -> UploadRef {
        let cmd = NewMultipart {
            root: self.bucket.clone(),
            key: key.into(),
            mime_type: None,
            metadata: ObjectMetadata::default(),
            expiry: Duration::from_hours(1),
        };
        let upload = create_multipart(&self.nodes[0], &self.alice, cmd)
            .await
            .unwrap();
        UploadRef {
            upload: upload.id,
            root: self.bucket.id,
            key: key.into(),
        }
    }

    async fn part(
        &self,
        node: usize,
        upload: &UploadRef,
        number: u16,
        data: &[u8],
    ) -> MultipartPart {
        let cmd = NewPart {
            upload: upload.clone(),
            number,
            body: body(data),
        };
        upload_part(&self.nodes[node], &self.alice, cmd)
            .await
            .unwrap()
    }

    async fn tick_expiry(&self) {
        let s = &self.nodes[1];
        let task = MultipartExpiry::new(s.uow.clone(), s.blobs.clone(), s.clock.clone());
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
        task.tick(guard.as_mut()).await.unwrap();
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }

    /// Every object under the staging prefix.
    fn staged(&self) -> Vec<String> {
        self.blobs
            .keys()
            .into_iter()
            .filter(|k| is_staging_key(k))
            .collect()
    }

    fn present(&self, parts: &[MultipartPart]) -> usize {
        parts
            .iter()
            .filter(|p| self.blobs.object(&p.staging_key).is_some())
            .count()
    }
}

#[tokio::test]
async fn parts_out_of_order_through_two_nodes_complete_in_order() {
    let Some(w) = world().await else { return };
    let upload = w.create("videos/a.bin").await;
    let one = pattern(MIN_PART_SIZE, 1);
    let two = pattern(1000, 2);

    let p2 = w.part(1, &upload, 2, &two).await;
    let stale = w.part(0, &upload, 1, b"resent").await;
    let p1 = w.part(1, &upload, 1, &one).await;
    assert_eq!(
        w.present(std::slice::from_ref(&stale)),
        0,
        "the resent part's object is gone"
    );
    assert_eq!(w.count("SELECT count(*) FROM s3_multipart_parts").await, 2);

    let listed = list_parts(&w.nodes[0], &w.alice, &upload, 0, 1000)
        .await
        .unwrap();
    let numbers: Vec<_> = listed.parts.iter().map(|p| p.number).collect();
    assert_eq!(numbers, [1, 2]);

    let requested = [&p1, &p2]
        .iter()
        .map(|p| RequestedPart {
            number: p.number,
            etag: p.etag.clone(),
        })
        .collect();
    let cmd = CompleteMultipart {
        upload: upload.clone(),
        parts: requested,
    };
    let done = complete_multipart(&w.nodes[0], &w.alice, cmd)
        .await
        .unwrap();

    let s = &w.nodes[1];
    assert!(done.metadata_error.is_none());
    let file = locate(s, &w.alice.ctx, done.uploaded.node.id, None)
        .await
        .unwrap();
    let opened = open(s, &file, None).await.unwrap();
    let chunks: Vec<Bytes> = opened.body.try_collect().await.unwrap();
    assert_eq!(chunks.concat(), [one, two].concat());
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_uploads").await,
        0
    );
    assert_eq!(w.present(&[p1, p2]), 0, "the staged parts are deleted");

    w.tick_expiry().await;
    assert_eq!(w.staged(), Vec::<String>::new(), "nothing is left staged");
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_orphans").await,
        0
    );
}

#[tokio::test]
async fn abort_leaves_no_rows_and_no_staged_object() {
    let Some(w) = world().await else { return };
    let upload = w.create("a.bin").await;
    let parts = [
        w.part(0, &upload, 1, b"one").await,
        w.part(1, &upload, 2, b"two").await,
    ];

    abort_multipart(&w.nodes[1], &w.alice, &upload)
        .await
        .unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_uploads").await,
        0
    );
    assert_eq!(w.count("SELECT count(*) FROM s3_multipart_parts").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM versions").await, 0);
    assert_eq!(w.present(&parts), 0);
    assert_eq!(w.staged(), Vec::<String>::new());

    let err = abort_multipart(&w.nodes[0], &w.alice, &upload)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let cmd = NewPart {
        upload: upload.clone(),
        number: 3,
        body: body(b"late"),
    };
    let err = upload_part(&w.nodes[0], &w.alice, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_part_for_a_missing_upload_is_not_found() {
    let Some(w) = world().await else { return };
    let mut tx = w.nodes[0].uow.begin().await.unwrap();
    let part = MultipartPart {
        tenant: w.alice.ctx.tenant,
        upload: MultipartId::from_uuid(uuid::Uuid::now_v7()),
        number: 1,
        size: 1,
        etag: "e".into(),
        staging_key: "staging/x".into(),
        created_at: time::OffsetDateTime::now_utc(),
    };
    let err = tx.s3_multipart().put_part(&part).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn expiry_forgets_expired_uploads_and_their_objects() {
    let Some(w) = world().await else { return };
    let old = w.create("old.bin").await;
    let old_part = w.part(0, &old, 1, b"old").await;
    let fresh = w.create("fresh.bin").await;
    let fresh_part = w.part(0, &fresh, 1, b"fresh").await;
    sqlx::query(
        "UPDATE s3_multipart_uploads SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(old.upload.as_uuid())
    .execute(w.db.db.pool())
    .await
    .unwrap();

    w.tick_expiry().await;
    let left: Vec<String> = sqlx::query_scalar("SELECT object_key FROM s3_multipart_uploads")
        .fetch_all(w.db.db.pool())
        .await
        .unwrap();
    assert_eq!(left, ["fresh.bin"]);
    assert_eq!(w.present(&[old_part]), 0);
    assert_eq!(w.present(&[fresh_part]), 1);
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_orphans").await,
        0
    );
}

/// The W1 review's case: deleting the bucket's root for good drops the uploads and parts by
/// cascade; the trigger records the parts, and the sweep deletes their objects.
#[tokio::test]
async fn parts_dropped_with_their_root_are_swept() {
    let Some(w) = world().await else { return };
    let upload = w.create("a.bin").await;
    let parts = [
        w.part(0, &upload, 1, b"one").await,
        w.part(0, &upload, 2, b"two").await,
    ];

    sqlx::query("DELETE FROM nodes WHERE id = $1")
        .bind(w.bucket.id.as_uuid())
        .execute(w.db.db.pool())
        .await
        .unwrap();
    assert_eq!(w.count("SELECT count(*) FROM s3_multipart_parts").await, 0);
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_orphans").await,
        2
    );
    assert_eq!(w.present(&parts), 2, "nothing deleted the objects yet");

    w.tick_expiry().await;
    assert_eq!(w.present(&parts), 0);
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_orphans").await,
        0
    );
}

/// A resent part replaces its row's staging key; the trigger records the replaced key, so the
/// sweep deletes its object even when the caller's own deletion never happened.
#[tokio::test]
async fn a_replaced_staging_key_is_recorded_as_orphaned() {
    let Some(w) = world().await else { return };
    let upload = w.create("a.bin").await;
    let first = w.part(0, &upload, 1, b"first").await;
    let mut resent = first.clone();
    resent.staging_key = "staging/resent".into();
    // Straight through the repository: the replaced object is not deleted.
    let mut tx = w.nodes[0].uow.begin().await.unwrap();
    let replaced = tx.s3_multipart().put_part(&resent).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        replaced.map(|p| p.staging_key),
        Some(first.staging_key.clone())
    );
    let orphans: Vec<String> = sqlx::query_scalar("SELECT staging_key FROM s3_multipart_orphans")
        .fetch_all(w.db.db.pool())
        .await
        .unwrap();
    assert_eq!(orphans, std::slice::from_ref(&first.staging_key));

    // The same key again is no replacement.
    let mut tx = w.nodes[0].uow.begin().await.unwrap();
    tx.s3_multipart().put_part(&resent).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM s3_multipart_orphans").await,
        1
    );

    assert_eq!(w.present(std::slice::from_ref(&first)), 1);
    w.tick_expiry().await;
    assert_eq!(w.present(&[first]), 0);
}

#[tokio::test]
async fn a_completion_claim_is_exclusive_until_released_or_lapsed() {
    let Some(w) = world().await else { return };
    let upload = w.create("a.bin").await;
    let (tenant, id) = (w.alice.ctx.tenant, upload.upload);
    let (a, b) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let now = time::OffsetDateTime::now_utc();
    let hour = Duration::from_hours(1);
    let mut tx = w.nodes[0].uow.begin().await.unwrap();
    let repo = tx.s3_multipart();
    assert!(
        repo.claim_completion(tenant, id, a, now, now + hour)
            .await
            .unwrap()
    );
    assert!(
        !repo
            .claim_completion(tenant, id, b, now, now + hour)
            .await
            .unwrap()
    );
    assert!(
        repo.claim_completion(tenant, id, a, now, now + hour)
            .await
            .unwrap(),
        "the holder renews"
    );
    let later = now + hour + Duration::from_secs(1);
    assert!(
        repo.claim_completion(tenant, id, b, later, later + hour)
            .await
            .unwrap(),
        "a lapsed claim is taken over"
    );
    repo.release_completion(tenant, id, a).await.unwrap();
    assert!(
        !repo
            .claim_completion(tenant, id, a, later, later + hour)
            .await
            .unwrap(),
        "only the holder releases"
    );
    repo.release_completion(tenant, id, b).await.unwrap();
    assert!(
        repo.claim_completion(tenant, id, a, later, later + hour)
            .await
            .unwrap()
    );
    let missing = rustdrive_domain::MultipartId::from_uuid(uuid::Uuid::now_v7());
    assert!(
        !repo
            .claim_completion(tenant, missing, a, now, now + hour)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_second_node_cannot_complete_an_upload_being_completed() {
    let Some(w) = world().await else { return };
    let upload = w.create("a.bin").await;
    let p1 = w.part(0, &upload, 1, b"once").await;
    let cmd = CompleteMultipart {
        upload: upload.clone(),
        parts: vec![RequestedPart {
            number: 1,
            etag: p1.etag.clone(),
        }],
    };
    let first = prepare_completion(&w.nodes[0], &w.alice, cmd.clone())
        .await
        .unwrap();
    let second = prepare_completion(&w.nodes[1], &w.alice, cmd).await;
    assert!(
        matches!(&second, Err(CompleteError::App(e)) if e.code() == ErrorCode::Conflict),
        "{second:?}"
    );
    finish_completion(&w.nodes[0], &w.alice, first)
        .await
        .unwrap();
    assert_eq!(w.count("SELECT count(*) FROM versions").await, 1);
}
