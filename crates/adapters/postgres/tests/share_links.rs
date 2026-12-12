//! Share links against PostgreSQL: the `share_links` repository, the link use cases over
//! `PgAuthz` and the tree's ltree paths, and the `rate_limits` limiter shared by api nodes.
//! The KMS and blob store are the in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::{RateKey, RateLimiter};
use rustdrive_application::usecases::links::{
    CreateLink, LinkRequest, create_link, download_through_link, list_link_children, list_links,
    open_link, revoke_link,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_crypto::Token;
use rustdrive_domain::{LinkRole, Node, NodeId, NodeName, OrgId, Rate, Role, Scope, SubjectId};
use rustdrive_postgres::catalog::CatalogDb;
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
        "rd_test_links_{}_{}_{}",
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
    // The rate-limit windows live in the catalog (phase 8, T3), here inside the same database.
    CatalogDb::within(&db).migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

/// Alice's drive with `root/A/B/report.txt` and `root/S`.
struct World {
    db: TestDb,
    services: Services,
    alice: RequestContext,
    root: NodeId,
    a: Node,
    b: Node,
    report: Node,
    sibling: Node,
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
    let a = folder(&services, &alice, root, "A").await;
    let b = folder(&services, &alice, a.id, "B").await;
    let sibling = folder(&services, &alice, root, "S").await;
    let upload = SimpleUpload {
        target: rustdrive_domain::UploadTarget::NewFile {
            parent: b.id,
            name: NodeName::parse("report.txt").unwrap(),
        },
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(
            b"quarterly numbers",
        ))])),
    };
    let report = simple_upload(&services, &alice, upload).await.unwrap().node;
    Some(World {
        db,
        services,
        alice,
        root,
        a,
        b,
        report,
        sibling,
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

async fn folder(s: &Services, ctx: &RequestContext, parent: NodeId, name: &str) -> Node {
    let cmd = tree::CreateFolder {
        parent,
        name: name.into(),
    };
    tree::create_folder(s, ctx, cmd).await.unwrap()
}

fn new_link(node: NodeId) -> CreateLink {
    CreateLink {
        node,
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    }
}

fn request(token: &str, node: Option<NodeId>) -> LinkRequest {
    LinkRequest {
        token: Token::decode(token).unwrap(),
        password: None,
        client_ip: Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7))),
        node,
        routed_to: None,
    }
}

impl World {
    async fn open_err(&self, req: &LinkRequest) -> ErrorCode {
        open_link(&self.services, req).await.unwrap_err().code()
    }

    async fn scalar(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_link_round_trips_and_stores_only_hashes() {
    let Some(w) = world().await else { return };
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        max_downloads: Some(5),
        expires_at: Some(time::OffsetDateTime::now_utc() + Duration::from_hours(24)),
        ..new_link(w.a.id)
    };
    let created = create_link(&w.services, &w.alice, cmd).await.unwrap();
    let page = list_links(&w.services, &w.alice, w.a.id, &PageRequest::first(10))
        .await
        .unwrap();
    let stored = &page.items[0];
    assert_eq!(stored.id, created.link.id);
    assert_eq!(
        stored.token_hash.0,
        Token::decode(&created.token).unwrap().hash()
    );
    assert!(
        stored
            .password_hash
            .as_deref()
            .unwrap()
            .starts_with("$argon2id$")
    );
    assert_eq!(stored.max_downloads, Some(5));
    assert_eq!(stored.role, LinkRole::View);
    let leaked = w
        .scalar("SELECT count(*) FROM share_links WHERE position('hunter2' in password_hash) > 0")
        .await;
    assert_eq!(leaked, 0);
    assert_eq!(
        w.scalar("SELECT count(*) FROM events WHERE kind = 'link.created' AND audited")
            .await,
        1
    );
}

#[tokio::test]
async fn links_page_newest_first() {
    let Some(w) = world().await else { return };
    let mut ids = Vec::new();
    for _ in 0..3 {
        let link = create_link(&w.services, &w.alice, new_link(w.a.id)).await;
        ids.push(link.unwrap().link.id);
    }
    ids.reverse();
    let mut seen = Vec::new();
    let mut page = PageRequest::first(2);
    loop {
        let got = list_links(&w.services, &w.alice, w.a.id, &page)
            .await
            .unwrap();
        seen.extend(got.items.iter().map(|l| l.id));
        match got.next {
            Some(cursor) => page = PageRequest::after(cursor, 2),
            None => break,
        }
    }
    assert_eq!(seen, ids);
}

#[tokio::test]
async fn a_link_browses_its_subtree_only() {
    let Some(w) = world().await else { return };
    let link = create_link(&w.services, &w.alice, new_link(w.a.id))
        .await
        .unwrap();
    let inner = open_link(&w.services, &request(&link.token, Some(w.b.id)))
        .await
        .unwrap();
    let children = list_link_children(&w.services, &inner, &PageRequest::first(10))
        .await
        .unwrap();
    let names: Vec<_> = children.items.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["report.txt"]);
    for outside in [w.root, w.sibling.id] {
        let req = request(&link.token, Some(outside));
        assert_eq!(w.open_err(&req).await, ErrorCode::NotFound);
    }
}

#[tokio::test]
async fn downloads_are_counted_up_to_the_cap_and_audited() {
    let Some(w) = world().await else { return };
    let cmd = CreateLink {
        max_downloads: Some(1),
        ..new_link(w.a.id)
    };
    let link = create_link(&w.services, &w.alice, cmd).await.unwrap();
    let req = request(&link.token, Some(w.report.id));
    let mut body = download_through_link(&w.services, &req)
        .await
        .unwrap()
        .opened
        .body;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(bytes, b"quarterly numbers");
    let err = download_through_link(&w.services, &req).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
    assert_eq!(
        w.scalar(
            "SELECT count(*) FROM events WHERE kind = 'link.downloaded' AND audited \
             AND payload->>'client_ip' = '198.51.100.7'"
        )
        .await,
        1
    );
    assert_eq!(w.scalar("SELECT downloads::int8 FROM share_links").await, 1);
}

#[tokio::test]
async fn revoked_and_trashed_links_are_gone() {
    let Some(w) = world().await else { return };
    let revoked = create_link(&w.services, &w.alice, new_link(w.a.id))
        .await
        .unwrap();
    revoke_link(&w.services, &w.alice, revoked.link.id)
        .await
        .unwrap();
    let req = request(&revoked.token, None);
    assert_eq!(w.open_err(&req).await, ErrorCode::LinkGone);

    let trashed = create_link(&w.services, &w.alice, new_link(w.b.id))
        .await
        .unwrap();
    tree::trash_node(&w.services, &w.alice, w.a.id)
        .await
        .unwrap();
    let req = request(&trashed.token, None);
    assert_eq!(w.open_err(&req).await, ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_link_whose_creator_lost_manage_is_gone() {
    let Some(w) = world().await else { return };
    let olga = sign_in(&w.services, "olga").await;
    let drive = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    let carl = sign_in(&w.services, "carl").await;
    let organizer = rustdrive_domain::DriveRole::Organizer;
    drives::put_member(
        &w.services,
        &olga,
        drive.id,
        carl.subject.clone(),
        organizer,
    )
    .await
    .unwrap();
    let link = create_link(&w.services, &carl, new_link(drive.root))
        .await
        .unwrap();
    open_link(&w.services, &request(&link.token, None))
        .await
        .unwrap();
    let member = rustdrive_domain::DriveRole::Member;
    drives::put_member(&w.services, &olga, drive.id, carl.subject.clone(), member)
        .await
        .unwrap();
    let req = request(&link.token, None);
    assert_eq!(w.open_err(&req).await, ErrorCode::LinkGone);
}

#[tokio::test]
async fn the_limiter_counts_across_nodes_and_check_takes_nothing() {
    let Some(db) = fresh_db().await else { return };
    let node_a = PgRateLimiter::new(&db.db);
    let node_b = PgRateLimiter::new(&db.db);
    let rate = Rate::per_minute(3);
    let key = RateKey::new("link.password", "link 198.51.100.7");

    node_a.require_unblocked(&key, rate).await.unwrap();
    node_a.require(&key, rate).await.unwrap();
    node_b.require(&key, rate).await.unwrap();
    node_b.require_unblocked(&key, rate).await.unwrap();
    node_a.require(&key, rate).await.unwrap();

    for node in [&node_b, &node_a] {
        let err = node.require_unblocked(&key, rate).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RateLimited);
        let wait = err.retry_after().unwrap();
        assert!(
            wait > Duration::ZERO && wait <= Duration::from_mins(1),
            "{wait:?}"
        );
    }
    let other = RateKey::new("link.password", "link 198.51.100.8");
    node_b.require(&other, rate).await.unwrap();
    let other_action = RateKey::new("link.open_failed", "link 198.51.100.7");
    node_b.require(&other_action, rate).await.unwrap();
}

#[tokio::test]
async fn a_new_window_starts_when_the_last_one_ends() {
    let Some(db) = fresh_db().await else { return };
    let limiter = PgRateLimiter::new(&db.db);
    let rate = Rate {
        burst: 1,
        per: Duration::from_millis(300),
    };
    let key = RateKey::new("request.upload", "198.51.100.7");
    limiter.require(&key, rate).await.unwrap();
    let err = limiter.require(&key, rate).await.unwrap_err();
    assert!(err.retry_after().unwrap() <= Duration::from_millis(300));
    tokio::time::sleep(Duration::from_millis(350)).await;
    limiter.require(&key, rate).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM rustdrive_catalog.rate_limits")
        .fetch_one(db.db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 1, "one row per key");
    let on_shard: bool = sqlx::query_scalar("SELECT to_regclass('public.rate_limits') IS NOT NULL")
        .fetch_one(db.db.pool())
        .await
        .unwrap();
    assert!(!on_shard, "the shard's table is dropped (1210)");
}

#[tokio::test]
async fn wrong_passwords_are_limited_on_postgres() {
    let Some(w) = world().await else { return };
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        ..new_link(w.a.id)
    };
    let link = create_link(&w.services, &w.alice, cmd).await.unwrap();
    let mut wrong = request(&link.token, None);
    wrong.password = Some("guess".into());
    for _ in 0..10 {
        assert_eq!(w.open_err(&wrong).await, ErrorCode::PasswordRequired);
    }
    let mut right = request(&link.token, None);
    right.password = Some("hunter2".into());
    assert_eq!(w.open_err(&right).await, ErrorCode::RateLimited);
}

#[tokio::test]
async fn a_released_permit_is_one_hit_less() {
    let Some(db) = fresh_db().await else { return };
    let limiter = PgRateLimiter::new(&db.db);
    let rate = Rate::per_minute(2);
    let key = RateKey::new("link.password", "link 198.51.100.7");
    limiter.require(&key, rate).await.unwrap();
    limiter.release(&key, rate).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM rustdrive_catalog.rate_limits")
        .fetch_one(db.db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0, "the last hit of a window deletes it");
    limiter.require(&key, rate).await.unwrap();
    limiter.require(&key, rate).await.unwrap();
    limiter.release(&key, rate).await.unwrap();
    limiter.require(&key, rate).await.unwrap();
    let err = limiter.require(&key, rate).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
    // A refused hit counts too (it was an attempt past the limit), so one permit given back
    // does not unblock the key; the remembered block is dropped all the same.
    limiter.release(&key, rate).await.unwrap();
    let err = limiter.require_unblocked(&key, rate).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::RateLimited);
}

/// Guesses sent at once are counted when they arrive: no more than the limit are checked,
/// whatever their number.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_wrong_passwords_are_checked_up_to_the_limit_only() {
    let Some(mut w) = world().await else { return };
    w.services.settings.links.password_attempts = Rate::per_minute(3);
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        ..new_link(w.a.id)
    };
    let link = create_link(&w.services, &w.alice, cmd).await.unwrap();
    let checks = w.services.settings.links.password_checks.clone();
    let before = checks.runs();
    let services = Arc::new(w.services.clone());
    let guesses: Vec<_> = (0..8)
        .map(|_| {
            let services = services.clone();
            let mut req = request(&link.token, None);
            req.password = Some("guess".into());
            tokio::spawn(async move { open_link(&services, &req).await.unwrap_err().code() })
        })
        .collect();
    let mut codes = Vec::new();
    for guess in guesses {
        codes.push(guess.await.unwrap());
    }
    let checked = codes
        .iter()
        .filter(|c| **c == ErrorCode::PasswordRequired)
        .count();
    let limited = codes
        .iter()
        .filter(|c| **c == ErrorCode::RateLimited)
        .count();
    let busy = codes
        .iter()
        .filter(|c| **c == ErrorCode::Unavailable)
        .count();
    assert_eq!(checked + limited + busy, 8, "{codes:?}");
    assert!(checked <= 3 && limited >= 5, "{codes:?}");
    assert_eq!(checks.runs() - before, checked as u64, "{codes:?}");
}

#[tokio::test]
async fn a_right_password_costs_no_attempt() {
    let Some(mut w) = world().await else { return };
    w.services.settings.links.password_attempts = Rate::per_minute(2);
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        ..new_link(w.a.id)
    };
    let link = create_link(&w.services, &w.alice, cmd).await.unwrap();
    let mut right = request(&link.token, None);
    right.password = Some("hunter2".into());
    for _ in 0..5 {
        open_link(&w.services, &right).await.unwrap();
    }
    let mut wrong = request(&link.token, None);
    wrong.password = Some("guess".into());
    for _ in 0..2 {
        assert_eq!(w.open_err(&wrong).await, ErrorCode::PasswordRequired);
    }
    assert_eq!(w.open_err(&right).await, ErrorCode::RateLimited);
}
