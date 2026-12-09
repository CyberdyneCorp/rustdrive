//! Tenant credits and Arweave archives against PostgreSQL (phase 6, tasks 3.1 and 3.3):
//! grants, reservations, settlements and refunds keep the balance and the ledger in step; a
//! reference ends once; two concurrent reservations that together would overdraw cannot both
//! succeed; the ledger pages newest first; archives round-trip and update.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::time::Duration;

use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{
    ArchiveId, ArchiveMode, ArchiveState, ArweaveArchive, ArweaveId, BlobId, CreditRef,
    CreditRefKind, LedgerKind, NodeId, SubjectId, TenantId, Timestamp, VersionId, Winston,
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
            "rd_test_credits_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_credits_` plus digits and underscores, so interpolating it is safe.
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

fn archive_ref(n: u128) -> CreditRef {
    CreditRef {
        kind: CreditRefKind::Archive,
        id: Uuid::from_u128(n),
    }
}

fn now() -> Timestamp {
    Timestamp::now_utc()
}

async fn grant(uow: &PgUnitOfWork, tenant: TenantId, winston: u64) -> Winston {
    let mut tx = uow.begin().await.unwrap();
    let operator = SubjectId::new("operator:cli");
    let balance = tx
        .credits()
        .grant(tenant, Winston::new(winston), &operator, now());
    let balance = balance.await.unwrap();
    tx.commit().await.unwrap();
    balance
}

async fn balance(uow: &PgUnitOfWork, tenant: TenantId) -> Winston {
    let mut tx = uow.begin().await.unwrap();
    tx.credits().balance(tenant).await.unwrap()
}

#[tokio::test]
async fn reservations_settle_or_refund_once_and_the_ledger_follows() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let (acme, globex) = (seed_tenant(&test.db).await, seed_tenant(&test.db).await);
    let uow = PgUnitOfWork::new(&test.db);
    assert_eq!(balance(&uow, acme).await, Winston::ZERO, "no row yet");
    assert_eq!(grant(&uow, acme, 100).await, Winston::new(100));

    let mut tx = uow.begin().await.unwrap();
    let alice = SubjectId::new("alice");
    let credits = tx.credits();
    let left = credits.reserve(acme, Winston::new(30), archive_ref(1), Some(&alice), now());
    assert_eq!(left.await.unwrap(), Winston::new(70));
    let left = credits.reserve(acme, Winston::new(50), archive_ref(2), None, now());
    assert_eq!(left.await.unwrap(), Winston::new(20));
    let short = credits.reserve(acme, Winston::new(21), archive_ref(3), None, now());
    let err = short.await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientCredits);
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let credits = tx.credits();
    assert!(credits.settle(acme, archive_ref(1), now()).await.unwrap());
    assert!(!credits.settle(acme, archive_ref(1), now()).await.unwrap());
    assert!(!credits.refund(acme, archive_ref(1), now()).await.unwrap());
    assert!(credits.refund(acme, archive_ref(2), now()).await.unwrap());
    assert!(!credits.refund(acme, archive_ref(2), now()).await.unwrap());
    assert!(
        !credits.settle(acme, archive_ref(9), now()).await.unwrap(),
        "unknown"
    );
    tx.commit().await.unwrap();
    assert_eq!(balance(&uow, acme).await, Winston::new(70));
    assert_eq!(
        balance(&uow, globex).await,
        Winston::ZERO,
        "tenants are isolated"
    );

    let mut tx = uow.begin().await.unwrap();
    let first = tx
        .credits()
        .ledger(acme, &PageRequest::first(3))
        .await
        .unwrap();
    let kinds: Vec<LedgerKind> = first.items.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        [LedgerKind::Refund, LedgerKind::Settle, LedgerKind::Reserve]
    );
    assert_eq!(first.items[0].reference, Some(archive_ref(2)));
    assert_eq!(first.items[0].amount, Winston::new(50));
    let rest = PageRequest::after(first.next.clone().unwrap(), 3);
    let second = tx.credits().ledger(acme, &rest).await.unwrap();
    let kinds: Vec<LedgerKind> = second.items.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, [LedgerKind::Reserve, LedgerKind::Grant]);
    assert_eq!(second.items[0].actor, Some(alice));
    assert_eq!(second.items[1].actor, Some(SubjectId::new("operator:cli")));
    assert!(second.next.is_none());
    drop(tx);
    test.drop().await;
}

#[tokio::test]
async fn a_reference_holds_one_reservation() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let tenant = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    grant(&uow, tenant, 100).await;
    let mut tx = uow.begin().await.unwrap();
    tx.credits()
        .reserve(tenant, Winston::new(1), archive_ref(1), None, now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = uow.begin().await.unwrap();
    let again = tx
        .credits()
        .reserve(tenant, Winston::new(1), archive_ref(1), None, now())
        .await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::Conflict);
    drop(tx);
    // The balance is checked before the duplicate (the fake agrees).
    let mut tx = uow.begin().await.unwrap();
    let short = tx
        .credits()
        .reserve(tenant, Winston::new(1000), archive_ref(1), None, now())
        .await;
    assert_eq!(short.unwrap_err().code(), ErrorCode::InsufficientCredits);
    let operator = SubjectId::new("operator:cli");
    let max = Winston::new(u64::try_from(i64::MAX).unwrap());
    let overflow = tx.credits().grant(tenant, max, &operator, now()).await;
    assert_eq!(overflow.unwrap_err().code(), ErrorCode::InvalidRequest);
    drop(tx);
    test.drop().await;
}

/// Task 3.1: two reservations of 60 against a balance of 100 run concurrently; the second
/// waits for the first's lock on the balance row and then fails.
#[tokio::test]
async fn a_concurrent_reservation_that_would_overdraw_fails_one_caller() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let tenant = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    grant(&uow, tenant, 100).await;

    let mut first = uow.begin().await.unwrap();
    first
        .credits()
        .reserve(tenant, Winston::new(60), archive_ref(1), None, now())
        .await
        .unwrap();
    let second_uow = PgUnitOfWork::new(&test.db);
    let second = tokio::spawn(async move {
        let mut tx = second_uow.begin().await.unwrap();
        let result = tx
            .credits()
            .reserve(tenant, Winston::new(60), archive_ref(2), None, now())
            .await;
        if result.is_ok() {
            tx.commit().await.unwrap();
        }
        result
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second waits for the balance row"
    );
    first.commit().await.unwrap();

    let err = second.await.unwrap().unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientCredits);
    assert_eq!(balance(&uow, tenant).await, Winston::new(40));
    test.drop().await;
}

fn archive(tenant: TenantId) -> ArweaveArchive {
    let at = Timestamp::now_utc().replace_nanosecond(0).unwrap();
    ArweaveArchive {
        id: ArchiveId::from_uuid(Uuid::now_v7()),
        tenant,
        node: NodeId::from_uuid(Uuid::from_u128(1)),
        version: VersionId::from_uuid(Uuid::from_u128(2)),
        blob: BlobId::from_uuid(Uuid::from_u128(3)),
        mode: ArchiveMode::Full,
        state: ArchiveState::Pending,
        cost: Winston::new(1_100_000),
        item_id: None,
        bundle_tx: None,
        confirmations: 0,
        requested_by: SubjectId::new("alice"),
        failed_reason: None,
        created_at: at,
        submitted_at: None,
        updated_at: at,
    }
}

#[tokio::test]
async fn archives_round_trip_update_and_list_newest_first() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let tenant = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    let older = archive(tenant);
    let mut newer = archive(tenant);
    newer.mode = ArchiveMode::Anchor;
    newer.created_at = older.created_at + time::Duration::seconds(1);
    let mut tx = uow.begin().await.unwrap();
    tx.arweave_archives().insert(&older).await.unwrap();
    tx.arweave_archives().insert(&newer).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let mut stored = tx
        .arweave_archives()
        .get_for_update(tenant, older.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored, older);
    stored.state = ArchiveState::Submitted;
    stored.item_id = Some(ArweaveId::parse("bNbA3TEQVL60xlgCcqdz4ZPHFZ711cZ3hmkpGttDt_U").unwrap());
    stored.bundle_tx =
        Some(ArweaveId::parse("aNbA3TEQVL60xlgCcqdz4ZPHFZ711cZ3hmkpGttDt_U").unwrap());
    stored.confirmations = 3;
    stored.submitted_at = Some(stored.created_at);
    assert!(tx.arweave_archives().update(&stored).await.unwrap());
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.arweave_archives().get(tenant, older.id).await.unwrap(),
        Some(stored)
    );
    let listed = tx
        .arweave_archives()
        .for_file(tenant, older.node)
        .await
        .unwrap();
    let ids: Vec<ArchiveId> = listed.iter().map(|a| a.id).collect();
    assert_eq!(ids, [newer.id, older.id]);
    let other = seed_tenant(&test.db).await;
    assert!(
        tx.arweave_archives()
            .get(other, older.id)
            .await
            .unwrap()
            .is_none()
    );
    let mut missing = archive(tenant);
    missing.state = ArchiveState::Failed;
    missing.failed_reason = Some("not_confirmed".into());
    assert!(!tx.arweave_archives().update(&missing).await.unwrap());
    drop(tx);
    test.drop().await;
}
