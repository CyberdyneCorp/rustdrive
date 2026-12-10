//! The sweep's tenant copies to the other shard (phase 8, task 6.4; decisions T9, T16, T17).
//!
//! Tenant A of the two-shard stack is seeded as the sweep seeds it: through the API by its
//! users, with a dead job, every kind of row (`every_kind.sql`) and its audit chain. With A
//! fenced on `s0` and importing on `s1`, as a move leaves it before copying, the production
//! mover (`PgTenantMover`, through each shard's API and audit writer roles) copies every table
//! of the manifest: each arrives with the source's row count and checksum, the audit chain
//! with the same head, and after the sequences are advanced A's next event on `s1` is numbered
//! past every copied one.

use std::collections::BTreeMap;
use std::time::Duration;

use rustdrive_application::UnitOfWork;
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::tenant_mover::TenantMover;
use rustdrive_domain::shard::ShardId;
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId};
use rustdrive_postgres::moves::{MoverShard, PgTenantMover, manifest};
use rustdrive_postgres::{Database, PgAuditLog, PgUnitOfWork};
use sqlx::Executor;
use sqlx::postgres::PgPoolOptions;

use crate::sharded::ShardedStack;
use crate::tenant_a::TenantA;
use crate::{ADMIN_A, ALICE_A, client, skip};

/// How long the source keeps a departed tenant: unused here, the copy never departs.
const RETENTION: Duration = Duration::from_hours(24);

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

/// A pool on `url` whose sessions act as `role` (a group role of migration 0100), as the
/// production login users do.
async fn pool_as(url: &str, role: &'static str) -> sqlx::PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                conn.execute(sqlx::AssertSqlSafe(format!("SET ROLE {role}")))
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap()
}

/// The mover over both shards of `stack`.
async fn mover(stack: &ShardedStack) -> PgTenantMover {
    let mut shards = BTreeMap::new();
    for (id, (_, url)) in ["s0", "s1"].into_iter().zip(stack.shards()) {
        let roles = MoverShard {
            api: pool_as(url, "rustdrive_api").await,
            audit: pool_as(url, "rustdrive_audit_writer").await,
        };
        shards.insert(shard(id), roles);
    }
    PgTenantMover::new(shards, RETENTION)
}

/// Runs `sql` with `$1` bound to `tenant` and returns the number it answers.
async fn number(db: &Database, sql: &str, tenant: TenantId) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// `tenant`'s rows in `table`.
async fn rows(db: &Database, table: &str, tenant: TenantId) -> i64 {
    let key = manifest::entry_of(table).map_or("tenant_id", |e| e.key());
    number(
        db,
        &format!("SELECT count(*) FROM {table} WHERE {key} = $1"),
        tenant,
    )
    .await
}

/// Sets `tenant`'s residency on `db` as the schema owner (a move's transitions, done here by
/// hand).
async fn residency(db: &Database, tenant: TenantId, state: &str) {
    sqlx::query(
        "INSERT INTO tenant_residency (tenant_id, state) VALUES ($1, $2)
         ON CONFLICT (tenant_id) DO UPDATE SET state = $2",
    )
    .bind(tenant.as_uuid())
    .bind(state)
    .execute(db.pool())
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sweeps_tenant_copies_completely_and_its_next_event_follows_every_copied_one() {
    let Some(stack) = ShardedStack::new().await else {
        return skip("the copy of the sweep's tenant");
    };
    TenantA::seed(&stack, &client(&stack, ALICE_A), &client(&stack, ADMIN_A)).await;
    let a = stack.tenant();
    let [(source, _), (destination, _)] = stack.shards();
    let copied_tables = manifest::MANIFEST.iter().filter(|e| e.copied());
    let mut empty = Vec::new();
    for entry in copied_tables {
        if rows(source, entry.table, a).await == 0 {
            empty.push(entry.table);
        }
    }
    assert_eq!(empty, Vec::<&str>::new(), "A has every kind of row");

    residency(source, a, "fenced").await;
    residency(destination, a, "importing").await;
    let mover = mover(&stack).await;
    let (s0, s1) = (shard("s0"), shard("s1"));
    for table in mover.tables() {
        let copied = mover.copy_table(&s0, &s1, a, &table).await;
        let copied = copied.unwrap_or_else(|e| panic!("{table}: {e:?}"));
        let arrived = rows(destination, &table, a).await;
        assert_eq!(i64::try_from(copied.0).unwrap(), arrived, "{table}");
        assert_eq!(arrived, rows(source, &table, a).await, "{table}");
        let (from, to) = (
            mover.checksum(&s0, a, &table).await.unwrap(),
            mover.checksum(&s1, a, &table).await.unwrap(),
        );
        assert_eq!(from, to, "{table}: checksums differ");
    }
    mover.advance_sequences(&s0, &s1).await.unwrap();
    let (source_log, destination_log) = (PgAuditLog::new(source), PgAuditLog::new(destination));
    let head = destination_log.head(a).await.unwrap();
    assert!(head.is_some(), "A's chain arrived");
    assert_eq!(head, source_log.head(a).await.unwrap(), "same head");

    let max_seq = "SELECT coalesce(max(seq), 0) FROM events WHERE tenant_id = $1";
    let copied_max = number(destination, max_seq, a).await;
    assert_eq!(copied_max, number(source, max_seq, a).await);
    residency(destination, a, "active").await;
    let event = NewEvent::new(a, EventKind::AuthzDenied, Some(SubjectId::new("eve")))
        .field("target", "after-the-copy");
    let mut tx = PgUnitOfWork::new(destination).begin().await.unwrap();
    tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
    let next = number(destination, max_seq, a).await;
    assert!(next > copied_max, "{next} > {copied_max}");
}
