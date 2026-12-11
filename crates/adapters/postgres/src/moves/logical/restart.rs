//! Enabling a move's subscription again: after an unfence (L16), or to restart a table sync
//! that a worker error stopped (L10).
//!
//! `disable_on_error` disables the subscription when a table-sync worker fails. A common
//! failure after the subscriber crashed mid-sync: the worker's table is back in `init` (the
//! subscription commits asynchronously, so the crash can lose the `data` state) while its
//! table-sync slot (`pg_<suboid>_sync_<relid>_<sysid>`) already exists on the source, and the
//! new worker fails to create it ("already exists"). A worker that finds its table in `data`
//! drops the slot itself, one in `init` does not. So before enabling, the table-sync slots
//! of the tables still in `init` or `data` that no walsender uses are dropped on the source:
//! their copy starts over with a new slot and snapshot either way. Slots of tables past the
//! copy (`finished_copy`) are kept: their worker resumes from them.

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_replicator::ReplicatedMove;
use sqlx::PgConnection;
use sqlx::postgres::types::Oid;

use super::subscription::set_enabled;
use super::teardown::is_race;
use super::{PgTenantReplicator, step_err};

/// Drops the stale table-sync slots of a disabled subscription's unfinished tables, then
/// enables it. 409 `conflict` when the destination holds no subscription of the move.
pub async fn enable(r: &PgTenantReplicator, m: &ReplicatedMove) -> Result<(), AppError> {
    let name = m.name();
    let mut destination = r.conn(&m.to).await?;
    let patterns = stale_sync_slots(&mut destination, &name).await?;
    if !patterns.is_empty() {
        drop_idle(&mut *r.conn(&m.from).await?, &patterns).await?;
    }
    set_enabled(&mut destination, &name, true).await
}

/// The `LIKE` patterns of the table-sync slots of `name`'s tables in `init` or `data`, while
/// the subscription is disabled (none while it is enabled: its workers use them).
async fn stale_sync_slots(conn: &mut PgConnection, name: &str) -> Result<Vec<String>, AppError> {
    let tables: Vec<(Oid, Oid)> = sqlx::query_as(
        "SELECT s.oid, sr.srrelid
         FROM pg_subscription s JOIN pg_subscription_rel sr ON sr.srsubid = s.oid
         WHERE s.subname = $1 AND NOT s.subenabled AND sr.srsubstate IN ('i', 'd')
           AND s.subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(name)
    .fetch_all(conn)
    .await
    .map_err(|e| step_err("read the unfinished tables", e))?;
    Ok(tables
        .into_iter()
        .map(|(sub, rel)| sync_slot(sub.0, rel.0))
        .collect())
}

/// The `LIKE` pattern of subscription `sub`'s table-sync slot for relation `rel` (the
/// subscriber's system identifier ends the name).
fn sync_slot(sub: u32, rel: u32) -> String {
    format!("pg\\_{sub}\\_sync\\_{rel}\\_%")
}

/// Drops the source's slots matching `patterns` that no walsender holds. A slot still held
/// (a stopped worker's walsender has not exited yet), or taken or dropped meanwhile, is left:
/// a worker that finds its table in `data` drops it, and one that fails on it stops the sync
/// again, which `syncing` restarts.
async fn drop_idle(conn: &mut PgConnection, patterns: &[String]) -> Result<(), AppError> {
    let dropped = sqlx::query(
        "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots
         WHERE database = current_database() AND NOT active AND slot_name LIKE ANY($1)",
    )
    .bind(patterns)
    .execute(conn)
    .await;
    match dropped {
        Err(err) if !is_race(&err) => Err(step_err("drop the stale table-sync slots", err)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tables_sync_slot_is_named_after_the_subscription_and_the_relation() {
        assert_eq!(sync_slot(16408, 16400), "pg\\_16408\\_sync\\_16400\\_%");
    }
}
