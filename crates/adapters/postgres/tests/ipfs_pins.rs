//! IPFS pin records and remote pinning settings against PostgreSQL (`ipfs_pins`,
//! `ipfs_remote_pinning`; phase 6 tasks 2.3, 2.8 and 2.9, decision C2): round trips, one live
//! record per file version, the file's records newest first with one ended record per version,
//! the holding count per CID, orphans whose version is gone, and tenant isolation.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{
    BlobId, Cid, IpfsPin, KekVersion, NodeId, PinId, PinState, RemotePinState, RemotePinning,
    SubjectId, TenantId, Timestamp, VersionId,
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
            "rd_test_ipfs_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_ipfs_` plus digits and underscores, so interpolating it is safe.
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

fn at(minute: u8) -> Timestamp {
    time::macros::datetime!(2026-12-06 12:00 UTC) + time::Duration::minutes(i64::from(minute))
}

const CID_A: &str = "bafkreihhvqdymzuob7ypak3cxucpix7wg36yfw3dweiemaojoxoaaxz2m4";
const CID_B: &str = "bafkreihr23xudlrl3gu27baqs4xnru6wq224w7evt3d5iiyi5dy4zww6we";

/// A tenant with a drive, file `0x100`, blob `0x300` and version `0x201` of that file.
async fn seed_tenant(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    let (drive, root, file) = (
        Uuid::from_u128(n << 12 | 0xD),
        Uuid::from_u128(n << 12 | 0x10),
        Uuid::from_u128(n << 12 | 0x100),
    );
    let statements = [
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $1::text, 'Org', $1::text, 'k', '\\x00', '\\x00', '\\x00')",
        "INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         VALUES ($1, 1, '\\x01', 'k', 'active')",
    ];
    for sql in statements {
        sqlx::query(sql).bind(id).execute(db.pool()).await.unwrap();
    }
    let mut tx = db.pool().begin().await.unwrap();
    let seeds = [
        "INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by)
         VALUES ($1, $2, 'personal', 'alice', 'My Drive', $3, 'alice')",
        "INSERT INTO nodes (tenant_id, id, drive_id, kind, name, path, depth, created_by)
         VALUES ($1, $3, $2, 'folder', 'My Drive', text2ltree(replace($3::text, '-', '')), 0,
                 'alice')",
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            created_by)
         VALUES ($1, $4, $2, $3, 'file', 'f',
                 text2ltree(replace($3::text, '-', '') || '.' || replace($4::text, '-', '')), 1,
                 'alice')",
        "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek, kek_version,
                            cipher, segment_size, confidential, state)
         VALUES ($1, $1, 't/x/' || $1::text, 10, 1, '\\x07', 1, 'xchacha20poly1305', 1048576,
                 true, 'active')",
        "INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type,
                               created_by)
         VALUES ($1, $4, $4, 1, $1, 10, 'text/plain', 'alice')",
    ];
    for sql in seeds {
        sqlx::query(sql)
            .bind(id)
            .bind(drive)
            .bind(root)
            .bind(file)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    TenantId::from_uuid(id)
}

/// The seeded file and its version (the version shares the file's UUID).
fn file_of(tenant: TenantId) -> (NodeId, VersionId) {
    let file = Uuid::from_u128(tenant.as_uuid().as_u128() << 12 | 0x100);
    (NodeId::from_uuid(file), VersionId::from_uuid(file))
}

fn pin(tenant: TenantId, n: u128, version: VersionId, state: PinState, minute: u8) -> IpfsPin {
    let (node, _) = file_of(tenant);
    IpfsPin {
        id: PinId::from_uuid(Uuid::from_u128(n)),
        tenant,
        node,
        version,
        blob: BlobId::from_uuid(tenant.as_uuid()),
        cid: matches!(state, PinState::Pinned | PinState::Unpinning)
            .then(|| Cid::parse(CID_A).unwrap()),
        state,
        reason: (state == PinState::Failed).then(|| "cid_mismatch".to_owned()),
        requested_by: SubjectId::new("alice"),
        remote_state: None,
        remote_request_id: None,
        created_at: at(minute),
        updated_at: at(minute),
    }
}

#[tokio::test]
async fn pins_round_trip_and_one_live_record_per_version() {
    let Some(test) = TestDb::new().await else {
        eprintln!("skipped: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let uow = PgUnitOfWork::new(&test.db);
    let (a, b) = (
        seed_tenant(&test.db, 0xA).await,
        seed_tenant(&test.db, 0xB).await,
    );
    let (node, version) = file_of(a);
    let mut first = pin(a, 1, version, PinState::Pinning, 0);
    let mut tx = uow.begin().await.unwrap();
    tx.ipfs_pins().insert(&first).await.unwrap();
    let second = pin(a, 2, version, PinState::Pinning, 1);
    let twice = tx.ipfs_pins().insert(&second).await;
    assert_eq!(twice.unwrap_err().code(), ErrorCode::Conflict);
    tx.rollback().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    tx.ipfs_pins().insert(&first).await.unwrap();
    first.cid = Some(Cid::parse(CID_A).unwrap());
    first.state = PinState::Pinned;
    first.remote_state = Some(RemotePinState::Queued);
    first.remote_request_id = Some("req-1".into());
    first.updated_at = at(5);
    assert!(tx.ipfs_pins().update(&first).await.unwrap());
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let stored = tx.ipfs_pins().get(a, first.id).await.unwrap();
    assert_eq!(stored.as_ref(), Some(&first));
    let live = tx.ipfs_pins().live_for_version(a, node, version).await;
    assert_eq!(live.unwrap().as_ref(), Some(&first));
    assert_eq!(tx.ipfs_pins().get(b, first.id).await.unwrap(), None);
    let locked = tx.ipfs_pins().get_for_update(a, first.id).await.unwrap();
    assert_eq!(locked.as_ref(), Some(&first));
    tx.rollback().await.unwrap();
    test.drop().await;
}

#[tokio::test]
async fn a_files_records_are_live_ones_and_the_newest_ended_one_per_version() {
    let Some(test) = TestDb::new().await else {
        eprintln!("skipped: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let uow = PgUnitOfWork::new(&test.db);
    let a = seed_tenant(&test.db, 0xA).await;
    let (node, version) = file_of(a);
    let older = VersionId::from_uuid(Uuid::from_u128(0x999));
    let rows = [
        pin(a, 1, version, PinState::Failed, 0),
        pin(a, 2, version, PinState::Unpinned, 1),
        pin(a, 3, version, PinState::Pinned, 2),
        pin(a, 4, older, PinState::Unpinned, 3),
        pin(a, 5, older, PinState::Failed, 4),
    ];
    let mut tx = uow.begin().await.unwrap();
    for row in &rows {
        tx.ipfs_pins().insert(row).await.unwrap();
    }
    let ids: Vec<u128> = tx
        .ipfs_pins()
        .for_file(a, node)
        .await
        .unwrap()
        .iter()
        .map(|p| p.id.as_uuid().as_u128())
        .collect();
    assert_eq!(
        ids,
        [5, 3],
        "the live pin and the newest ended record of the older version"
    );
    tx.rollback().await.unwrap();
    test.drop().await;
}

#[tokio::test]
async fn live_records_are_counted_per_cid_and_orphans_found_across_tenants() {
    let Some(test) = TestDb::new().await else {
        eprintln!("skipped: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let uow = PgUnitOfWork::new(&test.db);
    let (a, b) = (
        seed_tenant(&test.db, 0xA).await,
        seed_tenant(&test.db, 0xB).await,
    );
    let (_, va) = file_of(a);
    let (_, vb) = file_of(b);
    let purged = VersionId::from_uuid(Uuid::from_u128(0xDEAD));
    let also_purged = VersionId::from_uuid(Uuid::from_u128(0xBEEF));
    let mut other_cid = pin(a, 4, also_purged, PinState::Pinned, 3);
    other_cid.cid = Some(Cid::parse(CID_B).unwrap());
    let rows = [
        pin(a, 1, va, PinState::Pinned, 0),
        pin(a, 2, purged, PinState::Unpinning, 1),
        pin(b, 3, vb, PinState::Pinned, 2),
        other_cid,
        pin(a, 5, purged, PinState::Unpinned, 4),
    ];
    let mut tx = uow.begin().await.unwrap();
    for row in &rows {
        tx.ipfs_pins()
            .insert(row)
            .await
            .unwrap_or_else(|e| panic!("{row:?}: {e}"));
    }
    let cid = Cid::parse(CID_A).unwrap();
    let except = PinId::from_uuid(Uuid::from_u128(1));
    assert_eq!(
        tx.ipfs_pins()
            .count_live_with_cid(a, &cid, except)
            .await
            .unwrap(),
        0,
        "an unpinning record does not hold the CID"
    );
    let nobody = PinId::from_uuid(Uuid::from_u128(0));
    assert_eq!(
        tx.ipfs_pins()
            .count_live_with_cid(a, &cid, nobody)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        tx.ipfs_pins()
            .count_live_with_cid(b, &cid, nobody)
            .await
            .unwrap(),
        1
    );

    let orphans: Vec<u128> = tx
        .ipfs_pins()
        .orphans(10)
        .await
        .unwrap()
        .iter()
        .map(|p| p.id.as_uuid().as_u128())
        .collect();
    assert_eq!(
        orphans,
        [4, 2],
        "live records of a purged version, unpinning ones last, oldest first"
    );
    let first = tx.ipfs_pins().orphans(1).await.unwrap();
    assert_eq!(
        first[0].id.as_uuid().as_u128(),
        4,
        "stuck unpins never hide it"
    );
    tx.rollback().await.unwrap();
    test.drop().await;
}

#[tokio::test]
async fn remote_pinning_settings_round_trip_per_tenant() {
    let Some(test) = TestDb::new().await else {
        eprintln!("skipped: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let uow = PgUnitOfWork::new(&test.db);
    let (a, b) = (
        seed_tenant(&test.db, 0xA).await,
        seed_tenant(&test.db, 0xB).await,
    );
    let mut settings = RemotePinning {
        tenant: a,
        endpoint: "https://pins.example.com/psa".into(),
        sealed_token: vec![1, 2, 3],
        kek_version: KekVersion(1),
        enabled: true,
        updated_by: SubjectId::new("root"),
        updated_at: at(0),
    };
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.remote_pinning_settings().get(a).await.unwrap(), None);
    tx.remote_pinning_settings().put(&settings).await.unwrap();
    settings.enabled = false;
    settings.sealed_token = vec![9];
    settings.updated_at = at(1);
    tx.remote_pinning_settings().put(&settings).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let stored = tx.remote_pinning_settings().get(a).await.unwrap();
    assert_eq!(stored.as_ref(), Some(&settings));
    assert_eq!(tx.remote_pinning_settings().get(b).await.unwrap(), None);
    assert!(!tx.remote_pinning_settings().delete(b).await.unwrap());
    assert!(tx.remote_pinning_settings().delete(a).await.unwrap());
    assert_eq!(tx.remote_pinning_settings().get(a).await.unwrap(), None);
    tx.commit().await.unwrap();
    test.drop().await;
}
