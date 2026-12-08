//! Sites and their snapshots against PostgreSQL (`sites`, `site_snapshots`,
//! `site_snapshot_files`, migration 0904; task 5.1 of phase 6): a site round-trips, a live slug
//! is unique across tenants (409 `slug_taken`) and free again once unpublished, one live site
//! per folder, the list pages newest first per publisher, a snapshot's files are found by path
//! and by directory range, published IPFS sites are walked by ID, and an overlong upload MIME
//! type is planned to fit the snapshot column.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::sites::snapshot::served_mime_type;
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{
    BlobId, Cid, IpnsName, KekVersion, NodeId, Site, SiteId, SitePath, SiteSlug, SiteSnapshot,
    SiteState, SiteTarget, SnapshotFile, SnapshotId, SubjectId, TenantId, Timestamp, VersionId,
};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl TestDb {
    async fn new() -> Option<Self> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
        let name = format!(
            "rd_test_sites_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_sites_` plus digits and underscores, so interpolating it is safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let db = Database::connect_lazy(&DbSettings {
            url: format!("{base}/{name}"),
            max_connections: 2,
        })
        .unwrap();
        db.migrate().await.unwrap();
        Some(Self {
            db,
            admin_url,
            name,
        })
    }

    async fn drop(self) {
        self.db.pool().close().await;
        let mut admin = sqlx::PgConnection::connect(&self.admin_url).await.unwrap();
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}

async fn seed_tenant(db: &Database) -> TenantId {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(id.simple().to_string())
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

/// Microsecond precision, as Postgres stores it.
fn at(seconds: i64) -> Timestamp {
    Timestamp::from_unix_timestamp(1_800_000_000 + seconds).unwrap()
}

fn site(tenant: TenantId, slug: &str, target: SiteTarget, seconds: i64) -> Site {
    Site {
        id: SiteId::from_uuid(Uuid::now_v7()),
        tenant,
        folder: NodeId::from_uuid(Uuid::now_v7()),
        slug: SiteSlug::parse(slug, &[]).unwrap(),
        target,
        state: SiteState::Published,
        current_snapshot: None,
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
        published_by: SubjectId::new("alice"),
        published_at: at(seconds),
        unpublished_at: None,
    }
}

async fn insert(uow: &PgUnitOfWork, site: &Site) -> Result<(), ErrorCode> {
    let mut tx = uow.begin().await.unwrap();
    tx.sites().insert(site).await.map_err(|e| e.code())?;
    tx.commit().await.unwrap();
    Ok(())
}

#[tokio::test]
async fn sites_round_trip_and_slugs_are_unique_across_tenants() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let (acme, globex) = (seed_tenant(&test.db).await, seed_tenant(&test.db).await);
    let uow = PgUnitOfWork::new(&test.db);
    let mut ipfs = site(acme, "docs", SiteTarget::Ipfs, 0);
    ipfs.custom_domain = Some("docs.example.com".into());
    ipfs.sealed_ipns_key = Some(vec![1, 2, 3]);
    ipfs.ipns_kek_version = Some(KekVersion(1));
    ipfs.ipns_name = Some(
        IpnsName::parse("k51qzi5uqu5dlvj2baxnqndepeb86cbk3ng7n3i46uzyxzyqj2xjonzllnv0v8").unwrap(),
    );
    ipfs.ipfs_root_cid =
        Some(Cid::parse("bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku").unwrap());
    ipfs.spa_fallback = true;
    insert(&uow, &ipfs).await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.sites().get(acme, ipfs.id).await.unwrap(),
        Some(ipfs.clone())
    );
    assert_eq!(
        tx.sites().by_slug(&ipfs.slug).await.unwrap(),
        Some(ipfs.clone())
    );
    let live = tx.sites().live_for_folder(acme, ipfs.folder).await.unwrap();
    assert_eq!(live, Some(ipfs.clone()));
    assert_eq!(tx.sites().get(globex, ipfs.id).await.unwrap(), None);
    tx.rollback().await.unwrap();

    // Another tenant cannot take the slug while the site is live.
    let theirs = site(globex, "docs", SiteTarget::Rustdrive, 1);
    assert_eq!(insert(&uow, &theirs).await, Err(ErrorCode::SlugTaken));
    // One live site per folder.
    let mut second = site(acme, "docs-two", SiteTarget::Rustdrive, 1);
    second.folder = ipfs.folder;
    assert_eq!(insert(&uow, &second).await, Err(ErrorCode::Conflict));

    // Unpublished, the slug and the folder are free again.
    let mut gone = ipfs.clone();
    gone.state = SiteState::Unpublished;
    gone.unpublished_at = Some(at(2));
    let mut tx = uow.begin().await.unwrap();
    assert!(tx.sites().update(&gone).await.unwrap());
    tx.commit().await.unwrap();
    insert(&uow, &theirs).await.unwrap();
    insert(&uow, &second).await.unwrap();
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.sites().by_slug(&ipfs.slug).await.unwrap(),
        Some(theirs.clone())
    );
    // An update onto a taken slug is refused too.
    let mut clash = second.clone();
    clash.slug = theirs.slug.clone();
    let err = tx.sites().update(&clash).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::SlugTaken);
    tx.rollback().await.unwrap();
    let mut tx = uow.begin().await.unwrap();
    let missing = site(acme, "nobody", SiteTarget::Rustdrive, 0);
    assert!(!tx.sites().update(&missing).await.unwrap());
    tx.rollback().await.unwrap();
    test.drop().await;
}

#[tokio::test]
async fn lists_page_newest_first_and_ipfs_sites_are_walked_by_id() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let acme = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    let mut sites = Vec::new();
    for (i, slug) in (0_i64..).zip(["one", "two", "three"]) {
        let mut s = site(acme, &format!("site-{slug}"), SiteTarget::Ipfs, i);
        if i == 1 {
            s.published_by = SubjectId::new("bob");
        }
        insert(&uow, &s).await.unwrap();
        sites.push(s);
    }
    let mut tx = uow.begin().await.unwrap();
    let first = tx
        .sites()
        .list(acme, None, &PageRequest::first(2))
        .await
        .unwrap();
    let slugs: Vec<&str> = first.items.iter().map(|s| s.slug.as_str()).collect();
    assert_eq!(slugs, ["site-three", "site-two"]);
    let next = PageRequest::after(first.next.unwrap(), 2);
    let rest = tx.sites().list(acme, None, &next).await.unwrap();
    assert_eq!(rest.items, [sites[0].clone()]);
    assert!(rest.next.is_none());
    let alice = SubjectId::new("alice");
    let own = tx
        .sites()
        .list(acme, Some(&alice), &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(own.items.len(), 2);

    let walked = tx.sites().published_ipfs(None, 2).await.unwrap();
    assert_eq!(walked.len(), 2);
    let after = tx
        .sites()
        .published_ipfs(Some(walked[1].id), 10)
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert!(walked[0].id < walked[1].id && walked[1].id < after[0].id);
    tx.rollback().await.unwrap();
    test.drop().await;
}

fn file(tenant: TenantId, snapshot: SnapshotId, path: &str, size: u64) -> SnapshotFile {
    SnapshotFile {
        tenant,
        snapshot,
        path: SitePath::from_request(path).unwrap(),
        node: NodeId::from_uuid(Uuid::now_v7()),
        version: VersionId::from_uuid(Uuid::now_v7()),
        blob: BlobId::from_uuid(Uuid::now_v7()),
        size,
        mime_type: "text/html".into(),
    }
}

#[tokio::test]
async fn snapshots_hold_their_files_by_path_and_directory() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let acme = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    let mut s = site(acme, "handbook", SiteTarget::Rustdrive, 0);
    let snapshot = SiteSnapshot {
        id: SnapshotId::from_uuid(Uuid::now_v7()),
        tenant: acme,
        site: s.id,
        file_count: 4,
        total_bytes: 10,
        created_by: SubjectId::new("alice"),
        created_at: at(0),
    };
    s.current_snapshot = Some(snapshot.id);
    let files = [
        file(acme, snapshot.id, "/index.html", 1),
        file(acme, snapshot.id, "/docs/a.html", 2),
        file(acme, snapshot.id, "/docs/sub/b.html", 3),
        file(acme, snapshot.id, "/docs-old/c.html", 4),
    ];
    // The site first, then the snapshot: the site's pointer is a deferred key.
    let mut tx = uow.begin().await.unwrap();
    tx.sites().insert(&s).await.unwrap();
    tx.site_snapshots().insert(&snapshot, &files).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let snapshots = tx.site_snapshots();
    assert_eq!(
        snapshots.get(acme, snapshot.id).await.unwrap(),
        Some(snapshot.clone())
    );
    let index = SitePath::from_request("/index.html").unwrap();
    assert_eq!(
        snapshots.file(acme, snapshot.id, &index).await.unwrap(),
        Some(files[0].clone())
    );
    let docs = SitePath::from_request("/docs").unwrap();
    let under = snapshots
        .files_under(acme, snapshot.id, &docs, 10)
        .await
        .unwrap();
    let paths: Vec<&str> = under.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["docs/a.html", "docs/sub/b.html"]);
    let all = snapshots
        .files_under(acme, snapshot.id, &SitePath::root(), 3)
        .await
        .unwrap();
    let paths: Vec<&str> = all.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["docs-old/c.html", "docs/a.html", "docs/sub/b.html"]);
    tx.rollback().await.unwrap();

    // A snapshot never names a site that does not exist.
    let orphan = SiteSnapshot {
        id: SnapshotId::from_uuid(Uuid::now_v7()),
        site: SiteId::from_uuid(Uuid::now_v7()),
        ..snapshot
    };
    let mut tx = uow.begin().await.unwrap();
    assert!(tx.site_snapshots().insert(&orphan, &[]).await.is_err());
    tx.rollback().await.unwrap();
    test.drop().await;
}

/// Uploads keep their `Content-Type` as sent, unbounded; the column holds 255 characters. The
/// snapshot plan falls back to the extension's type, which the column accepts.
#[tokio::test]
async fn overlong_mime_types_are_planned_to_fit_the_column() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let acme = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    let s = site(acme, "handbook", SiteTarget::Rustdrive, 0);
    let snapshot = SiteSnapshot {
        id: SnapshotId::from_uuid(Uuid::now_v7()),
        tenant: acme,
        site: s.id,
        file_count: 1,
        total_bytes: 1,
        created_by: SubjectId::new("alice"),
        created_at: at(0),
    };
    let stored = format!("text/x-{}", "a".repeat(300));
    let mut odd = file(acme, snapshot.id, "/odd.css", 1);
    odd.mime_type = stored.clone();

    let mut tx = uow.begin().await.unwrap();
    tx.sites().insert(&s).await.unwrap();
    assert!(
        tx.site_snapshots()
            .insert(&snapshot, &[odd.clone()])
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();

    odd.mime_type = served_mime_type(&stored, &odd.path);
    assert_eq!(odd.mime_type, "text/css");
    let mut tx = uow.begin().await.unwrap();
    tx.sites().insert(&s).await.unwrap();
    tx.site_snapshots().insert(&snapshot, &[odd]).await.unwrap();
    tx.commit().await.unwrap();
    test.drop().await;
}
