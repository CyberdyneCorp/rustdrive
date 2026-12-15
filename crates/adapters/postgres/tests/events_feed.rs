//! The change feed's `EventReader` (task 9.3): the safe watermark under concurrent writers,
//! filters, retention.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::event_reader::{EventQuery, QuotaAudience};
use rustdrive_application::{ErrorCode, Tx, UnitOfWork};
use rustdrive_domain::{
    DriveId, EventKind, EventSeq, NewEvent, NodeId, SubjectId, TenantId, Timestamp,
};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
    }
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

async fn fresh_db(max_connections: u32) -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_feed_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections,
    })
    .unwrap();
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    db.migrate().await.unwrap();
    Some(db)
}

async fn seed_tenant(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(format!("{n:x}"))
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

fn drive(n: u128) -> DriveId {
    DriveId::from_uuid(Uuid::from_u128(n))
}

fn renamed(tenant: TenantId, drive: DriveId, actor: &str) -> NewEvent {
    NewEvent::new(tenant, EventKind::FileRenamed, Some(SubjectId::new(actor)))
        .drive(drive)
        .change("name", "a", "b")
}

/// Appends `event` in an open transaction and returns it with the event's sequence number.
async fn open_write(uow: &PgUnitOfWork, event: &NewEvent) -> (Box<dyn Tx>, EventSeq) {
    let mut tx = uow.begin().await.unwrap();
    let seq = tx.events().append(event).await.unwrap();
    (tx, seq)
}

async fn write(uow: &PgUnitOfWork, event: &NewEvent) -> EventSeq {
    let (tx, seq) = open_write(uow, event).await;
    tx.commit().await.unwrap();
    seq
}

fn query(tenant: TenantId, after: EventSeq, up_to: EventSeq) -> EventQuery {
    EventQuery {
        tenant,
        after,
        up_to,
        drives: None,
        visible_to: None,
        quota: None,
        limit: 1000,
    }
}

async fn watermark(uow: &PgUnitOfWork) -> Result<EventSeq, rustdrive_application::AppError> {
    let mut tx = uow.begin().await.unwrap();
    tx.event_reader().safe_watermark().await
}

async fn read(uow: &PgUnitOfWork, q: &EventQuery) -> Vec<EventSeq> {
    let mut tx = uow.begin().await.unwrap();
    let events = tx.event_reader().read(q).await.unwrap();
    events.iter().map(|e| e.seq).collect()
}

#[tokio::test]
async fn the_watermark_waits_for_a_writer_that_drew_a_lower_number() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let uow = Arc::new(PgUnitOfWork::new(&db));

    let (slow, first) = open_write(&uow, &renamed(tenant, drive(1), "a")).await;
    let second = write(&uow, &renamed(tenant, drive(1), "b")).await;
    assert!(second > first);

    let reader = tokio::spawn({
        let uow = uow.clone();
        async move { watermark(&uow).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!reader.is_finished(), "seq {first} is still in flight");
    slow.commit().await.unwrap();
    let up_to = reader.await.unwrap();

    assert!(up_to >= second);
    let seen = read(&uow, &query(tenant, EventSeq(0), up_to)).await;
    assert_eq!(seen, [first, second], "both, in sequence order");
}

#[tokio::test]
async fn a_rolled_back_writer_releases_the_watermark_and_leaves_no_event() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let uow = PgUnitOfWork::new(&db);

    let (doomed, _) = open_write(&uow, &renamed(tenant, drive(1), "a")).await;
    let kept = write(&uow, &renamed(tenant, drive(1), "b")).await;
    doomed.rollback().await.unwrap();

    let up_to = watermark(&uow).await.unwrap();
    assert_eq!(read(&uow, &query(tenant, EventSeq(0), up_to)).await, [kept]);
}

#[tokio::test]
async fn a_stuck_writer_makes_the_feed_unavailable_but_other_transactions_do_not() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let uow = PgUnitOfWork::new(&db);

    // A long transaction that writes something other than events holds an xid, not the feed.
    let mut other = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                     convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
                 VALUES (gen_random_uuid(), 'org-x', 'X', 'x', 'k', '\\x00', '\\x00', '\\x00')",
    )
    .execute(&mut *other)
    .await
    .unwrap();
    let seq = write(&uow, &renamed(tenant, drive(1), "a")).await;
    assert!(watermark(&uow).await.unwrap() >= seq);

    let (stuck, _) = open_write(&uow, &renamed(tenant, drive(1), "b")).await;
    let err = watermark(&uow).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(err.retry_after().is_some());
    stuck.rollback().await.unwrap();
    other.rollback().await.unwrap();
}

#[tokio::test]
async fn concurrent_writers_are_read_once_each_in_sequence_order() {
    const WRITERS: u128 = 8;
    const EACH: u64 = 15;
    let Some(db) = fresh_db(16).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let uow = Arc::new(PgUnitOfWork::new(&db));

    let mut writers = tokio::task::JoinSet::new();
    for w in 0..WRITERS {
        let uow = uow.clone();
        writers.spawn(async move {
            let mut seqs = Vec::new();
            for i in 0..EACH {
                let (tx, seq) = open_write(&uow, &renamed(tenant, drive(w), "w")).await;
                // Commit out of draw order: later draws often commit first.
                let pause = (u64::try_from(w).unwrap() * 7 + i * 3) % 11;
                tokio::time::sleep(Duration::from_millis(pause)).await;
                tx.commit().await.unwrap();
                seqs.push(seq);
            }
            seqs
        });
    }
    let writing = tokio::spawn(async move {
        let mut written = BTreeSet::new();
        while let Some(seqs) = writers.join_next().await {
            written.extend(seqs.unwrap());
        }
        written
    });

    // Poll like a client until the writers are done and one more pass is caught up. A skipped
    // event is never returned later: the cursor has already moved past it.
    let mut cursor = EventSeq(0);
    let mut seen = Vec::new();
    let mut last_pass = false;
    loop {
        let done = writing.is_finished();
        let up_to = watermark(&uow).await.unwrap();
        let mut q = query(tenant, cursor, up_to);
        q.limit = 7;
        let page = read(&uow, &q).await;
        let full = page.len() == 7;
        cursor = if full { *page.last().unwrap() } else { up_to };
        seen.extend(page);
        if last_pass && !full {
            break;
        }
        last_pass = done;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let written = writing.await.unwrap();
    assert_eq!(
        written.len(),
        usize::try_from(WRITERS * u128::from(EACH)).unwrap()
    );
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "strictly increasing");
    assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), written);
}

#[tokio::test]
async fn reads_filter_by_tenant_range_drive_and_feed_visibility() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let other = seed_tenant(&db, 2).await;
    let uow = PgUnitOfWork::new(&db);

    let a = write(&uow, &renamed(tenant, drive(1), "alice")).await;
    let b = write(&uow, &renamed(tenant, drive(2), "bob")).await;
    write(&uow, &renamed(other, drive(1), "alice")).await;
    let bob = Some(SubjectId::new("bob"));
    let alice = Some(SubjectId::new("alice"));
    let denied = NewEvent::new(tenant, EventKind::AuthzDenied, bob.clone()).drive(drive(1));
    let denied = write(&uow, &denied).await;
    let star = NewEvent::new(tenant, EventKind::FileStarred, bob.clone()).drive(drive(1));
    let star = write(&uow, &star).await;
    let tenant_wide = write(&uow, &NewEvent::new(tenant, EventKind::DriveCreated, None)).await;
    let up_to = watermark(&uow).await.unwrap();

    let all = query(tenant, EventSeq(0), up_to);
    assert_eq!(read(&uow, &all).await, [a, b, denied, star, tenant_wide]);
    let later = query(tenant, a, b);
    assert_eq!(read(&uow, &later).await, [b]);

    let mut feed = query(tenant, EventSeq(0), up_to);
    feed.drives = Some(vec![drive(1)]);
    feed.visible_to = alice;
    assert_eq!(
        read(&uow, &feed).await,
        [a],
        "denials hidden, stars only to bob"
    );
    feed.visible_to = bob;
    assert_eq!(read(&uow, &feed).await, [a, star]);
    feed.drives = Some(Vec::new());
    assert_eq!(read(&uow, &feed).await, []);

    let mut tx = uow.begin().await.unwrap();
    let events = tx.event_reader().read(&later).await.unwrap();
    let e = &events[0];
    assert_eq!(e.tenant, tenant);
    assert_eq!(e.drive, Some(drive(2)));
    assert_eq!(e.actor.as_ref().unwrap().as_str(), "bob");
    assert_eq!(e.kind, EventKind::FileRenamed);
    assert_eq!(e.payload["name"]["new"], "b");
    assert!(!e.audited);
}

#[tokio::test]
async fn quota_events_are_read_for_their_audience_whatever_the_drives() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let uow = PgUnitOfWork::new(&db);
    let a = write(&uow, &renamed(tenant, drive(1), "alice")).await;
    let tenant_level =
        NewEvent::new(tenant, EventKind::QuotaWarning, None).field("scope", "tenant");
    let tenant_level = write(&uow, &tenant_level).await;
    let bobs = NewEvent::new(tenant, EventKind::QuotaExceeded, None)
        .field("scope", "user")
        .field("subject", "bob");
    let bobs = write(&uow, &bobs).await;
    let up_to = watermark(&uow).await.unwrap();

    let mut feed = query(tenant, EventSeq(0), up_to);
    feed.drives = Some(vec![drive(1)]);
    feed.visible_to = Some(SubjectId::new("bob"));
    assert_eq!(read(&uow, &feed).await, [a], "no audience: no quota event");
    feed.quota = Some(QuotaAudience { admin: false });
    assert_eq!(read(&uow, &feed).await, [a, bobs], "the user it names");
    feed.visible_to = Some(SubjectId::new("carol"));
    assert_eq!(read(&uow, &feed).await, [a]);
    feed.quota = Some(QuotaAudience { admin: true });
    assert_eq!(read(&uow, &feed).await, [a, tenant_level, bobs]);
    feed.drives = Some(Vec::new());
    assert_eq!(read(&uow, &feed).await, [tenant_level, bobs]);
    let mut tx = uow.begin().await.unwrap();
    for event in tx.event_reader().read(&feed).await.unwrap() {
        assert!(
            feed.matches(&event),
            "the reference filter agrees: {event:?}"
        );
    }
}

#[tokio::test]
async fn recent_events_of_a_node_are_read_by_kind_and_time_in_sequence_order() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let other = seed_tenant(&db, 2).await;
    let uow = PgUnitOfWork::new(&db);
    let node = NodeId::from_uuid(Uuid::from_u128(7));
    let of = |tenant, kind, node| {
        NewEvent::new(tenant, kind, None)
            .drive(drive(1))
            .node_id(node)
    };

    let old = write(&uow, &of(tenant, EventKind::FileCreated, node)).await;
    let moved = write(&uow, &of(tenant, EventKind::FileMoved, node)).await;
    write(&uow, &of(tenant, EventKind::VersionCreated, node)).await;
    let renamed = write(&uow, &of(tenant, EventKind::FileRenamed, node)).await;
    let elsewhere = NodeId::from_uuid(Uuid::from_u128(8));
    write(&uow, &of(tenant, EventKind::FileRenamed, elsewhere)).await;
    write(&uow, &of(other, EventKind::FileRenamed, node)).await;
    sqlx::query("UPDATE events SET at = now() - interval '1 hour' WHERE seq = $1")
        .bind(old.0)
        .execute(db.pool())
        .await
        .unwrap();

    let since = Timestamp::now_utc() - Duration::from_secs(60);
    let kinds = [
        EventKind::FileCreated,
        EventKind::FileMoved,
        EventKind::FileRenamed,
    ];
    let mut tx = uow.begin().await.unwrap();
    let events = tx
        .event_reader()
        .recent_for_node(tenant, node, &kinds, since)
        .await
        .unwrap();
    let seqs: Vec<EventSeq> = events.iter().map(|e| e.seq).collect();
    assert_eq!(
        seqs,
        [moved, renamed],
        "in the window, of these kinds, this node only"
    );
    assert!(
        events
            .iter()
            .all(|e| e.tenant == tenant && e.node == Some(node))
    );
}

#[tokio::test]
async fn the_purge_keeps_recent_and_unchained_audited_events() {
    let Some(db) = fresh_db(5).await else { return };
    let tenant = seed_tenant(&db, 1).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.event_reader().oldest(tenant).await.unwrap(), None);
    drop(tx);

    let old = write(&uow, &renamed(tenant, drive(1), "a")).await;
    let unchained = NewEvent::new(tenant, EventKind::FileDeleted, None).drive(drive(1));
    let unchained = write(&uow, &unchained).await;
    let recent = write(&uow, &renamed(tenant, drive(1), "a")).await;
    sqlx::query("UPDATE events SET at = now() - interval '40 days' WHERE seq = ANY($1)")
        .bind(vec![old.0, unchained.0])
        .execute(db.pool())
        .await
        .unwrap();

    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.event_reader().oldest(tenant).await.unwrap(), Some(old));
    let cutoff = Timestamp::now_utc() - Duration::from_hours(24 * 30);
    let deleted = tx.event_reader().purge_before(cutoff, 10).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(deleted, 1);
    let up_to = watermark(&uow).await.unwrap();
    let left = read(&uow, &query(tenant, EventSeq(0), up_to)).await;
    assert_eq!(left, [unchained, recent]);
}

/// Inserts an event of `tenant` as a tenant move imports it (`moved_in`), with `seq` if given.
async fn import_event(db: &Database, tenant: TenantId, seq: Option<i64>, audited: bool) -> i64 {
    sqlx::query_scalar(
        r#"INSERT INTO events (seq, tenant_id, drive_id, actor_id, kind, payload, audited,
                               moved_in)
           VALUES (COALESCE($1, events_next_seq()), $2, $3, 'a', 'file.renamed',
                   '{"name": {"old": "a", "new": "b"}}', $4, true)
           RETURNING seq"#,
    )
    .bind(seq)
    .bind(tenant.as_uuid())
    .bind(drive(1).as_uuid())
    .bind(audited)
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn moved_in_events_reach_the_feed_but_not_the_bus_consumers() {
    let Some(db) = fresh_db(5).await else { return };
    let (moved, local) = (seed_tenant(&db, 1).await, seed_tenant(&db, 2).await);
    let uow = PgUnitOfWork::new(&db);
    let imported = EventSeq(import_event(&db, moved, None, false).await);
    let written = write(&uow, &renamed(local, drive(1), "a")).await;
    let up_to = watermark(&uow).await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let listed = tx
        .event_reader()
        .tenants_with_kinds(EventSeq(0), up_to, &[EventKind::FileRenamed])
        .await
        .unwrap();
    drop(tx);
    assert_eq!(
        listed,
        [local],
        "the source shard already acted on imported events"
    );
    let feed = read(&uow, &query(moved, EventSeq(0), up_to)).await;
    assert_eq!(feed, [imported], "the change feed spans the move");
    assert_eq!(
        read(&uow, &query(local, EventSeq(0), up_to)).await,
        [written]
    );
}

#[tokio::test]
async fn the_purge_matches_audit_entries_by_tenant() {
    // Two tenants hold the same `seq` once one has moved in; only the chained event may go.
    let Some(db) = fresh_db(5).await else { return };
    let (chained, unchained) = (seed_tenant(&db, 1).await, seed_tenant(&db, 2).await);
    let seq = 1_000_000;
    import_event(&db, chained, Some(seq), true).await;
    import_event(&db, unchained, Some(seq), true).await;
    sqlx::query(
        "INSERT INTO audit_log (tenant_id, seq, event_seq, prev_hash, entry_hash, action, at)
         VALUES ($1, 1, $2, decode(repeat('00', 32), 'hex'), '\\x01', 'file.renamed', now())",
    )
    .bind(chained.as_uuid())
    .bind(seq)
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE events SET at = now() - interval '40 days'")
        .execute(db.pool())
        .await
        .unwrap();

    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let cutoff = Timestamp::now_utc() - Duration::from_hours(24 * 30);
    assert_eq!(tx.event_reader().purge_before(cutoff, 10).await.unwrap(), 1);
    tx.commit().await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT tenant_id FROM events")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(left, [unchained.as_uuid()]);
}
