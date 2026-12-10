//! What a running move's replication looks like (decisions L7, L10, L18) and its final
//! position (L8): the subscription's table states and error counts on the destination, the
//! slots' lag and retained WAL on the source, the marker committed on the source and the
//! destination's replication origin progress.

use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_replicator::{
    Lsn, ReplicatedMove, ReplicationProgress, SyncState, TableSync,
};
use sqlx::postgres::types::Oid;
use sqlx::{Connection, PgConnection};

use super::{PgTenantReplicator, step_err};

/// The prefix of `pg_logical_emit_message` markers (L8).
const MARKER_PREFIX: &str = "rustdrive.move";

/// The subscription as the destination reports it.
#[derive(sqlx::FromRow)]
struct Destination {
    oid: Oid,
    enabled: bool,
    apply_errors: i64,
    sync_errors: i64,
    /// The sum of the `confl_*` counters (PostgreSQL 18 and later), `None` before.
    conflicts: Option<i64>,
}

/// The move's slots as the source reports them.
#[derive(sqlx::FromRow)]
struct Source {
    main_slot: bool,
    lag_bytes: i64,
    retained_bytes: i64,
    lost: bool,
    /// `max_slot_wal_keep_size` in megabytes, `-1` when unbounded.
    keep_mb: i64,
    lag_seconds: Option<f64>,
}

/// The progress of `m`'s replication. 409 `conflict` when the destination holds no
/// subscription of the move.
pub async fn read(
    r: &PgTenantReplicator,
    m: &ReplicatedMove,
) -> Result<ReplicationProgress, AppError> {
    let name = m.name();
    let mut destination = r.conn(&m.to).await?;
    let sub = subscription(&mut destination, &name).await?;
    let tables = tables(&mut destination, sub.oid).await?;
    let source = slots(&mut *r.conn(&m.from).await?, &name, sub.oid.0).await?;
    let keep = u64::try_from(source.keep_mb).ok().map(|mb| mb << 20);
    Ok(ReplicationProgress {
        tables,
        enabled: sub.enabled,
        lag_bytes: u64::try_from(source.lag_bytes).unwrap_or(0),
        lag: source
            .lag_seconds
            .and_then(|s| Duration::try_from_secs_f64(s).ok()),
        retained_wal_bytes: u64::try_from(source.retained_bytes).unwrap_or(0),
        max_retained_wal_bytes: keep,
        // A move whose main slot is gone can no longer catch up: as good as invalidated.
        slot_lost: source.lost || !source.main_slot,
        apply_errors: u64::try_from(sub.apply_errors).unwrap_or(0),
        sync_errors: u64::try_from(sub.sync_errors).unwrap_or(0),
        conflicts: sub.conflicts.map(|n| u64::try_from(n).unwrap_or(0)),
    })
}

async fn subscription(conn: &mut PgConnection, name: &str) -> Result<Destination, AppError> {
    let found: Option<Destination> = sqlx::query_as(
        "SELECT s.oid, s.subenabled AS enabled,
                coalesce(st.apply_error_count, 0) AS apply_errors,
                coalesce(st.sync_error_count, 0) AS sync_errors,
                (SELECT sum(value::bigint)::bigint FROM jsonb_each_text(to_jsonb(st))
                 WHERE key LIKE 'confl\\_%') AS conflicts
         FROM pg_subscription s
         LEFT JOIN pg_stat_subscription_stats st ON st.subid = s.oid
         WHERE s.subname = $1
           AND s.subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(name)
    .fetch_optional(conn)
    .await
    .map_err(|e| step_err("read the subscription", e))?;
    found.ok_or_else(|| AppError::conflict(format!("subscription {name} does not exist")))
}

async fn tables(conn: &mut PgConnection, oid: Oid) -> Result<Vec<TableSync>, AppError> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, sr.srsubstate::text
         FROM pg_subscription_rel sr JOIN pg_class c ON c.oid = sr.srrelid
         WHERE sr.srsubid = $1 ORDER BY 1",
    )
    .bind(oid)
    .fetch_all(conn)
    .await
    .map_err(|e| step_err("read the sync states", e))?;
    rows.into_iter()
        .map(|(table, code)| {
            let state = code
                .chars()
                .next()
                .and_then(SyncState::from_code)
                .ok_or_else(|| AppError::internal(format!("unknown sync state {code}")))?;
            Ok(TableSync { table, state })
        })
        .collect()
}

/// The `LIKE` pattern of the table-sync slots of subscription `oid`.
pub fn sync_slots(oid: u32) -> String {
    format!("pg\\_{oid}\\_sync\\_%")
}

async fn slots(conn: &mut PgConnection, name: &str, oid: u32) -> Result<Source, AppError> {
    sqlx::query_as(
        "WITH slots AS (
             SELECT * FROM pg_replication_slots
             WHERE database = current_database() AND (slot_name = $1 OR slot_name LIKE $2))
         SELECT
             EXISTS (SELECT 1 FROM slots WHERE slot_name = $1) AS main_slot,
             coalesce((SELECT greatest(pg_current_wal_lsn() - confirmed_flush_lsn, 0)::bigint
                       FROM slots WHERE slot_name = $1), 0) AS lag_bytes,
             coalesce((SELECT greatest(pg_current_wal_lsn() - min(restart_lsn), 0)::bigint
                       FROM slots), 0) AS retained_bytes,
             coalesce((SELECT bool_or(wal_status = 'lost') FROM slots), false) AS lost,
             (SELECT setting::bigint FROM pg_settings
              WHERE name = 'max_slot_wal_keep_size') AS keep_mb,
             (SELECT extract(epoch FROM flush_lag)::float8 FROM pg_stat_replication
              WHERE application_name = $1 LIMIT 1) AS lag_seconds",
    )
    .bind(name)
    .bind(sync_slots(oid))
    .fetch_one(conn)
    .await
    .map_err(|e| step_err("read the slots", e))
}

/// Commits marker `seq` of `m` on the source: its `move_markers` row (a published change, so
/// the transaction reaches the subscription) and a logical message (L8); returns the
/// message's position. A repeated `seq` touches the row again, so a retried call still
/// commits a published change.
pub async fn emit_marker(
    conn: &mut PgConnection,
    m: &ReplicatedMove,
    seq: u32,
) -> Result<Lsn, AppError> {
    let seq = i32::try_from(seq)
        .ok()
        .filter(|s| *s >= 1)
        .ok_or_else(|| AppError::invalid("a marker's seq is between 1 and 2^31 - 1"))?;
    let err = |e| step_err("emit the marker", e);
    let mut tx = conn.begin().await.map_err(err)?;
    sqlx::query(
        "INSERT INTO move_markers (move_id, tenant_id, seq) VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id, move_id, seq) DO UPDATE SET created_at = now()",
    )
    .bind(m.id.0)
    .bind(m.tenant.as_uuid())
    .bind(seq)
    .execute(&mut *tx)
    .await
    .map_err(err)?;
    let lsn: String = sqlx::query_scalar("SELECT pg_logical_emit_message(true, $1, $2)::text")
        .bind(MARKER_PREFIX)
        .bind(m.id.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(err)?;
    tx.commit().await.map_err(err)?;
    Lsn::parse(&lsn).ok_or_else(|| AppError::internal(format!("unreadable position {lsn}")))
}

/// The source position the destination applied and flushed for subscription `name` (its
/// replication origin `pg_<oid>`); `None` before the first applied commit. 409 `conflict`
/// when the subscription does not exist.
pub async fn origin_progress(conn: &mut PgConnection, name: &str) -> Result<Option<Lsn>, AppError> {
    let row: Option<Option<String>> = sqlx::query_scalar(
        "SELECT pg_replication_origin_progress('pg_' || oid, true)::text FROM pg_subscription
         WHERE subname = $1
           AND subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(name)
    .fetch_optional(conn)
    .await
    .map_err(|e| step_err("read the replication origin", e))?;
    let applied =
        row.ok_or_else(|| AppError::conflict(format!("subscription {name} does not exist")))?;
    applied
        .map(|text| {
            Lsn::parse(&text)
                .ok_or_else(|| AppError::internal(format!("unreadable position {text}")))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_slots_match_only_their_subscription() {
        assert_eq!(sync_slots(16384), "pg\\_16384\\_sync\\_%");
    }
}
