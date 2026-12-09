//! Copying a tenant between two shard databases (phase 8, decisions T9, T16 and T17, tasks
//! 6.4 and 6.5) with the production roles: every table of the seeded tenant arrives with the
//! same row count and checksum, the audit chain arrives through the destination's audit role
//! and verifies with the same head, the destination's sequences pass every copied value, and a
//! tampered or missing row shows up in the checksum of its table.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise. Each test creates two
//! fresh databases and drops them at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::time::Duration;

use rustdrive_application::audit::{VerifyPolicy, verify_chain};
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::tenant_mover::{CopiedRows, TenantMover};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId, Timestamp};
use rustdrive_postgres::moves::PgTenantMover;
use rustdrive_postgres::{Database, PgAuditLog, PgUnitOfWork};

use moves_support::{
    KEY, TestDb, count, empty_tables, execute, kms, mover, seed, set_residency, shard, shard_db,
    tables_with_rows, tenant,
};

const NO_TIME: Duration = Duration::ZERO;
const RETENTION: Duration = Duration::from_hours(24);

/// Audited events of the moved tenant: two checkpoints (5, 10) and two unsigned entries.
const EVENTS: usize = 12;

struct Shards {
    s0: TestDb,
    s1: TestDb,
    mover: PgTenantMover,
}

/// `s0` holds the moved tenant 1 and a neighbour 2 (whose events push `s0`'s sequence ahead
/// of `s1`'s); `s1` holds tenant 3 already. Tenant 1 is fenced on `s0` and importing on `s1`.
async fn shards() -> Option<Shards> {
    let s0 = shard_db().await?;
    let s1 = shard_db().await?;
    seed(&s0, tenant(1), EVENTS).await;
    seed(&s0, tenant(2), 40).await;
    seed(&s1, tenant(3), 3).await;
    set_residency(&s0, tenant(1), "fenced", NO_TIME).await;
    set_residency(&s1, tenant(1), "importing", NO_TIME).await;
    let mover = mover(&[("s0", &s0), ("s1", &s1)], RETENTION).await;
    Some(Shards { s0, s1, mover })
}

/// Copies every table of tenant 1 from `s0` to `s1`, then advances `s1`'s sequences.
async fn copy_all(shards: &Shards) -> Vec<CopiedRows> {
    let (s0, s1) = (shard("s0"), shard("s1"));
    let mut copied = Vec::new();
    for table in shards.mover.tables() {
        copied.push(
            shards
                .mover
                .copy_table(&s0, &s1, tenant(1), &table)
                .await
                .unwrap_or_else(|e| panic!("{table}: {e:?}")),
        );
    }
    shards.mover.advance_sequences(&s0, &s1).await.unwrap();
    copied
}

/// The tables whose row count or checksum differs between the shards (the verification step).
async fn mismatches(mover: &PgTenantMover, tenant: TenantId) -> Vec<String> {
    let mut differing = Vec::new();
    for table in mover.tables() {
        let source = mover.checksum(&shard("s0"), tenant, &table).await.unwrap();
        let dest = mover.checksum(&shard("s1"), tenant, &table).await.unwrap();
        if source != dest {
            differing.push(table);
        }
    }
    differing
}

async fn max(db: &Database, sql: &str, tenant: TenantId) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_seeded_tenant_copies_completely_and_verifies() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (&shards.s0, &shards.s1);
    assert_eq!(
        empty_tables(s0, tenant(1)).await,
        Vec::<&str>::new(),
        "the seed covers every copied table"
    );

    let copied = copy_all(&shards).await;

    for (table, rows) in shards.mover.tables().iter().zip(&copied) {
        assert_eq!(
            i64::try_from(rows.0).unwrap(),
            count(s1, table, tenant(1)).await,
            "{table}"
        );
        assert_eq!(
            count(s1, table, tenant(1)).await,
            count(s0, table, tenant(1)).await
        );
    }
    assert_eq!(
        mismatches(&shards.mover, tenant(1)).await,
        Vec::<String>::new()
    );
    assert_eq!(
        tables_with_rows(s1, tenant(2)).await,
        Vec::<&str>::new(),
        "the neighbour stays"
    );
    let moved_in: i64 = max(
        s1,
        "SELECT count(*) FROM events WHERE tenant_id = $1 AND NOT moved_in",
        tenant(1),
    )
    .await;
    assert_eq!(moved_in, 0, "every copied event is marked moved_in");
    assert_eq!(
        count(s1, "audit_pending", tenant(1)).await,
        0,
        "nothing re-queued"
    );

    // The chain verifies on the destination, from entry 1, with the source's head.
    let (source_log, dest_log) = (PgAuditLog::new(s0), PgAuditLog::new(s1));
    let head = dest_log.head(tenant(1)).await.unwrap().unwrap();
    assert_eq!(
        Some(head.clone()),
        source_log.head(tenant(1)).await.unwrap()
    );
    assert_eq!(head.seq, i64::try_from(EVENTS).unwrap());
    let policy = VerifyPolicy {
        signing_keys: [KEY.to_owned()].into(),
        ..VerifyPolicy::default()
    };
    let report = verify_chain(
        &dest_log,
        &*kms(),
        &policy,
        tenant(1),
        1,
        Timestamp::now_utc(),
    )
    .await
    .unwrap();
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.checkpoints_checked, 2);
}

#[tokio::test]
async fn the_destination_numbers_past_every_copied_value() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (&shards.s0, &shards.s1);
    copy_all(&shards).await;
    set_residency(s1, tenant(1), "active", NO_TIME).await;
    let source_last: i64 = sqlx::query_scalar("SELECT pg_sequence_last_value('events_seq_seq')")
        .fetch_one(s0.pool())
        .await
        .unwrap();
    let copied_max = max(
        s1,
        "SELECT max(seq) FROM events WHERE tenant_id = $1",
        tenant(1),
    )
    .await;
    let ledger_max = max(
        s1,
        "SELECT max(id) FROM credit_ledger WHERE tenant_id = $1",
        tenant(1),
    )
    .await;

    let event = NewEvent::new(
        tenant(1),
        EventKind::AuthzDenied,
        Some(SubjectId::new("eve")),
    )
    .field("target", "after-the-move");
    let mut tx = PgUnitOfWork::new(s1).begin().await.unwrap();
    tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
    let next_seq = max(
        s1,
        "SELECT max(seq) FROM events WHERE tenant_id = $1",
        tenant(1),
    )
    .await;
    let next_id: i64 = sqlx::query_scalar(
        "INSERT INTO credit_ledger (tenant_id, kind, amount) VALUES ($1, 'grant', 5) RETURNING id",
    )
    .bind(tenant(1).as_uuid())
    .fetch_one(s1.pool())
    .await
    .unwrap();

    assert!(copied_max <= source_last);
    assert!(next_seq > source_last, "{next_seq} > {source_last}");
    assert!(next_seq > copied_max);
    assert!(next_id > ledger_max, "{next_id} > {ledger_max}");
}

#[tokio::test]
async fn a_tampered_row_and_a_missing_audit_entry_fail_their_tables() {
    let Some(shards) = shards().await else { return };
    let s1 = &shards.s1;
    copy_all(&shards).await;

    execute(
        s1,
        &format!(
            "UPDATE nodes SET name = 'b.txt' WHERE tenant_id = '{}' AND name = 'a.txt'",
            tenant(1).as_uuid()
        ),
    )
    .await;
    assert_eq!(mismatches(&shards.mover, tenant(1)).await, ["nodes"]);
    execute(
        s1,
        &format!(
            "UPDATE nodes SET name = 'a.txt' WHERE tenant_id = '{}' AND name = 'b.txt'",
            tenant(1).as_uuid()
        ),
    )
    .await;
    assert_eq!(
        mismatches(&shards.mover, tenant(1)).await,
        Vec::<String>::new()
    );

    // The newest entry (after the last checkpoint) disappears from the destination: only a
    // session of the schema owner, on a tenant still importing, gets past the trigger.
    let mut conn = s1.pool().acquire().await.unwrap();
    sqlx::query("SELECT set_config('rustdrive.audit_purge', $1, false)")
        .bind(tenant(1).as_uuid().to_string())
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("DELETE FROM audit_log WHERE tenant_id = $1 AND seq = $2")
        .bind(tenant(1).as_uuid())
        .bind(i64::try_from(EVENTS).unwrap())
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(mismatches(&shards.mover, tenant(1)).await, ["audit_log"]);
}

#[tokio::test]
async fn a_repeated_copy_replaces_and_a_broken_link_is_refused() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (&shards.s0, &shards.s1);
    copy_all(&shards).await;
    // Resuming from the first table starts clean: nothing is duplicated.
    copy_all(&shards).await;
    assert_eq!(
        mismatches(&shards.mover, tenant(1)).await,
        Vec::<String>::new()
    );

    // An entry whose link was rewritten on the source never enters the destination's chain.
    execute(
        s0,
        "ALTER TABLE audit_log DISABLE TRIGGER audit_log_immutable",
    )
    .await;
    execute(
        s0,
        &format!(
            "UPDATE audit_log SET prev_hash = '\\x00' WHERE tenant_id = '{}' AND seq = 3",
            tenant(1).as_uuid()
        ),
    )
    .await;
    execute(
        s0,
        "ALTER TABLE audit_log ENABLE TRIGGER audit_log_immutable",
    )
    .await;
    let refused = shards
        .mover
        .copy_table(&shard("s0"), &shard("s1"), tenant(1), "audit_log")
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::Internal);
    assert_eq!(
        count(s1, "audit_log", tenant(1)).await,
        0,
        "the copy rolled back"
    );
}

#[tokio::test]
async fn a_copy_needs_a_fenced_source_an_importing_destination_and_equal_schemas() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (&shards.s0, &shards.s1);
    let mover = &shards.mover;
    let copy = |table: &'static str| async move {
        mover
            .copy_table(&shard("s0"), &shard("s1"), tenant(1), table)
            .await
    };

    set_residency(s1, tenant(1), "active", NO_TIME).await;
    assert_eq!(
        copy("tenants").await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    set_residency(s1, tenant(1), "importing", NO_TIME).await;
    set_residency(s0, tenant(1), "active", NO_TIME).await;
    assert_eq!(
        copy("tenants").await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    set_residency(s0, tenant(1), "fenced", NO_TIME).await;

    execute(s1, "ALTER TABLE labels ADD COLUMN extra integer").await;
    copy("tenants").await.unwrap();
    assert_eq!(
        copy("labels").await.unwrap_err().code(),
        ErrorCode::Conflict
    );

    for table in ["audit_pending", "tenant_residency", "relationship_outbox"] {
        assert_eq!(
            copy(table).await.unwrap_err().code(),
            ErrorCode::InvalidRequest
        );
    }
    let unknown = shards
        .mover
        .copy_table(&shard("s0"), &shard("s9"), tenant(1), "tenants")
        .await;
    assert_eq!(unknown.unwrap_err().code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn an_aborted_copy_is_purged_from_the_destination() {
    let Some(shards) = shards().await else { return };
    let s1 = &shards.s1;
    copy_all(&shards).await;
    let resident = tables_with_rows(s1, tenant(3)).await;

    // The move aborts: the destination is still importing, so its partial copy may go at once.
    loop {
        let progress = shards
            .mover
            .purge_departed(&shard("s1"), tenant(1), 25)
            .await
            .unwrap();
        if progress.done {
            break;
        }
    }

    assert_eq!(tables_with_rows(s1, tenant(1)).await, Vec::<&str>::new());
    assert_eq!(
        tables_with_rows(s1, tenant(3)).await,
        resident,
        "the resident tenant stays whole"
    );
}
