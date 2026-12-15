//! Copying a tenant between two shard databases (phase 8, decisions T9, T16 and T17, tasks
//! 6.4 and 6.5) with the production roles: every table of the seeded tenant arrives with the
//! same row count and checksum, the audit chain arrives through the destination's audit role
//! and verifies with the same head, the destination's sequences pass every copied value, and a
//! tampered or missing row shows up in the checksum of its table. A copy re-checks residency
//! inside its own transactions, and `FakeTenantMover` keeps the same contract as
//! `PgTenantMover` (`the_fake_and_postgres_movers_agree`).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise. Each test creates two
//! fresh databases and drops them at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::audit::{VerifyPolicy, verify_chain};
use rustdrive_application::fakes::tenant_mover::FakeTenantMover;
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::tenant_mover::{CopiedRows, TenantMover};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::shard::{Residency, ShardId};
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId, Timestamp};
use rustdrive_postgres::moves::{PgTenantMover, manifest};
use rustdrive_postgres::{Database, PgAuditLog, PgUnitOfWork};
use sqlx::Executor;

use moves_support::{
    KEY, TestDb, api_conn, count, empty_tables, execute, kms, mover, seed, set_residency, shard,
    shard_db, sqlstate, tables_with_rows, tenant,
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

/// The tenant's outbox entries on `db`: `(state, payload)` in `id` (commit) order, and ids.
async fn outbox(db: &Database, tenant: TenantId) -> (Vec<(String, String)>, Vec<i64>) {
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT id, state, payload::text FROM relationship_outbox
         WHERE tenant_id = $1 ORDER BY id",
    )
    .bind(tenant.as_uuid())
    .fetch_all(db.pool())
    .await
    .unwrap();
    let ids = rows.iter().map(|r| r.0).collect();
    (rows.into_iter().map(|(_, s, p)| (s, p)).collect(), ids)
}

/// Without a graph nothing delivers the outbox, so its pending entries move with the tenant:
/// in commit order, numbered by the destination's own identity (its other tenants' entries
/// already use the source's numbers there), and still pending.
#[tokio::test]
async fn the_outbox_backlog_moves_in_commit_order_with_new_ids() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (&shards.s0, &shards.s1);
    let (source, source_ids) = outbox(s0, tenant(1)).await;
    let (_, neighbour_ids) = outbox(s1, tenant(3)).await;
    assert_eq!(
        source.iter().filter(|(s, _)| s == "pending").count(),
        2,
        "the seed's backlog"
    );

    copy_all(&shards).await;

    let (copied, ids) = outbox(s1, tenant(1)).await;
    assert_eq!(copied, source, "same entries, same order");
    assert!(
        ids.iter().all(|id| !neighbour_ids.contains(id)),
        "{ids:?} drawn past {neighbour_ids:?}"
    );
    assert_ne!(ids, source_ids, "the destination numbered them");
    assert_eq!(
        outbox(s1, tenant(3)).await.1,
        neighbour_ids,
        "the resident's stay"
    );
    assert_eq!(
        mismatches(&shards.mover, tenant(1)).await,
        Vec::<String>::new()
    );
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

/// The checksums cover the usage counters, caps, plan cache and snapshots (quotas task 7.1):
/// one byte changed in any of them on the destination fails its table, and no other.
#[tokio::test]
async fn a_changed_usage_figure_fails_its_table() {
    let Some(shards) = shards().await else { return };
    copy_all(&shards).await;
    for (table, column) in [
        ("tenant_usage", "logical_bytes"),
        ("user_usage", "cap_bytes"),
        ("tenant_quotas", "plan_limit_bytes"),
        ("usage_snapshots", "peak_bytes"),
    ] {
        let add = |n: i64| {
            let id = tenant(1).as_uuid();
            format!("UPDATE {table} SET {column} = {column} + {n} WHERE tenant_id = '{id}'")
        };
        execute(&shards.s1, &add(1)).await;
        assert_eq!(mismatches(&shards.mover, tenant(1)).await, [table]);
        execute(&shards.s1, &add(-1)).await;
    }
    assert_eq!(
        mismatches(&shards.mover, tenant(1)).await,
        Vec::<String>::new()
    );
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

/// An online move cancels a copy under the fence when the fence budget runs out (phase 9,
/// L16): a copy cancelled at any point leaves no connection inside a `COPY` or a transaction
/// for the next copy to trip over, and nothing of the cancelled copy is committed half-way.
#[tokio::test]
async fn a_copy_cancelled_at_any_point_leaves_the_next_copy_working() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (shard("s0"), shard("s1"));
    for step in 0..40_u64 {
        let budget = Duration::from_micros(step * 250);
        let cancelled = tokio::time::timeout(budget, async {
            for table in shards.mover.tables() {
                shards
                    .mover
                    .copy_table(&s0, &s1, tenant(1), &table)
                    .await
                    .unwrap();
            }
        });
        let _ = cancelled.await;
        copy_all(&shards).await;
    }
    assert_eq!(
        mismatches(&shards.mover, tenant(1)).await,
        Vec::<String>::new()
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

    set_residency(s1, tenant(1), "departed", NO_TIME).await;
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

    for table in ["audit_pending", "tenant_residency", "blob_orphan_sightings"] {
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

    // The move aborts (`discard_import`): the destination never served the tenant, so its
    // partial copy may go at once.
    let mut api = api_conn(s1).await;
    let discard = format!(
        "UPDATE tenant_residency SET state = 'departed' WHERE tenant_id = '{}'",
        tenant(1).as_uuid()
    );
    assert_eq!(sqlstate(&mut api, &discard).await, None);
    drop(api);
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

#[tokio::test]
async fn an_abort_during_a_copy_wins_over_the_copy() {
    let Some(shards) = shards().await else { return };
    let s1 = &shards.s1;
    let uuid = tenant(1).as_uuid();

    // Another node aborts the move: its transaction flips the destination while the copy runs.
    let mut abort = api_conn(s1).await;
    abort.execute("BEGIN").await.unwrap();
    let discard =
        format!("UPDATE tenant_residency SET state = 'departed' WHERE tenant_id = '{uuid}'");
    abort.execute(sqlx::AssertSqlSafe(discard)).await.unwrap();
    let (from, to) = (shard("s0"), shard("s1"));
    let copy = shards.mover.copy_table(&from, &to, tenant(1), "tenants");
    let commit = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        abort.execute("COMMIT").await.unwrap();
    };
    let (copied, ()) = tokio::join!(copy, commit);

    assert_eq!(copied.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(
        count(s1, "tenants", tenant(1)).await,
        0,
        "nothing was copied"
    );
    let state: String =
        sqlx::query_scalar("SELECT state FROM tenant_residency WHERE tenant_id = $1")
            .bind(uuid)
            .fetch_one(s1.pool())
            .await
            .unwrap();
    assert_eq!(state, "departed", "the tenant never became active there");
}

#[tokio::test]
async fn a_tenant_cannot_move_back_within_the_retention() {
    let Some(shards) = shards().await else { return };
    let (s0, s1) = (&shards.s0, &shards.s1);
    copy_all(&shards).await;
    // Tenant 1 lived on `s1` and is leaving it again, for `s0`, which it left a moment ago.
    set_residency(s1, tenant(1), "fenced", NO_TIME).await;
    let mut api = api_conn(s0).await;
    for state in ["departed", "importing"] {
        let sql = format!(
            "UPDATE tenant_residency SET state = '{state}' WHERE tenant_id = '{}'",
            tenant(1).as_uuid()
        );
        assert_eq!(sqlstate(&mut api, &sql).await, None, "{state}");
    }

    // A move asks first, before it fences anything; a shard without the tenant may receive it.
    let mover = &shards.mover;
    assert!(!mover.may_receive(&shard("s0"), tenant(1)).await.unwrap());
    assert!(mover.may_receive(&shard("s1"), tenant(2)).await.unwrap());
    // Copying it back would delete the chain `s0` must keep for the retention.
    let back = shards
        .mover
        .copy_table(&shard("s1"), &shard("s0"), tenant(1), "tenants")
        .await
        .unwrap_err();
    assert_eq!(back.code(), ErrorCode::Conflict);
    assert!(back.detail().contains("retention"), "{back:?}");
    assert_eq!(
        count(s0, "audit_log", tenant(1)).await,
        i64::try_from(EVENTS).unwrap()
    );
    assert_eq!(
        count(s0, "nodes", tenant(1)).await,
        3,
        "the clear rolled back"
    );
}

/// A mover with the residency it acts on, so one scenario runs against both movers.
#[async_trait]
trait World: Sync {
    fn mover(&self) -> &dyn TenantMover;
    /// Moves the residency as a move does (through the API role on Postgres).
    async fn set(&self, shard: &str, state: Residency);
    /// Lets `by` pass since the tenant left `shard`.
    async fn age(&self, shard: &str, by: Duration);
}

struct PgWorld(Shards);

impl PgWorld {
    fn db(&self, id: &str) -> &TestDb {
        if id == "s0" { &self.0.s0 } else { &self.0.s1 }
    }
}

#[async_trait]
impl World for PgWorld {
    fn mover(&self) -> &dyn TenantMover {
        &self.0.mover
    }

    async fn set(&self, shard: &str, state: Residency) {
        // An update, or the insert a move's import starts with when the shard has no row.
        let sql = format!(
            "WITH changed AS (
                 UPDATE tenant_residency SET state = '{state}' WHERE tenant_id = '{t}'
                 RETURNING 1)
             INSERT INTO tenant_residency (tenant_id, state)
             SELECT '{t}', '{state}' WHERE NOT EXISTS (SELECT 1 FROM changed)",
            t = tenant(1).as_uuid()
        );
        let mut api = api_conn(self.db(shard)).await;
        assert_eq!(sqlstate(&mut api, &sql).await, None, "{shard} {state}");
    }

    async fn age(&self, shard: &str, by: Duration) {
        let sql = format!(
            "UPDATE tenant_residency SET departed_at = departed_at - make_interval(secs => {})
             WHERE tenant_id = '{}'",
            by.as_secs(),
            tenant(1).as_uuid()
        );
        execute(self.db(shard), &sql).await;
    }
}

struct FakeWorld(FakeTenantMover);

#[async_trait]
impl World for FakeWorld {
    fn mover(&self) -> &dyn TenantMover {
        &self.0
    }

    async fn set(&self, id: &str, state: Residency) {
        self.0.set_residency(&shard(id), tenant(1), state);
    }

    async fn age(&self, _: &str, by: Duration) {
        self.0.pass_time(by);
    }
}

/// The fake over the manifest's tables and groups, tenant 1 seeded on `s0` and `active` there.
fn fake_world() -> FakeWorld {
    let tables = manifest::copied_tables();
    let names: Vec<&str> = tables.iter().map(String::as_str).collect();
    let mut fake = FakeTenantMover::new(&names)
        .with_retention(RETENTION)
        .strict();
    for leader in manifest::MANIFEST.iter().filter(|e| !e.with.is_empty()) {
        fake = fake.grouped(leader.table, leader.with);
    }
    for table in &names {
        fake.seed(&shard("s0"), tenant(1), table, &["a", "b"]);
    }
    fake.set_residency(&shard("s0"), tenant(1), Residency::Active);
    FakeWorld(fake)
}

async fn purge_all(mover: &dyn TenantMover, shard: &ShardId) {
    while !mover
        .purge_departed(shard, tenant(1), 50)
        .await
        .unwrap()
        .done
    {}
}

/// Whether `shard` may receive tenant 1 is `want`.
async fn expect_receive(mover: &dyn TenantMover, shard: &ShardId, want: bool, why: &str) {
    let got = mover.may_receive(shard, tenant(1)).await.unwrap();
    assert_eq!(got, want, "{shard}: {why}");
}

/// The contract both movers keep.
async fn contract(world: &dyn World) {
    copy_contract(world).await;
    abort_contract(world).await;
    source_contract(world).await;
}

/// A copy needs `fenced` -> `importing`; a group member reports its rows.
async fn copy_contract(world: &dyn World) {
    let (s0, s1, t) = (shard("s0"), shard("s1"), tenant(1));
    let mover = world.mover();
    let refused = mover.copy_table(&s0, &s1, t, "tenants").await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::Conflict, "active");

    world.set("s0", Residency::Fenced).await;
    world.set("s1", Residency::Importing).await;
    // The tables up to the drives' group, in order (their parents come first).
    let mut copied = Vec::new();
    for table in mover.tables() {
        copied.push(mover.copy_table(&s0, &s1, t, &table).await.unwrap());
        if table == "nodes" {
            break;
        }
    }
    let source = mover.checksum(&s0, t, "nodes").await.unwrap();
    assert_eq!(
        copied.last(),
        Some(&CopiedRows(source.rows)),
        "a member reports its rows"
    );
    assert_eq!(mover.checksum(&s1, t, "nodes").await.unwrap(), source);
}

/// The move aborts: the destination never served the tenant, so it is purged at once.
async fn abort_contract(world: &dyn World) {
    let (s0, s1, t) = (shard("s0"), shard("s1"), tenant(1));
    let mover = world.mover();
    let fenced = mover.purge_departed(&s0, t, 10).await;
    assert_eq!(fenced.unwrap_err().code(), ErrorCode::Conflict);
    world.set("s1", Residency::Departed).await;
    expect_receive(mover, &s1, true, "never served there").await;
    assert_eq!(mover.departed(&s1).await.unwrap(), [t]);
    purge_all(mover, &s1).await;
    assert_eq!(mover.checksum(&s1, t, "tenants").await.unwrap().rows, 0);
}

/// A finished move: the source keeps the tenant for the retention.
async fn source_contract(world: &dyn World) {
    let (s0, t) = (shard("s0"), tenant(1));
    let mover = world.mover();
    expect_receive(mover, &s0, false, "fenced there").await;
    world.set("s0", Residency::Departed).await;
    let early = mover.purge_departed(&s0, t, 10).await;
    assert_eq!(early.unwrap_err().code(), ErrorCode::Conflict);
    assert_eq!(mover.departed(&s0).await.unwrap(), Vec::<TenantId>::new());
    expect_receive(mover, &s0, false, "left a moment ago").await;
    world.age("s0", RETENTION).await;
    assert_eq!(mover.departed(&s0).await.unwrap(), [t]);
    expect_receive(mover, &s0, true, "left a retention ago").await;
    purge_all(mover, &s0).await;
    assert_eq!(mover.checksum(&s0, t, "tenants").await.unwrap().rows, 0);
}

#[tokio::test]
async fn the_fake_and_postgres_movers_agree() {
    contract(&fake_world()).await;
    let Some(s0) = shard_db().await else { return };
    let s1 = shard_db().await.unwrap();
    seed(&s0, tenant(1), 3).await;
    let mover = mover(&[("s0", &s0), ("s1", &s1)], RETENTION).await;
    contract(&PgWorld(Shards { s0, s1, mover })).await;
}
