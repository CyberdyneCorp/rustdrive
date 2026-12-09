//! The phase-6 schema (migrations 0900 to 0904, decision C1) and the confirmation-token
//! adapter (decision C8, task 3.2). Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to
//! create databases); skipped otherwise. Each test runs in its own fresh database, dropped at
//! the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::UnitOfWork;
use rustdrive_domain::{
    ConfirmationAction, ConfirmationToken, SubjectId, TenantId, TokenHash, Winston,
};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// Every phase-6 table keyed by tenant: all but `ipfs_worker_heartbeats` (installation-wide).
const TENANT_TABLES: [&str; 11] = [
    "ipfs_pins",
    "ipfs_remote_pinning",
    "arweave_archives",
    "tenant_credits",
    "credit_ledger",
    "confirmation_tokens",
    "audit_anchoring",
    "audit_anchors",
    "sites",
    "site_snapshots",
    "site_snapshot_files",
];

/// A fresh database, dropped by [`TestDb::drop`].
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
            "rd_test_p6_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_p6_` plus digits and underscores, so interpolating it is safe.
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

async fn seed_tenant(db: &Database) -> Uuid {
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
    id
}

async fn count_rows(db: &Database, table: &str) -> i64 {
    // `table` is one of this file's literals.
    let sql = format!("SELECT count(*) FROM {table}");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// A CIDv1 and an Arweave ID that pass the column checks.
const CID: &str = "bafkreibm6jg3ux5qumhcn2b3flc3tyu6dmlb4xa7u5bf44yegnrjhc4yeq";
const ITEM: &str = "bNbA3TEQVL60xlgCcqdz4ZPHFZ711cZ3hmkpGttDt_U";

/// One row in every phase-6 table, binding `$1` tenant, `$2` a site, `$3` a snapshot, `$4` a
/// CID and `$5` an Arweave ID.
const SEED: [&str; 12] = [
    "INSERT INTO ipfs_pins (tenant_id, id, node_id, version_id, blob_id, cid, state,
                            requested_by)
     VALUES ($1, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(),
             $4, 'pinned', 'alice')",
    "INSERT INTO ipfs_remote_pinning (tenant_id, endpoint, token_sealed, kek_version,
                                      updated_by)
     VALUES ($1, 'https://pins.example.com', '\\x00', 1, 'root')",
    "INSERT INTO ipfs_worker_heartbeats (node_id, mode, endpoint)
     VALUES ('worker-' || $1::text, 'sidecar', 'http://kubo:5001')",
    "INSERT INTO arweave_archives (tenant_id, id, node_id, version_id, blob_id, mode, state, cost,
                                   item_id, requested_by)
     VALUES ($1, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(),
             'full', 'submitted', 1100, $5, 'alice')",
    "INSERT INTO tenant_credits (tenant_id, balance) VALUES ($1, 10000)",
    "INSERT INTO credit_ledger (tenant_id, kind, amount, actor) VALUES ($1, 'grant', 10000,
                                                                          'operator')",
    "INSERT INTO confirmation_tokens (token_hash, tenant_id, actor, action, target, params_hash,
                                      expires_at)
     VALUES (sha256($1::text::bytea), $1, 'alice', 'site.publish', gen_random_uuid(),
             sha256('{}'::bytea), now() + interval '10 minutes')",
    "INSERT INTO audit_anchoring (tenant_id, enabled, interval_minutes, updated_by, updated_at)
     VALUES ($1, true, 60, 'root', now())",
    "INSERT INTO audit_anchors (tenant_id, checkpoint_seq, state, cost) VALUES ($1, 1,
                                                                                 'pending', 5)",
    "INSERT INTO sites (tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                        published_by)
     VALUES ($1, $2, gen_random_uuid(), 's' || left(replace($2::text, '-', ''), 12), 'rustdrive',
             'published', $3, 'alice')",
    "INSERT INTO site_snapshots (tenant_id, id, site_id, file_count, total_bytes, created_by)
     VALUES ($1, $3, $2, 1, 5, 'alice')",
    "INSERT INTO site_snapshot_files (tenant_id, snapshot_id, path, node_id, version_id, blob_id,
                                      size, mime_type)
     VALUES ($1, $3, 'index.html', gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), 5,
             'text/html')",
];

struct Ids {
    tenant: Uuid,
    site: Uuid,
}

/// Seeds every table in one transaction (the site's snapshot pointer is checked at commit).
async fn seed(db: &Database) -> Ids {
    let tenant = seed_tenant(db).await;
    let (site, snapshot) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.pool().begin().await.unwrap();
    for sql in SEED {
        sqlx::query(sql)
            .bind(tenant)
            .bind(site)
            .bind(snapshot)
            .bind(CID)
            .bind(ITEM)
            .execute(&mut *tx)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    tx.commit().await.unwrap();
    Ids { tenant, site }
}

#[tokio::test]
async fn phase_6_migrations_apply_twice_cleanly() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let first = test.db.migrate().await.unwrap();
    for version in [900, 901, 902, 903, 904] {
        assert!(first.contains(&version), "{version} applied: {first:?}");
    }
    // W1-CORE owns 0900-0919; wave-2 streams add theirs in their reserved ranges.
    assert!(first.iter().all(|v| !(905..920).contains(v)), "{first:?}");
    assert_eq!(test.db.migrate().await.unwrap().len(), 0);
    seed(&test.db).await;
    test.drop().await;
}

/// Each tenant table has a NOT NULL `tenant_id` that leads every foreign key and index, except
/// the indexes that are installation-wide by design.
#[tokio::test]
async fn every_phase_6_table_is_tenant_scoped() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let db = &test.db;
    db.migrate().await.unwrap();
    let tables = &TENANT_TABLES[..];
    for table in tables {
        let has_tenant: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns
                            WHERE table_name = $1 AND column_name = 'tenant_id'
                              AND is_nullable = 'NO')",
        )
        .bind(table)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(has_tenant, "{table} lacks a NOT NULL tenant_id");
        let foreign_keys: Vec<String> = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
             WHERE conrelid = $1::regclass AND contype = 'f'",
        )
        .bind(table)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(!foreign_keys.is_empty(), "{table} has no foreign key");
        for fk in &foreign_keys {
            assert!(fk.starts_with("FOREIGN KEY (tenant_id"), "{table}: {fk}");
        }
    }
    let unscoped: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE tablename = ANY($1) AND indexdef NOT LIKE '%(tenant_id%' ORDER BY indexname",
    )
    .bind(tables)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        unscoped,
        [
            // The `arweave.reconcile` singleton scans open archives across tenants.
            "arweave_archives_open",
            // Looked up by hash before the tenant is known; purged across tenants.
            "confirmation_tokens_expiry",
            "confirmation_tokens_pkey",
            // A slug names a host across the installation; the republish singleton.
            "sites_live_slug",
            "sites_published_ipfs",
        ]
    );
    let heartbeat_tenant: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns
                        WHERE table_name = 'ipfs_worker_heartbeats'
                          AND column_name = 'tenant_id')",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(!heartbeat_tenant, "heartbeats are installation-wide");
    test.drop().await;
}

/// The rules the wave-2 adapters rely on: one live pin per version, one live site per slug
/// across tenants and per folder, one reservation per reference that ends once, a balance
/// never below zero, custom domains for IPFS sites only, normalised snapshot paths.
#[tokio::test]
async fn phase_6_constraints_reject_invalid_rows() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let db = &test.db;
    db.migrate().await.unwrap();
    let ids = seed(db).await;
    let other = seed_tenant(db).await;
    let invalid = [
        // A second live pin of the same version.
        "INSERT INTO ipfs_pins (tenant_id, id, node_id, version_id, blob_id, state, requested_by)
         SELECT tenant_id, gen_random_uuid(), node_id, version_id, blob_id, 'pinning', 'bob'
         FROM ipfs_pins WHERE tenant_id = $1",
        // A pinned record without its CID; an uppercase CID.
        "UPDATE ipfs_pins SET cid = NULL WHERE tenant_id = $1",
        "UPDATE ipfs_pins SET cid = upper(cid) WHERE tenant_id = $1",
        // The slug of a live site, in another tenant.
        "INSERT INTO sites (tenant_id, id, folder_id, slug, target, published_by)
         SELECT $3, gen_random_uuid(), gen_random_uuid(), slug, 'rustdrive', 'eve'
         FROM sites WHERE tenant_id = $1",
        // A second live site of the folder.
        "INSERT INTO sites (tenant_id, id, folder_id, slug, target, published_by)
         SELECT tenant_id, gen_random_uuid(), folder_id, 'another-slug', 'rustdrive', 'alice'
         FROM sites WHERE tenant_id = $1",
        // Slug rules, a custom domain on the Rustdrive target, an unknown target.
        "UPDATE sites SET slug = '-bad' WHERE tenant_id = $1",
        "UPDATE sites SET custom_domain = 'docs.example.com' WHERE tenant_id = $1",
        "UPDATE sites SET target = 'ftp' WHERE tenant_id = $1",
        // Unpublished without a time.
        "UPDATE sites SET state = 'unpublished' WHERE tenant_id = $1",
        // A balance below zero.
        "UPDATE tenant_credits SET balance = -1 WHERE tenant_id = $1",
        // A grant with a reference; a reservation without one.
        "INSERT INTO credit_ledger (tenant_id, kind, amount, ref_kind, ref_id)
         VALUES ($1, 'grant', 1, 'arweave_archive', gen_random_uuid())",
        "INSERT INTO credit_ledger (tenant_id, kind, amount) VALUES ($1, 'reserve', 1)",
        // Snapshot paths are normalised.
        "INSERT INTO site_snapshot_files (tenant_id, snapshot_id, path, node_id, version_id,
                                          blob_id, size, mime_type)
         SELECT tenant_id, snapshot_id, '/abs.html', node_id, version_id, blob_id, 1, 'text/html'
         FROM site_snapshot_files WHERE tenant_id = $1",
        // A token hash that is not a SHA-256; an unknown action.
        "UPDATE confirmation_tokens SET token_hash = '\\x00' WHERE tenant_id = $1",
        "UPDATE confirmation_tokens SET action = 'drive.delete' WHERE tenant_id = $1",
        // Anchoring more often than every 15 minutes.
        "UPDATE audit_anchoring SET interval_minutes = 5 WHERE tenant_id = $1",
        // Arweave IDs are 43 base64url characters.
        "UPDATE arweave_archives SET item_id = 'short' WHERE tenant_id = $1",
    ];
    for sql in invalid {
        let result = sqlx::query(sql)
            .bind(ids.tenant)
            .bind(ids.site)
            .bind(other)
            .execute(db.pool())
            .await;
        assert!(result.is_err(), "accepted: {sql}");
    }
    let reference = Uuid::now_v7();
    for (kind, ok) in [
        ("reserve", true),
        ("reserve", false),
        ("settle", true),
        ("refund", false),
    ] {
        let result = sqlx::query(
            "INSERT INTO credit_ledger (tenant_id, kind, amount, ref_kind, ref_id)
             VALUES ($1, $2, 5, 'arweave_archive', $3)",
        )
        .bind(ids.tenant)
        .bind(kind)
        .bind(reference)
        .execute(db.pool())
        .await;
        assert_eq!(result.is_ok(), ok, "{kind}");
    }
    test.drop().await;
}

/// Unpublishing frees the slug; deleting a site deletes its snapshots and their files.
#[tokio::test]
async fn sites_free_their_slug_and_take_their_snapshots_along() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let db = &test.db;
    db.migrate().await.unwrap();
    let ids = seed(db).await;
    let other = seed_tenant(db).await;
    sqlx::query(
        "UPDATE sites SET state = 'unpublished', unpublished_at = now()
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(ids.tenant)
    .bind(ids.site)
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sites (tenant_id, id, folder_id, slug, target, custom_domain, published_by)
         SELECT $2, gen_random_uuid(), gen_random_uuid(), slug, 'ipfs', 'docs.example.com', 'eve'
         FROM sites WHERE tenant_id = $1",
    )
    .bind(ids.tenant)
    .bind(other)
    .execute(db.pool())
    .await
    .unwrap();
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("UPDATE sites SET current_snapshot_id = NULL WHERE tenant_id = $1")
        .bind(ids.tenant)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM sites WHERE tenant_id = $1")
        .bind(ids.tenant)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for table in ["site_snapshots", "site_snapshot_files"] {
        assert_eq!(count_rows(db, table).await, 0, "{table}");
    }
    test.drop().await;
}

fn token(tenant: TenantId, byte: u8, expires_in: time::Duration) -> ConfirmationToken {
    ConfirmationToken {
        token_hash: TokenHash([byte; 32]),
        tenant,
        actor: SubjectId::new("alice"),
        action: ConfirmationAction::ArweaveArchive,
        target: Uuid::from_u128(7),
        params_hash: [3; 32],
        cost: None,
        expires_at: time::OffsetDateTime::now_utc() + expires_in,
        used_at: None,
    }
}

#[tokio::test]
async fn confirmation_tokens_round_trip_are_used_once_and_purged() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    test.db.migrate().await.unwrap();
    let tenant = TenantId::from_uuid(seed_tenant(&test.db).await);
    let uow = PgUnitOfWork::new(&test.db);
    let live = ConfirmationToken {
        cost: Some(Winston::new(1100)),
        ..token(tenant, 1, time::Duration::minutes(10))
    };
    let stale = token(tenant, 2, -time::Duration::days(2));
    let mut tx = uow.begin().await.unwrap();
    tx.confirmation_tokens().insert(&live).await.unwrap();
    tx.confirmation_tokens().insert(&stale).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let found = tx
        .confirmation_tokens()
        .get_for_update(&live.token_hash)
        .await;
    let found = found.unwrap().expect("stored");
    assert_eq!(found.params_hash, live.params_hash);
    assert_eq!(found.action, live.action);
    assert_eq!(found.actor, live.actor);
    assert_eq!(found.cost, live.cost, "the previewed cost is kept");
    let unpriced = tx.confirmation_tokens().get_for_update(&stale.token_hash);
    assert_eq!(unpriced.await.unwrap().expect("stored").cost, None);
    let at = time::OffsetDateTime::now_utc();
    assert!(
        tx.confirmation_tokens()
            .mark_used(&live.token_hash, at)
            .await
            .unwrap()
    );
    assert!(
        !tx.confirmation_tokens()
            .mark_used(&live.token_hash, at)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let unknown = tx
        .confirmation_tokens()
        .get_for_update(&TokenHash([9; 32]))
        .await;
    assert!(unknown.unwrap().is_none());
    let before = time::OffsetDateTime::now_utc() - time::Duration::days(1);
    let purged = tx
        .confirmation_tokens()
        .purge_expired(before, 10)
        .await
        .unwrap();
    assert_eq!(purged, 1, "only the token expired more than a day ago");
    tx.commit().await.unwrap();
    assert_eq!(count_rows(&test.db, "confirmation_tokens").await, 1);
    test.drop().await;
}
