//! Retention and legal hold on PostgreSQL (retention task 1.6): the contract the fakes pass too,
//! and what only a database has: the triggers of migration 1401 agreeing with the coverage
//! checks, their refusal as `retained`, the order of holds and deletions, and the release grace
//! on the database's clock.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: one test moves a release back in time);
//! skipped otherwise. Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::fakes::FakeClock;
use rustdrive_application::ports::DeletionScope;
use rustdrive_application::retention::contract::World;
use rustdrive_application::retention::{AutomaticDeletion, RetentionSettings, Stopped};
use rustdrive_application::{AppError, ErrorCode, Tx, UnitOfWork};
use rustdrive_domain::shard::ShardId;
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, Deletion, HoldId, HoldTarget, KekState, KekVersion, Locator,
    NodeId, RELEASE_GRACE, SubjectId,
};
use rustdrive_postgres::PgUnitOfWork;
use sqlx::{Connection, Executor, PgConnection};
use uuid::Uuid;

use moves_support::{TestDb, api_conn, shard_db, sqlstate};

/// A refused deletion (migration 1401).
const RETAINED: &str = "RD002";

async fn database() -> Option<(Arc<dyn UnitOfWork>, TestDb)> {
    let db = shard_db().await?;
    Some((Arc::new(PgUnitOfWork::new(&db)), db))
}

mod contract {
    rustdrive_application::retention_contract_tests!(super::database());
}

mod due_contract {
    rustdrive_application::retention_due_contract_tests!(super::database());
}

async fn world() -> Option<(World, TestDb)> {
    let (uow, db) = database().await?;
    Some((World::seed(uow).await, db))
}

/// Every node of the world, files and folders.
fn nodes(w: &World) -> [NodeId; 9] {
    [
        w.team,
        w.docs,
        w.a,
        w.sub,
        w.b,
        w.other,
        w.c,
        w.alice_drive,
        w.p,
    ]
}

async fn preserved(w: &World, scope: DeletionScope<'_>, deletion: Deletion) -> bool {
    let mut tx = w.uow.begin().await.unwrap();
    let preserved = tx.retention().is_preserved(w.tenant, scope, deletion).await;
    preserved.unwrap()
}

fn code<T: std::fmt::Debug>(result: Result<T, AppError>) -> Option<ErrorCode> {
    result.err().map(|e| e.code())
}

/// The triggers refuse a delete exactly when the coverage check says it would meet preserved
/// content: otherwise a use case that asked first would fail half way, or not be stopped.
#[tokio::test]
async fn the_triggers_agree_with_the_coverage_checks() {
    let Some((w, _db)) = world().await else {
        return;
    };
    let user = |name: &str| HoldTarget::User(SubjectId::new(name));
    let target_sets = [
        vec![HoldTarget::File(w.b)],
        vec![HoldTarget::Folder(w.docs)],
        vec![HoldTarget::Drive(w.alice_drive)],
        vec![user("alice")],
        vec![user("bob")],
        vec![user("carol"), HoldTarget::File(w.p)],
    ];
    let mut tx = w.uow.begin().await.unwrap();
    tx.tree().quarantine(w.tenant, w.c).await.unwrap();
    tx.commit().await.unwrap();
    let mut refusals = 0;
    for (n, targets) in target_sets.iter().enumerate() {
        let hold = w.hold(n as u128 + 1, targets).await;
        for node in nodes(&w) {
            let expected = preserved(&w, DeletionScope::Subtree(node), Deletion::Requested).await;
            let mut tx = w.uow.begin().await.unwrap();
            let deleted = tx.tree().delete_subtree(w.tenant, node).await;
            let refused = (code(deleted) == Some(ErrorCode::Retained)).then_some(());
            assert_eq!(refused.is_some(), expected, "{targets:?}: {node}");
            refusals += usize::from(expected);
        }
        for version in [w.a1, w.a2] {
            let scope = DeletionScope::Versions(&[version]);
            let expected = preserved(&w, scope, Deletion::Requested).await;
            let mut tx = w.uow.begin().await.unwrap();
            let refused = code(tx.versions().delete(w.tenant, version).await);
            assert_eq!(refused, expected.then_some(ErrorCode::Retained));
        }
        for n in 1..=4 {
            let blob = BlobId::from_uuid(Uuid::from_u128(0xB0 + n));
            let scope = DeletionScope::Blob(blob);
            let expected = preserved(&w, scope, Deletion::Requested).await;
            let mut tx = w.uow.begin().await.unwrap();
            let refused = code(tx.blobs().destroy(w.tenant, blob).await);
            assert_eq!(refused, expected.then_some(ErrorCode::Retained));
        }
        let mut tx = w.uow.begin().await.unwrap();
        let destroyed = KekState::Destroyed;
        let refused = tx
            .tenants()
            .set_kek_state(w.tenant, KekVersion::FIRST, destroyed)
            .await;
        assert_eq!(code(refused), Some(ErrorCode::Retained), "{targets:?}");
        drop(tx);
        w.release(hold).await.unwrap();
    }
    assert!(refusals > 10, "the sets hold something: {refusals}");

    // Nothing is held any more: the database lets everything go, whatever the grace says.
    let mut tx = w.uow.begin().await.unwrap();
    tx.versions().delete(w.tenant, w.a1).await.unwrap();
    let gone = tx.tree().delete_subtree(w.tenant, w.docs).await.unwrap();
    assert_eq!(gone.len(), 4);
    tx.commit().await.unwrap();
}

/// A node deleted in parts is judged part by part (R5): what is below a held node is held.
#[tokio::test]
async fn deleting_leaves_first_is_refused_too() {
    let Some((w, _db)) = world().await else {
        return;
    };
    w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
    let mut tx = w.uow.begin().await.unwrap();
    let part = tx.tree().next_delete_part(w.tenant, w.team, 2).await;
    let part: Vec<NodeId> = part.unwrap().iter().map(|n| n.id).collect();
    assert_eq!(part.len(), 2);
    let deleted = tx.tree().delete_nodes(w.tenant, &part).await;
    let held = part.iter().any(|n| [w.a, w.b].contains(n));
    assert_eq!(code(deleted) == Some(ErrorCode::Retained), held);
    drop(tx);
    let mut tx = w.uow.begin().await.unwrap();
    let deleted = tx.tree().delete_nodes(w.tenant, &[w.b]).await;
    assert_eq!(code(deleted), Some(ErrorCode::Retained));
}

/// Runs several statements on a session of their own.
async fn script(db: &TestDb, sql: &str) {
    let mut conn = PgConnection::connect(&db.url).await.unwrap();
    conn.execute(sqlx::AssertSqlSafe(sql.to_owned()))
        .await
        .unwrap();
}

/// The backend waiting for a lock that `holder` has, once there is one.
async fn wait_until_blocked(db: &TestDb, holder: i32) {
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND $1 = ANY (pg_blocking_pids(pid))",
        )
        .bind(holder)
        .fetch_one(db.pool())
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nothing waits for backend {holder}");
}

async fn backend(conn: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// Holds and unchecked deletions (no lock but the trigger's) come one after the other: a hold
/// waits for the deletion in flight, and a deletion that waited for a hold is refused.
#[tokio::test]
async fn a_hold_and_a_deletion_wait_for_each_other() {
    let Some((w, db)) = world().await else { return };
    let w = Arc::new(w);
    let delete = |node: NodeId| {
        format!(
            "DELETE FROM nodes WHERE tenant_id = '{}' AND id = '{node}'",
            w.tenant
        )
    };

    let mut deleter = api_conn(&db).await;
    let pid = backend(&mut deleter).await;
    execute_on(&mut deleter, "BEGIN").await;
    execute_on(&mut deleter, &delete(w.c)).await;
    let placing = {
        let w = w.clone();
        tokio::spawn(async move { w.hold(1, &[HoldTarget::Folder(w.other)]).await })
    };
    wait_until_blocked(&db, pid).await;
    assert!(!placing.is_finished(), "the hold waits for the deletion");
    execute_on(&mut deleter, "COMMIT").await;
    let first = placing.await.unwrap();
    assert_eq!(
        sqlstate(&mut deleter, &delete(w.other)).await.as_deref(),
        Some(RETAINED)
    );
    w.release(first).await.unwrap();

    // The other way round: the hold is being placed when each kind of deletion starts.
    let tenant = w.tenant;
    for (n, statement) in [
        delete(w.p),
        format!(
            "DELETE FROM versions WHERE tenant_id = '{tenant}' AND node_id = '{}'",
            w.p
        ),
        format!(
            "UPDATE blobs b SET wrapped_dek = NULL, state = 'destroyed' FROM versions v
             WHERE b.tenant_id = '{tenant}' AND v.blob_id = b.id AND v.node_id = '{}'",
            w.p
        ),
        format!(
            "UPDATE tenant_keks SET wrapped = NULL, state = 'destroyed'
             WHERE tenant_id = '{tenant}'"
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let hold = Uuid::from_u128(0x100 + n as u128);
        let mut placer = PgConnection::connect(&db.url).await.unwrap();
        let pid = backend(&mut placer).await;
        execute_on(&mut placer, "BEGIN").await;
        let place = format!(
            "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by)
             VALUES ('{tenant}', '{hold}', 'h', 'r', 'admin')"
        );
        execute_on(&mut placer, &place).await;
        let mut deleter = api_conn(&db).await;
        let sql = statement.clone();
        let deleting = tokio::spawn(async move { sqlstate(&mut deleter, &sql).await });
        wait_until_blocked(&db, pid).await;
        let target = format!(
            "INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, node_id, added_by)
             VALUES ('{tenant}', '{hold}', 'file', '{}', 'admin')",
            w.p
        );
        execute_on(&mut placer, &target).await;
        execute_on(&mut placer, "COMMIT").await;
        let outcome = deleting.await.unwrap();
        assert_eq!(outcome.as_deref(), Some(RETAINED), "{statement}");
        w.release(HoldId::from_uuid(hold)).await.unwrap();
    }
}

async fn execute_on(conn: &mut PgConnection, sql: &str) {
    assert_eq!(sqlstate(conn, sql).await, None, "{sql}");
}

/// Two moves out of a held folder at once: neither waits for the other.
#[tokio::test]
async fn concurrent_moves_do_not_block_each_other() {
    let Some((w, _db)) = world().await else {
        return;
    };
    let hold = w.hold(1, &[HoldTarget::Folder(w.docs)]).await;
    let follow = |node: NodeId| rustdrive_application::ports::Departure {
        tenant: w.tenant,
        node,
        new_parent: w.other,
        by: None,
        at: time::OffsetDateTime::now_utc(),
    };
    let mut one: Box<dyn Tx> = w.uow.begin().await.unwrap();
    let mut two: Box<dyn Tx> = w.uow.begin().await.unwrap();
    let both = async {
        let first = one.legal_holds().follow_move(follow(w.a)).await;
        let second = two.legal_holds().follow_move(follow(w.sub)).await;
        one.commit().await.unwrap();
        two.commit().await.unwrap();
        (first.unwrap(), second.unwrap())
    };
    let followed = tokio::time::timeout(Duration::from_secs(10), both).await;
    assert_eq!(followed.expect("no wait"), (vec![hold], vec![hold]));
}

/// R8: the database's clock ends the grace, and its length is the domain's.
#[tokio::test]
async fn the_release_grace_ends_after_seven_days() {
    let Some((w, db)) = world().await else { return };
    let grace: f64 =
        sqlx::query_scalar("SELECT extract(epoch FROM rustdrive_release_grace())::float8")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!((grace - RELEASE_GRACE.as_secs_f64()).abs() < f64::EPSILON);

    let hold = w.hold(1, &[HoldTarget::File(w.a)]).await;
    w.release(hold).await.unwrap();
    for (age, kept) in [("6 days 23 hours", true), ("7 days 1 second", false)] {
        // Only replication, or a superuser pretending to be it, can write a release's time.
        script(
            &db,
            &format!(
                "SET session_replication_role = replica;
                 UPDATE legal_holds SET released_at = now() - interval '{age}';
                 SET session_replication_role = origin;"
            ),
        )
        .await;
        let scope = DeletionScope::Subtree(w.docs);
        assert_eq!(
            preserved(&w, scope, Deletion::Automatic).await,
            kept,
            "{age}"
        );
        assert!(!preserved(&w, scope, Deletion::Requested).await, "{age}");
    }
}

/// Keys shredded before the hold left the content unreadable: the blob may still be marked
/// destroyed, or every upload of the same content, and every key rotation, would fail.
#[tokio::test]
async fn a_blob_whose_key_was_already_destroyed_can_be_marked_destroyed() {
    let Some((w, db)) = world().await else { return };
    let locator = Locator(vec![7; 32]);
    let stale = BlobId::from_uuid(Uuid::from_u128(0xB1));
    sqlx::query("UPDATE blobs SET confidential = false, locator = $2 WHERE id = $1")
        .bind(stale.as_uuid())
        .bind(locator.0.as_slice())
        .execute(db.pool())
        .await
        .unwrap();
    script(
        &db,
        "UPDATE tenant_keks SET state = 'destroyed', wrapped = NULL;
         INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         SELECT tenant_id, 2, '\\x01', kms_key_id, 'active' FROM tenant_keks",
    )
    .await;
    w.hold(1, &[HoldTarget::File(w.a)]).await;

    let mut tx = w.uow.begin().await.unwrap();
    let fresh = Blob {
        id: BlobId::from_uuid(Uuid::from_u128(0xBF)),
        tenant: w.tenant,
        locator: Some(locator),
        object_key: "t/x/fresh".into(),
        size: 1,
        refcount: 0,
        wrapped_dek: Some(vec![1]),
        kek_version: KekVersion(2),
        cipher: Cipher::default(),
        segment_size: 65_536,
        confidential: false,
        state: BlobState::Active,
        created_at: time::OffsetDateTime::now_utc(),
    };
    let stored = tx.blobs().insert_or_get(&fresh).await.unwrap();
    assert_eq!(stored.id, fresh.id, "the unreadable blob does not dedup");
    let old = tx.blobs().get(w.tenant, stale).await.unwrap().unwrap();
    assert_eq!(old.state, BlobState::Destroyed);
}

/// The clock guard (R17) compares PostgreSQL's clock with the worker's.
#[tokio::test]
async fn automatic_deletion_stops_while_the_databases_clock_is_off() {
    let Some((uow, _db)) = database().await else {
        return;
    };
    let clock = Arc::new(FakeClock::default());
    let settings = RetentionSettings::default();
    let switch = AutomaticDeletion::new(uow, clock.clone(), settings, ShardId::single());
    let now = sqlx::types::time::OffsetDateTime::now_utc();
    clock.set(now);
    assert_eq!(switch.stopped().await.unwrap(), None);
    for worker in [
        now - Duration::from_hours(24 * 365),
        now + Duration::from_mins(6),
    ] {
        clock.set(worker);
        assert_eq!(switch.stopped().await.unwrap(), Some(Stopped::ClockSkew));
    }
    clock.set(now);
    assert_eq!(switch.stopped().await.unwrap(), None);
}

/// A policy change that keeps content longer applies at once (R3): it waits for a purge in
/// flight, and the purge's next transaction sees it.
#[tokio::test]
async fn a_policy_change_waits_for_a_deletion_in_flight() {
    let Some((w, _db)) = world().await else {
        return;
    };
    let mut deletion = w.uow.begin().await.unwrap();
    deletion.retention().lock_shared(w.tenant).await.unwrap();
    let (uow, tenant) = (w.uow.clone(), w.tenant);
    let change = tokio::spawn(async move {
        let mut tx = uow.begin().await.unwrap();
        tx.retention().lock_exclusive(tenant).await.unwrap();
        tx.commit().await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!change.is_finished(), "the change waits");
    deletion.rollback().await.unwrap();
    change.await.unwrap();
}
