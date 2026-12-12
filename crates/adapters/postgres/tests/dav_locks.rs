//! WebDAV locks against PostgreSQL (task 3.4, decision C14 of D-4a.6): the `covering` and
//! `inside` queries behind `ensure_writable` and `ensure_detachable`, expiry, refresh and the
//! sweep's batches, and two nodes (two unit-of-work stacks over one database) where a lock
//! taken through one is enforced by the other, on WebDAV and on the REST write use cases.
//! Authorization is the Postgres fallback (`PgAuthz`); the KMS and blob store are the
//! in-memory fakes.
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
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::dav_locks::{self, LockRequest};
use rustdrive_application::usecases::object_paths::Resolved;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    DavLock, KeyId, LockDepth, LockScope, LockToken, Node, NodeId, NodeName, OrgId, Role, Scope,
    SubjectId, Timestamp, UploadTarget,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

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
        "rd_test_dav_locks_{}_{}_{}",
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

/// One application node over the shared database.
fn node_services(db: &Database) -> Services {
    let kms = Arc::new(FakeKms);
    Services {
        uow: Arc::new(PgUnitOfWork::new(db)),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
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
        settings: Settings::default(),
    }
}

/// Alice's drive with `root/A/B/report.txt`, served by two nodes.
struct World {
    _db: TestDb,
    node1: Services,
    node2: Services,
    alice: RequestContext,
    root: NodeId,
    a: Node,
    b: Node,
    file: Node,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let node1 = node_services(&db.db);
    let node2 = node_services(&db.db);
    let alice = sign_in(&node1, "acme", "alice").await;
    let root = drives::list_drives(&node1, &alice).await.unwrap()[0]
        .drive
        .root;
    let a = folder(&node1, &alice, root, "A").await;
    let b = folder(&node1, &alice, a.id, "B").await;
    let cmd = SimpleUpload {
        target: UploadTarget::NewFile {
            parent: b.id,
            name: NodeName::parse("report.txt").unwrap(),
        },
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"v1"))])),
    };
    let file = simple_upload(&node1, &alice, cmd).await.unwrap().node;
    Some(World {
        _db: db,
        node1,
        node2,
        alice,
        root,
        a,
        b,
        file,
    })
}

async fn folder(s: &Services, ctx: &RequestContext, parent: NodeId, name: &str) -> Node {
    let cmd = tree::CreateFolder {
        parent,
        name: name.into(),
    };
    let view = tree::create_folder(s, ctx, cmd).await.unwrap();
    let mut tx = s.uow.begin().await.unwrap();
    tx.tree().get(ctx.tenant, view.id).await.unwrap().unwrap()
}

async fn sign_in(services: &Services, org: &str, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new(org),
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

fn principal(ctx: &RequestContext) -> Principal {
    Principal {
        ctx: ctx.clone(),
        scope: CredentialScope::UNRESTRICTED,
        key_id: KeyId::generate(&[1; KeyId::RANDOM_BYTES]),
    }
}

/// Now, at the microsecond precision PostgreSQL keeps: Linux clocks give nanoseconds, so a
/// lock read back would otherwise differ from the one written.
fn now() -> Timestamp {
    let t = Timestamp::now_utc();
    t.replace_nanosecond(t.microsecond() * 1_000).unwrap()
}

impl World {
    /// Inserts a lock held by `owner` that expires `ttl` seconds from now.
    async fn insert(&self, node: NodeId, owner: &str, depth: LockDepth, ttl: i64) -> DavLock {
        let lock = DavLock {
            tenant: self.alice.tenant,
            token: LockToken::new(Uuid::new_v4()),
            node,
            owner: SubjectId::new(owner),
            owner_info: Some("<D:href>x</D:href>".into()),
            scope: LockScope::Exclusive,
            depth,
            expires_at: now() + time::Duration::seconds(ttl),
        };
        let mut tx = self.node1.uow.begin().await.unwrap();
        tx.dav_locks().insert(&lock).await.unwrap();
        tx.commit().await.unwrap();
        lock
    }

    async fn covering(&self, node: NodeId) -> Vec<LockToken> {
        let mut tx = self.node2.uow.begin().await.unwrap();
        let locks = tx.dav_locks().covering(self.alice.tenant, node, now());
        tokens(locks.await.unwrap())
    }

    async fn inside(&self, node: NodeId) -> Vec<LockToken> {
        let mut tx = self.node2.uow.begin().await.unwrap();
        let locks = tx.dav_locks().inside(self.alice.tenant, node, now());
        tokens(locks.await.unwrap())
    }

    async fn rename(&self, s: &Services, node: NodeId, name: &str) -> Result<(), ErrorCode> {
        let mut cmd = tree::UpdateNode::new(node);
        cmd.name = Some(name.into());
        tree::update_node(s, &self.alice, cmd, |_| Ok(()))
            .await
            .map(drop)
            .map_err(|e| e.code())
    }
}

fn tokens(locks: Vec<DavLock>) -> Vec<LockToken> {
    let mut tokens: Vec<LockToken> = locks.into_iter().map(|l| l.token).collect();
    tokens.sort();
    tokens
}

fn sorted(mut tokens: Vec<LockToken>) -> Vec<LockToken> {
    tokens.sort();
    tokens
}

#[tokio::test]
async fn covering_is_the_nodes_own_and_its_ancestors_deep_locks() {
    let Some(w) = world().await else { return };
    let own = w.insert(w.file.id, "bob", LockDepth::Zero, 60).await;
    let deep = w.insert(w.a.id, "bob", LockDepth::Infinity, 60).await;
    let shallow = w.insert(w.b.id, "bob", LockDepth::Zero, 60).await;
    w.insert(w.root, "bob", LockDepth::Infinity, -1).await;
    assert_eq!(
        w.covering(w.file.id).await,
        sorted(vec![own.token.clone(), deep.token.clone()]),
        "B's depth-0 lock and the expired root lock do not cover the file"
    );
    assert_eq!(
        w.covering(w.b.id).await,
        sorted(vec![deep.token.clone(), shallow.token])
    );
    let mut tx = w.node2.uow.begin().await.unwrap();
    let got = tx
        .dav_locks()
        .get(w.alice.tenant, &own.token)
        .await
        .unwrap();
    assert_eq!(got.unwrap(), own, "a lock round-trips");
}

#[tokio::test]
async fn inside_is_every_live_lock_below_the_node() {
    let Some(w) = world().await else { return };
    let in_b = w.insert(w.b.id, "bob", LockDepth::Zero, 60).await;
    let on_file = w.insert(w.file.id, "bob", LockDepth::Infinity, 60).await;
    w.insert(w.a.id, "bob", LockDepth::Infinity, 60).await;
    w.insert(w.file.id, "carol", LockDepth::Zero, -1).await;
    assert_eq!(
        w.inside(w.a.id).await,
        sorted(vec![in_b.token, on_file.token.clone()]),
        "not A's own lock, not the expired one"
    );
    assert_eq!(w.inside(w.b.id).await, vec![on_file.token]);
    assert_eq!(w.inside(w.file.id).await, Vec::<LockToken>::new());
}

#[tokio::test]
async fn refresh_delete_and_the_sweep() {
    let Some(w) = world().await else { return };
    let live = w.insert(w.file.id, "bob", LockDepth::Zero, 60).await;
    for _ in 0..3 {
        w.insert(w.file.id, "bob", LockDepth::Zero, -10).await;
    }
    let tenant = w.alice.tenant;
    let mut tx = w.node1.uow.begin().await.unwrap();
    let later = now() + time::Duration::hours(1);
    assert!(
        tx.dav_locks()
            .refresh(tenant, &live.token, later)
            .await
            .unwrap()
    );
    let missing = LockToken::new(Uuid::new_v4());
    assert!(
        !tx.dav_locks()
            .refresh(tenant, &missing, later)
            .await
            .unwrap()
    );
    assert_eq!(tx.dav_locks().delete_expired(now(), 2).await.unwrap(), 2);
    assert_eq!(tx.dav_locks().delete_expired(now(), 2).await.unwrap(), 1);
    assert_eq!(tx.dav_locks().delete_expired(now(), 2).await.unwrap(), 0);
    let kept = tx
        .dav_locks()
        .get(tenant, &live.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.expires_at.unix_timestamp(), later.unix_timestamp());
    assert!(tx.dav_locks().delete(tenant, &live.token).await.unwrap());
    assert!(!tx.dav_locks().delete(tenant, &live.token).await.unwrap());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_lock_taken_on_node_1_is_enforced_on_node_2() {
    let Some(w) = world().await else { return };
    let alice = principal(&w.alice);
    let bob_ctx = RequestContext {
        subject: SubjectId::new("bob"),
        ..w.alice.clone()
    };
    let bob = principal(&bob_ctx);
    let req = LockRequest {
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Zero,
        timeout: Some(Duration::from_secs(60)),
        tokens: Vec::new(),
    };
    let target = Resolved::Found(w.file.clone());
    let max = Duration::from_secs(3600);
    let held = dav_locks::lock(&w.node1, &alice, &target, req.clone(), max)
        .await
        .unwrap();
    let again = dav_locks::lock(&w.node2, &alice, &target, req, max).await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::Locked);
    let blocking = dav_locks::conflicting(&w.node2, &bob, &target, false, &[]).await;
    assert_eq!(blocking.unwrap().unwrap().token, held.token);
    let token = [held.token.to_string()];
    let blocking = dav_locks::conflicting(&w.node2, &alice, &target, false, &token).await;
    assert!(blocking.unwrap().is_none(), "the owner with the token");
    let names = dav_locks::token_names_lock(&w.node2, &alice, &target, &token).await;
    assert!(names.unwrap());
    // Bob cannot read Alice's file: 404 (a reader's foreign UNLOCK is 403, see the
    // application and WebDAV tests).
    let err = dav_locks::unlock(&w.node2, &bob, &target, &token[0]).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    assert!(
        dav_locks::unlock(&w.node2, &alice, &target, &token[0])
            .await
            .unwrap()
    );
    assert_eq!(w.covering(w.file.id).await, Vec::<LockToken>::new());
}

#[tokio::test]
async fn rest_writes_honor_locks_from_another_node() {
    let Some(w) = world().await else { return };
    w.insert(w.file.id, "bob", LockDepth::Zero, 60).await;
    assert_eq!(
        w.rename(&w.node2, w.file.id, "x.txt").await,
        Err(ErrorCode::Locked)
    );
    let mut tx = w.node2.uow.begin().await.unwrap();
    let kept = tx.tree().get(w.alice.tenant, w.file.id).await.unwrap();
    let kept = kept.unwrap();
    assert_eq!(kept.name.as_str(), "report.txt", "the file is unchanged");
    assert_eq!(kept.parent, Some(w.b.id));
    drop(tx);
    let err = tree::trash_node(&w.node2, &w.alice, w.a.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Locked, "a lock inside the subtree");
}

#[tokio::test]
async fn the_lock_owners_rest_writes_pass() {
    let Some(w) = world().await else { return };
    w.insert(w.b.id, "alice", LockDepth::Infinity, 60).await;
    assert_eq!(w.rename(&w.node2, w.file.id, "x.txt").await, Ok(()));
}

#[tokio::test]
async fn expired_locks_no_longer_block() {
    let Some(w) = world().await else { return };
    // Long enough that a slow runner still renames before the lock expires.
    let ttl = 5;
    w.insert(w.file.id, "bob", LockDepth::Zero, ttl).await;
    assert_eq!(
        w.rename(&w.node2, w.file.id, "x.txt").await,
        Err(ErrorCode::Locked)
    );
    tokio::time::sleep(Duration::from_secs(ttl.unsigned_abs() + 1)).await;
    assert_eq!(w.rename(&w.node2, w.file.id, "x.txt").await, Ok(()));
}

#[tokio::test]
async fn concurrent_exclusive_locks_from_two_nodes_grant_one() {
    let Some(w) = world().await else { return };
    let alice = principal(&w.alice);
    let req = LockRequest {
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Infinity,
        timeout: Some(Duration::from_secs(60)),
        tokens: Vec::new(),
    };
    let max = Duration::from_secs(3600);
    for _ in 0..5 {
        // A deep lock on the folder and one on the file below it, taken at once.
        let (folder, file) = (
            Resolved::Found(w.b.clone()),
            Resolved::Found(w.file.clone()),
        );
        let (on_folder, on_file) = tokio::join!(
            dav_locks::lock(&w.node1, &alice, &folder, req.clone(), max),
            dav_locks::lock(&w.node2, &alice, &file, req.clone(), max),
        );
        let granted: Vec<DavLock> = [on_folder, on_file]
            .into_iter()
            .filter_map(|taken| match taken {
                Ok(lock) => Some(lock),
                Err(err) => {
                    assert_eq!(err.code(), ErrorCode::Locked);
                    None
                }
            })
            .collect();
        assert_eq!(granted.len(), 1, "exactly one of two conflicting locks");
        let mut tx = w.node1.uow.begin().await.unwrap();
        tx.dav_locks()
            .delete(w.alice.tenant, &granted[0].token)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}
