//! Blob GC on Postgres (phase 7, streams.md S1, S8, S9): the marking trigger and its back-fill,
//! the state constraints, out-of-order migrations, the sweep and reconciliation over real rows,
//! and the races between a sweep and an upload of the same content on two connections.
//! Reconciliation against a real S3 backend is in `rustfs/tests/blob_gc.rs`.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::content::gc::{
    BlobGc, BlobHolds, BlobReconcile, GcDeps, GcMode, GcSettings, HoldSource, NoHolds,
    ReconcileReport, keep_new_object, mark, sweep,
};
use rustdrive_application::content::{ContentHash, StagedBlob};
use rustdrive_application::fakes::{FakeBlobStore, FakeClock};
use rustdrive_application::ports::blob_store::{
    BlobError, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};
use rustdrive_application::{AppError, BlobStore, ErrorCode, Tx, UnitOfWork};
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion, Locator, TenantId};
use rustdrive_postgres::{Database, DbSettings, MIGRATOR, PgUnitOfWork};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use sqlx::types::time::OffsetDateTime;
use tokio::sync::oneshot;
use uuid::Uuid;

const DAY: Duration = Duration::from_hours(24);
/// Long enough for a blocked statement to show that it is blocked.
const BLOCKED: Duration = Duration::from_millis(300);

/// A fresh database, dropped by [`TestDb::drop`].
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl TestDb {
    /// An empty database (no migrations applied).
    async fn empty() -> Option<Self> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
        let name = format!(
            "rd_test_gc_{}_{}_{}",
            OffsetDateTime::now_utc().unix_timestamp_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_gc_` plus digits and underscores, so interpolating it is safe.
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
        Some(Self {
            db,
            admin_url,
            name,
        })
    }

    /// A database with every migration applied.
    async fn migrated() -> Option<Self> {
        let db = Self::empty().await?;
        db.db.migrate().await.unwrap();
        Some(db)
    }

    fn uow(&self) -> Arc<PgUnitOfWork> {
        Arc::new(PgUnitOfWork::new(&self.db))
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

/// The embedded migrations without those `skip` names.
fn migrator_without(skip: impl Fn(i64) -> bool) -> Migrator {
    let kept = MIGRATOR.iter().filter(|m| !skip(m.version)).cloned();
    Migrator::with_migrations(kept.collect())
}

/// A tenant with KEK version 1, inserted directly (the tenant repository is not under test).
/// The short id is random, so tenants of concurrent runs never share a store prefix.
async fn seed_tenant(db: &Database) -> (TenantId, String) {
    let id = Uuid::now_v7();
    let short = format!("gc{}", &Uuid::new_v4().simple().to_string()[..12]);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $1::text, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(&short)
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         VALUES ($1, 1, '\\x01', 'k', 'active')",
    )
    .bind(id)
    .execute(db.pool())
    .await
    .unwrap();
    (TenantId::from_uuid(id), short)
}

fn blob(tenant: TenantId, n: u128, key: &str, locator: Option<&[u8]>) -> Blob {
    Blob {
        id: BlobId::from_uuid(Uuid::from_u128(n)),
        tenant,
        confidential: locator.is_none(),
        locator: locator.map(|l| Locator(l.to_vec())),
        object_key: key.to_owned(),
        size: 1000 + u64::try_from(n).unwrap(),
        refcount: 0,
        wrapped_dek: Some(vec![7; 74]),
        kek_version: KekVersion(1),
        cipher: Cipher::Aes256Gcm,
        segment_size: 1 << 16,
        state: BlobState::Active,
        created_at: OffsetDateTime::now_utc(),
    }
}

/// Inserts `blob` with `refs` references in a committed transaction.
async fn insert(uow: &PgUnitOfWork, blob: &Blob, refs: i64) {
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().insert_or_get(blob).await.unwrap();
    if refs != 0 {
        tx.blobs()
            .add_refs(blob.tenant, blob.id, refs)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

/// Adds `delta` references in a committed transaction.
async fn add_refs(uow: &PgUnitOfWork, blob: &Blob, delta: i64) -> Result<u64, ErrorCode> {
    let mut tx = uow.begin().await.unwrap();
    let count = tx.blobs().add_refs(blob.tenant, blob.id, delta).await;
    let count = count.map_err(|e| e.code())?;
    tx.commit().await.unwrap();
    Ok(count)
}

/// `gc_candidate_at` and `gc_revived_at`.
async fn marks(db: &Database, id: BlobId) -> (Option<OffsetDateTime>, Option<OffsetDateTime>) {
    sqlx::query_as("SELECT gc_candidate_at, gc_revived_at FROM blobs WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

async fn state_of(uow: &PgUnitOfWork, blob: &Blob) -> Option<BlobState> {
    let mut tx = uow.begin().await.unwrap();
    let row = tx.blobs().get(blob.tenant, blob.id).await.unwrap();
    row.map(|b| b.state)
}

async fn put(store: &dyn BlobStore, key: &str, content: &'static [u8]) {
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(content))]));
    store.put(key, body, content.len() as u64).await.unwrap();
}

/// GC over `uow` and `store`, with a clock `ahead` of the database's.
fn deps(
    uow: Arc<PgUnitOfWork>,
    store: Arc<dyn BlobStore>,
    mode: GcMode,
    ahead: Duration,
) -> GcDeps {
    let clock = FakeClock::default();
    clock.set(OffsetDateTime::now_utc() + ahead);
    GcDeps {
        uow,
        store,
        clock: Arc::new(clock),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode,
            ..GcSettings::default()
        },
    }
}

// --- marking (task 2.1) -----------------------------------------------------------------------

#[tokio::test]
async fn a_drop_to_zero_marks_a_dedup_hit_revives_and_an_earlier_mark_is_kept() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    let (tenant, _) = seed_tenant(&db.db).await;
    let uow = db.uow();
    let b = blob(tenant, 1, "t/x/1", Some(b"l1"));
    insert(&uow, &b, 2).await;

    add_refs(&uow, &b, -1).await.unwrap();
    assert_eq!(marks(&db.db, b.id).await, (None, None), "still referenced");
    add_refs(&uow, &b, -1).await.unwrap();
    let (marked, revived) = marks(&db.db, b.id).await;
    assert!(
        marked.is_some() && revived.is_none(),
        "a drop to zero marks"
    );

    // An update that leaves the count at zero keeps the first mark.
    add_refs(&uow, &b, 0).await.unwrap();
    assert_eq!(marks(&db.db, b.id).await.0, marked);

    // A dedup hit: the mark goes and the revival is stamped.
    add_refs(&uow, &b, 1).await.unwrap();
    let (unmarked, revived) = marks(&db.db, b.id).await;
    assert_eq!(unmarked, None);
    assert!(revived.is_some());

    // A mark left on a referenced row (as the back-fill could leave it) survives the drop.
    let earlier = OffsetDateTime::now_utc() - 30 * DAY;
    sqlx::query("UPDATE blobs SET gc_candidate_at = $2 WHERE id = $1")
        .bind(b.id.as_uuid())
        .bind(earlier)
        .execute(db.db.pool())
        .await
        .unwrap();
    add_refs(&uow, &b, -1).await.unwrap();
    let kept = marks(&db.db, b.id).await.0.unwrap();
    assert_eq!(kept.unix_timestamp(), earlier.unix_timestamp());
    db.drop().await;
}

#[tokio::test]
async fn a_new_reference_to_a_collecting_blob_is_a_conflict() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    let (tenant, _) = seed_tenant(&db.db).await;
    let uow = db.uow();
    let b = blob(tenant, 1, "t/x/1", Some(b"l1"));
    insert(&uow, &b, 1).await;
    add_refs(&uow, &b, -1).await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let claimed = tx
        .blobs()
        .claim_for_collection(tenant, &[b.id])
        .await
        .unwrap();
    assert_eq!(claimed, vec![b.id]);
    tx.commit().await.unwrap();
    let row = uow
        .begin()
        .await
        .unwrap()
        .blobs()
        .get(tenant, b.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.state, row.locator), (BlobState::Collecting, None));

    assert_eq!(add_refs(&uow, &b, 1).await, Err(ErrorCode::Conflict));
    // A shred of a collecting blob keeps it collecting.
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().destroy(tenant, b.id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(state_of(&uow, &b).await, Some(BlobState::Collecting));
    db.drop().await;
}

#[tokio::test]
async fn the_state_constraints_keep_the_dek_rule_and_live_object_keys_unique() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    let (tenant, _) = seed_tenant(&db.db).await;
    let uow = db.uow();
    let old = blob(tenant, 1, "t/x/same", Some(b"l1"));
    insert(&uow, &old, 0).await;
    let update = |sql: &'static str| {
        let pool = db.db.pool().clone();
        async move { sqlx::query(sql).execute(&pool).await }
    };
    let check = |r: Result<_, sqlx::Error>| match r {
        Err(sqlx::Error::Database(e)) => e.code().as_deref() == Some("23514"),
        _ => false,
    };

    assert!(
        check(update("UPDATE blobs SET wrapped_dek = NULL").await),
        "active needs a DEK"
    );
    assert!(
        check(update("UPDATE blobs SET state = 'destroyed'").await),
        "destroyed has none"
    );
    assert!(
        check(update("UPDATE blobs SET state = 'collecting'").await),
        "no locator"
    );
    update("UPDATE blobs SET state = 'collecting', locator = NULL")
        .await
        .unwrap();
    update("UPDATE blobs SET wrapped_dek = NULL").await.unwrap();

    // A collecting row does not hold its object key: a new blob of the same content may.
    let new = blob(tenant, 2, "t/x/same", Some(b"l1"));
    insert(&uow, &new, 1).await;
    let clash = blob(tenant, 3, "t/x/same", None);
    let mut tx = uow.begin().await.unwrap();
    let err = tx.blobs().insert_or_get(&clash).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Conflict,
        "two active rows never share a key"
    );
    // Closing the pool waits for every connection, so the transaction goes first.
    drop(tx);
    db.drop().await;
}

// --- migrations (S1, S8) ----------------------------------------------------------------------

#[tokio::test]
async fn the_back_fill_marks_existing_unreferenced_blobs() {
    let Some(db) = TestDb::empty().await else {
        return;
    };
    migrator_without(|v| v >= 1000)
        .run(db.db.pool())
        .await
        .unwrap();
    let (tenant, _) = seed_tenant(&db.db).await;
    for (n, refs) in [(1u128, 0i64), (2, 3)] {
        sqlx::query(
            "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek,
                                kek_version, cipher, segment_size)
             VALUES ($1, $2, $3, 10, $4, '\\x01', 1, 'aes256gcm', 65536)",
        )
        .bind(tenant.as_uuid())
        .bind(Uuid::from_u128(n))
        .bind(format!("t/x/{n}"))
        .bind(refs)
        .execute(db.db.pool())
        .await
        .unwrap();
    }

    let applied = db.db.migrate().await.unwrap();

    assert!(applied.contains(&1000) && applied.contains(&1001));
    let unreferenced = BlobId::from_uuid(Uuid::from_u128(1));
    let referenced = BlobId::from_uuid(Uuid::from_u128(2));
    assert!(marks(&db.db, unreferenced).await.0.is_some());
    assert_eq!(marks(&db.db, referenced).await, (None, None));
    db.drop().await;
}

/// S1: an early phase-7 migration can merge before a lower-numbered one (a phase-6 `09xx`); the
/// lower one still applies afterwards, and a second run applies nothing.
#[tokio::test]
async fn a_lower_numbered_migration_added_later_still_applies_and_migrations_apply_twice() {
    let Some(db) = TestDb::empty().await else {
        return;
    };
    let late = 802;
    // Phase 9's 1202 adds a trigger to every table a move copies, 0802's included: it comes
    // after `late` here, as it would in any installation (it merged long after 0802).
    let phase_9 = |v: i64| v >= 1200;
    migrator_without(|v| v == late || phase_9(v))
        .run(db.db.pool())
        .await
        .unwrap();
    let status = db.db.status().await.unwrap();
    assert!(status.applied.contains(&1001));
    let pending: Vec<i64> = std::iter::once(late)
        .chain(MIGRATOR.iter().map(|m| m.version).filter(|v| phase_9(*v)))
        .collect();
    assert_eq!(status.pending, pending);

    assert_eq!(db.db.migrate().await.unwrap(), pending);
    assert!(db.db.status().await.unwrap().is_current());
    assert_eq!(db.db.migrate().await.unwrap(), Vec::<i64>::new());
    db.drop().await;
}

// --- the sweep (task 2.2 mechanics) -----------------------------------------------------------

#[tokio::test]
async fn the_sweep_keeps_blobs_within_the_grace_period_and_collects_them_after_it() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    let (tenant, short) = seed_tenant(&db.db).await;
    let uow = db.uow();
    let store = Arc::new(FakeBlobStore::default());
    let gone = blob(tenant, 1, &format!("t/{short}/1"), Some(b"l1"));
    let live = blob(tenant, 2, &format!("t/{short}/2"), Some(b"l2"));
    let shredded = blob(tenant, 3, &format!("t/{short}/3"), None);
    for b in [&gone, &live, &shredded] {
        insert(&uow, b, 1).await;
        put(&*store, &b.object_key, b"cipher").await;
    }
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().destroy(tenant, shredded.id).await.unwrap();
    tx.commit().await.unwrap();
    add_refs(&uow, &gone, -1).await.unwrap();
    add_refs(&uow, &shredded, -1).await.unwrap();

    let early = BlobGc::new(deps(uow.clone(), store.clone(), GcMode::Enforce, 6 * DAY));
    let report = early.run_once().await.unwrap();
    assert_eq!((report.candidates, report.collected), (0, 0));
    assert_eq!(store.keys().len(), 3);

    let late = BlobGc::new(deps(uow.clone(), store.clone(), GcMode::Enforce, 8 * DAY));
    let report = late.run_once().await.unwrap();

    assert_eq!(
        (report.candidates, report.claimed, report.collected),
        (2, 2, 2)
    );
    assert_eq!(report.reclaimed_bytes, gone.size + shredded.size);
    assert_eq!(store.keys(), vec![live.object_key.clone()]);
    assert_eq!(state_of(&uow, &gone).await, None);
    assert_eq!(
        state_of(&uow, &shredded).await,
        None,
        "a shredded blob is collected too"
    );
    assert_eq!(state_of(&uow, &live).await, Some(BlobState::Active));
    db.drop().await;
}

#[tokio::test]
async fn the_sweep_keeps_an_object_an_active_blob_names_and_a_dry_run_changes_nothing() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    let (tenant, short) = seed_tenant(&db.db).await;
    let uow = db.uow();
    let store = Arc::new(FakeBlobStore::default());
    let key = format!("t/{short}/same");
    let old = blob(tenant, 1, &key, Some(b"l1"));
    insert(&uow, &old, 1).await;
    put(&*store, &key, b"cipher").await;
    add_refs(&uow, &old, -1).await.unwrap();

    let dry = BlobGc::new(deps(uow.clone(), store.clone(), GcMode::DryRun, 8 * DAY));
    let report = dry.run_once().await.unwrap();
    assert_eq!(report.would_collect.len(), 1);
    assert_eq!(report.would_collect_bytes(), old.size);
    assert_eq!(state_of(&uow, &old).await, Some(BlobState::Active));

    let gc = deps(uow.clone(), store.clone(), GcMode::Enforce, 8 * DAY);
    mark::claim(&gc, gc.clock.now()).await.unwrap();
    // A new blob of the same content took the convergent key after the claim.
    insert(&uow, &blob(tenant, 2, &key, Some(b"l1")), 1).await;
    let (report, seen) = sweep::collect(&gc).await.unwrap();

    assert_eq!(seen, 1);
    assert_eq!((report.collected, report.shared_objects_kept), (1, 1));
    assert_eq!(store.keys(), vec![key]);
    assert_eq!(state_of(&uow, &old).await, None);
    db.drop().await;
}

/// Holds the given blobs.
#[derive(Debug)]
struct HoldSome(HashSet<BlobId>);

#[async_trait]
impl BlobHolds for HoldSome {
    async fn held(
        &self,
        _tx: &mut dyn Tx,
        _tenant: TenantId,
        blob_ids: &[BlobId],
    ) -> Result<HashMap<BlobId, HoldSource>, AppError> {
        Ok(blob_ids
            .iter()
            .filter(|id| self.0.contains(id))
            .map(|id| (*id, HoldSource::SiteSnapshot))
            .collect())
    }
}

#[tokio::test]
async fn the_sweep_pages_past_a_full_page_of_held_blobs() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    let (tenant, short) = seed_tenant(&db.db).await;
    let uow = db.uow();
    let store = Arc::new(FakeBlobStore::default());
    let mut blobs = Vec::new();
    for n in 1..=3u128 {
        let key = format!("t/{short}/{n}");
        let b = blob(tenant, n, &key, None);
        insert(&uow, &b, 1).await;
        put(&*store, &key, b"cipher").await;
        add_refs(&uow, &b, -1).await.unwrap();
        blobs.push(b);
    }
    let mut gc = deps(uow.clone(), store.clone(), GcMode::Enforce, 8 * DAY);
    gc.holds = Arc::new(HoldSome([blobs[0].id, blobs[1].id].into()));
    gc.settings.batch = NonZeroU16::new(2).unwrap();

    let sweep = BlobGc::new(gc);
    let run = sweep.run_once();
    let report = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("the run ends")
        .unwrap();

    assert_eq!((report.candidates, report.held), (3, 2));
    assert_eq!(report.collected, 1);
    assert_eq!(state_of(&uow, &blobs[2]).await, None);
    assert_eq!(state_of(&uow, &blobs[0]).await, Some(BlobState::Active));
    assert_eq!(state_of(&uow, &blobs[1]).await, Some(BlobState::Active));
    assert_eq!(store.keys().len(), 2);
    db.drop().await;
}

// --- a sweep and an upload of the same content, on two connections (task 2.6) -----------------

/// A store that can pause one delete: the delete reports that it was reached and waits for a go
/// before it runs.
#[derive(Debug, Default)]
struct PausingStore {
    inner: FakeBlobStore,
    pause: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl PausingStore {
    /// Pauses the next delete; returns its "reached" signal and its "go" trigger.
    fn pause_next_delete(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (go_tx, go_rx) = oneshot::channel();
        *self.pause.lock().unwrap() = Some((reached_tx, go_rx));
        (reached_rx, go_tx)
    }
}

#[async_trait]
impl BlobStore for PausingStore {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        self.inner.put(key, body, len).await
    }
    async fn get(&self, key: &str) -> Result<ByteStream, BlobError> {
        self.inner.get(key).await
    }
    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        self.inner.get_range(key, range).await
    }
    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError> {
        self.inner.head(key).await
    }
    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        let pause = self.pause.lock().unwrap().take();
        if let Some((reached, go)) = pause {
            let _ = reached.send(());
            let _ = go.await;
        }
        self.inner.delete(key).await
    }
    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        self.inner.list_prefix(prefix, next, limit).await
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        self.inner.copy(from, to).await
    }
    async fn create_multipart(&self, key: &str) -> Result<UploadId, BlobError> {
        self.inner.create_multipart(key).await
    }
    async fn upload_part(
        &self,
        key: &str,
        upload: &UploadId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        self.inner.upload_part(key, upload, number, body, len).await
    }
    async fn complete_multipart(
        &self,
        key: &str,
        upload: &UploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        self.inner.complete_multipart(key, upload, parts).await
    }
    async fn abort_multipart(&self, key: &str, upload: &UploadId) -> Result<(), BlobError> {
        self.inner.abort_multipart(key, upload).await
    }
}

/// An unreferenced blob past the grace period, claimed by a sweep, and the content a new
/// upload of the same bytes staged.
struct Race {
    db: TestDb,
    uow: Arc<PgUnitOfWork>,
    store: Arc<PausingStore>,
    gc: GcDeps,
    old: Blob,
    new: Blob,
    staged: StagedBlob,
}

impl Race {
    async fn new(claimed: bool) -> Option<Self> {
        let db = TestDb::migrated().await?;
        let (tenant, short) = seed_tenant(&db.db).await;
        let uow = db.uow();
        let store = Arc::new(PausingStore::default());
        let key = format!("t/{short}/convergent");
        let old = blob(tenant, 1, &key, Some(b"same"));
        insert(&uow, &old, 1).await;
        put(&store.inner, &key, b"old ciphertext").await;
        add_refs(&uow, &old, -1).await.unwrap();
        let staged = StagedBlob {
            key: format!("staging/{short}/upload"),
            hash: ContentHash::of(b"same"),
            plaintext_len: 4,
            ciphertext_len: 14,
            segment_size: 1 << 16,
        };
        put(&store.inner, &staged.key, b"new ciphertext").await;
        let gc = deps(uow.clone(), store.clone(), GcMode::Enforce, 8 * DAY);
        if claimed {
            let report = mark::claim(&gc, gc.clock.now()).await.unwrap();
            assert_eq!(report.claimed, 1);
        }
        let new = blob(tenant, 2, &key, Some(b"same"));
        Some(Self {
            db,
            uow,
            store,
            gc,
            old,
            new,
            staged,
        })
    }

    /// The upload's transaction up to its copy, as `upload/simple.rs` runs it: the new blob is
    /// inserted and its staged object copied to the blob key.
    async fn upload_until_copied(&self) -> Box<dyn rustdrive_application::Tx> {
        let mut tx = self.uow.begin().await.unwrap();
        let stored = tx.blobs().insert_or_get(&self.new).await.unwrap();
        assert_eq!(
            stored.id, self.new.id,
            "the collecting row is not found by dedup"
        );
        self.store
            .copy(&self.staged.key, &self.new.object_key)
            .await
            .unwrap();
        tx
    }

    /// The rest of the upload: the object-key lock and re-check, the reference, the commit.
    async fn finish_upload(
        store: Arc<PausingStore>,
        new: Blob,
        staged: StagedBlob,
        mut tx: Box<dyn rustdrive_application::Tx>,
    ) {
        keep_new_object(tx.as_mut(), &*store, &new, &staged)
            .await
            .unwrap();
        tx.blobs().add_refs(new.tenant, new.id, 1).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// The committed version's blob is active and its object holds the new ciphertext; the old
    /// row is gone.
    async fn assert_safe(self) {
        assert_eq!(
            state_of(&self.uow, &self.new).await,
            Some(BlobState::Active)
        );
        let object = self.store.inner.object(&self.new.object_key);
        assert_eq!(object.as_deref(), Some(&b"new ciphertext"[..]));
        assert_eq!(state_of(&self.uow, &self.old).await, None);
        self.db.drop().await;
    }
}

/// The sweep's delete step runs whole between the upload's copy and its lock: the upload finds
/// the object gone under the lock and copies it again.
#[tokio::test]
async fn a_sweep_between_the_copy_and_the_lock_is_repaired_by_the_recopy() {
    let Some(race) = Race::new(true).await else {
        return;
    };
    let tx = race.upload_until_copied().await;

    let (report, _) = sweep::collect(&race.gc).await.unwrap();
    assert_eq!(
        report.deleted_objects, 1,
        "the uncommitted row does not protect the key"
    );
    assert!(race.store.inner.object(&race.new.object_key).is_none());

    let (store, new, staged) = (race.store.clone(), race.new.clone(), race.staged.clone());
    Race::finish_upload(store, new, staged, tx).await;
    race.assert_safe().await;
}

/// The upload holds the lock first: the sweep's delete step waits, then sees the committed
/// active row and keeps the object.
#[tokio::test]
async fn a_sweep_after_the_uploads_lock_waits_and_keeps_the_object() {
    let Some(race) = Race::new(true).await else {
        return;
    };
    let mut tx = race.upload_until_copied().await;
    keep_new_object(tx.as_mut(), &*race.store, &race.new, &race.staged)
        .await
        .unwrap();

    let sweep = tokio::spawn({
        let gc = race.gc.clone();
        async move { sweep::collect(&gc).await.unwrap().0 }
    });
    tokio::time::sleep(BLOCKED).await;
    assert!(
        !sweep.is_finished(),
        "the delete step waits for the object-key lock"
    );
    tx.blobs()
        .add_refs(race.new.tenant, race.new.id, 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let report = sweep.await.unwrap();
    assert_eq!((report.collected, report.shared_objects_kept), (1, 1));
    race.assert_safe().await;
}

/// The sweep holds the lock first and is paused just before its delete; the upload copies,
/// then waits for the lock; the sweep deletes the upload's fresh copy and commits; the upload
/// then finds the object gone and copies it again.
#[tokio::test]
async fn an_upload_waiting_on_the_sweeps_lock_copies_again_after_the_delete() {
    let Some(race) = Race::new(true).await else {
        return;
    };
    let (reached, go) = race.store.pause_next_delete();
    let sweep = tokio::spawn({
        let gc = race.gc.clone();
        async move { sweep::collect(&gc).await.unwrap().0 }
    });
    reached.await.unwrap();

    let tx = race.upload_until_copied().await;
    let upload = tokio::spawn(Race::finish_upload(
        race.store.clone(),
        race.new.clone(),
        race.staged.clone(),
        tx,
    ));
    tokio::time::sleep(BLOCKED).await;
    assert!(
        !upload.is_finished(),
        "the upload waits for the object-key lock"
    );
    go.send(()).unwrap();

    let report = sweep.await.unwrap();
    assert_eq!(report.deleted_objects, 1);
    upload.await.unwrap();
    race.assert_safe().await;
}

/// A dedup hit and the claim on the same row: whichever locks the row first wins. A hit that
/// holds the row makes the claim skip it; a claim that holds it makes the hit fail with
/// `conflict` (the upload is retried and stores a new blob).
#[tokio::test]
async fn a_dedup_hit_and_a_claim_never_both_win() {
    let Some(race) = Race::new(false).await else {
        return;
    };
    let (uow, old) = (race.uow.clone(), race.old.clone());

    let mut hit = uow.begin().await.unwrap();
    hit.blobs().add_refs(old.tenant, old.id, 1).await.unwrap();
    let report = mark::claim(&race.gc, race.gc.clock.now()).await.unwrap();
    assert_eq!(
        (report.candidates, report.claimed),
        (0, 0),
        "a locked row is skipped"
    );
    hit.rollback().await.unwrap();

    let mut claim = uow.begin().await.unwrap();
    let marked_before = race.gc.clock.now() - race.gc.settings.grace;
    let found = claim
        .blobs()
        .gc_candidates(marked_before, None, 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    claim
        .blobs()
        .claim_for_collection(old.tenant, &[old.id])
        .await
        .unwrap();
    let late_hit = tokio::spawn({
        let (uow, old) = (uow.clone(), old.clone());
        async move { add_refs(&uow, &old, 1).await }
    });
    tokio::time::sleep(BLOCKED).await;
    assert!(!late_hit.is_finished(), "the hit waits for the claim");
    claim.commit().await.unwrap();

    assert_eq!(late_hit.await.unwrap(), Err(ErrorCode::Conflict));
    assert_eq!(state_of(&uow, &old).await, Some(BlobState::Collecting));
    race.db.drop().await;
}

// --- reconciliation (task 2.3) ----------------------------------------------------------------

/// An `uploads` row naming `staging_key`.
async fn seed_upload(db: &Database, tenant: TenantId, staging_key: &str) {
    sqlx::query(
        "INSERT INTO uploads (tenant_id, id, created_by, target_kind, parent_id, name, mime_type,
                              length, staging_key, wrapped_dek, kek_version, cipher,
                              sealed_state, expires_at)
         VALUES ($1, $2, 'alice', 'new_file', $2, 'f', 'text/plain', 10, $3, '\\x01', 1,
                 'aes256gcm', '\\x01', now() + interval '1 day')",
    )
    .bind(tenant.as_uuid())
    .bind(Uuid::now_v7())
    .bind(staging_key)
    .execute(db.pool())
    .await
    .unwrap();
}

/// The objects and rows reconciliation is checked against.
struct Layout {
    live: String,
    missing: Blob,
    orphan: String,
    staging_orphan: String,
    staging_in_use: String,
}

async fn layout(db: &Database, store: &dyn BlobStore) -> (TenantId, Layout) {
    let (tenant, short) = seed_tenant(db).await;
    let uow = PgUnitOfWork::new(db);
    let live = blob(tenant, 1, &format!("t/{short}/live"), Some(b"l1"));
    insert(&uow, &live, 1).await;
    put(store, &live.object_key, b"cipher").await;
    let missing = blob(tenant, 2, &format!("t/{short}/missing"), Some(b"l2"));
    insert(&uow, &missing, 1).await;
    let layout = Layout {
        live: live.object_key,
        missing,
        orphan: format!("t/{short}/stray"),
        staging_orphan: format!("staging/{short}/abandoned"),
        staging_in_use: format!("staging/{short}/in-use"),
    };
    seed_upload(db, tenant, &layout.staging_in_use).await;
    for key in [
        &layout.orphan,
        &layout.staging_orphan,
        &layout.staging_in_use,
    ] {
        put(store, key, b"x").await;
    }
    (tenant, layout)
}

/// One reconciliation pass with a clock `ahead` of the database's.
async fn reconcile(
    uow: &Arc<PgUnitOfWork>,
    store: &Arc<dyn BlobStore>,
    mode: GcMode,
    ahead: Duration,
) -> ReconcileReport {
    let pass = BlobReconcile::new(deps(uow.clone(), store.clone(), mode, ahead));
    pass.run_once().await.unwrap()
}

async fn exists(store: &Arc<dyn BlobStore>, key: &str) -> bool {
    store.head(key).await.is_ok()
}

/// Runs reconciliation now, then after the grace period, and checks what it kept and deleted.
async fn reconcile_and_check(db: &TestDb, store: Arc<dyn BlobStore>) {
    let (_, l) = layout(&db.db, &*store).await;
    let uow = db.uow();

    let report = reconcile(&uow, &store, GcMode::Enforce, DAY).await;
    assert_eq!((report.orphans_seen, report.orphans_deleted), (2, 0));
    let missing: Vec<BlobId> = report.missing.iter().map(|m| m.blob).collect();
    assert_eq!(missing, vec![l.missing.id], "a missing object is reported");

    let report = reconcile(&uow, &store, GcMode::DryRun, 30 * DAY).await;
    assert_eq!(report.would_delete.len(), 2);
    assert!(exists(&store, &l.orphan).await, "a dry run deletes nothing");

    let report = reconcile(&uow, &store, GcMode::Enforce, 30 * DAY).await;
    assert_eq!(report.orphans_deleted, 2);
    check_after_the_grace_period(&uow, &store, l).await;
}

/// The orphans are gone; the live object, the staging object an upload names and the row of
/// the missing object stay. Removes what is left, so a shared bucket stays clean.
async fn check_after_the_grace_period(
    uow: &Arc<PgUnitOfWork>,
    store: &Arc<dyn BlobStore>,
    l: Layout,
) {
    assert!(!exists(store, &l.orphan).await);
    assert!(!exists(store, &l.staging_orphan).await);
    assert!(exists(store, &l.staging_in_use).await, "an upload names it");
    assert!(exists(store, &l.live).await);
    let row = state_of(uow, &l.missing).await;
    assert_eq!(row, Some(BlobState::Active), "the row stays");
    for key in [l.live, l.staging_in_use] {
        store.delete(&key).await.unwrap();
    }
}

#[tokio::test]
async fn reconciliation_deletes_old_orphans_reports_missing_objects_and_spares_uploads() {
    let Some(db) = TestDb::migrated().await else {
        return;
    };
    reconcile_and_check(&db, Arc::new(FakeBlobStore::default())).await;
    db.drop().await;
}
