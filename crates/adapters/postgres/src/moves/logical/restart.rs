//! Enabling a move's subscription again: after an unfence (L16), or to restart a table sync
//! that a worker error stopped (L10).
//!
//! `disable_on_error` disables the subscription when a table-sync worker fails. A common
//! failure after the subscriber crashed mid-sync: the worker's table is back in `init` while
//! its table-sync slot (`pg_<suboid>_sync_<relid>_<sysid>`) already exists on the source, and
//! the new worker fails to create it ("already exists"). A worker that finds its table in
//! `data` drops the slot itself, one in `init` does not. Another: the stopped worker's
//! walsender still holds its slot (a subscriber lost without a TCP reset keeps it until
//! `wal_sender_timeout`), and the next worker fails on the active slot.
//!
//! So before enabling, while the subscription is disabled (no worker of it runs), the
//! walsenders still holding the table-sync slots of its unfinished tables are terminated, and
//! the slots of the tables in `init` or `data` are dropped: their copy starts over with a new
//! slot and snapshot either way. Slots of tables past the copy (`finished`) are kept: their
//! worker resumes from them. Slots are named exactly, the subscriber's system identifier
//! included, so another move's slots with the same subscription and relation OIDs (another
//! destination built from the same migrations) are never touched.

use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_replicator::ReplicatedMove;
use sqlx::PgConnection;
use sqlx::postgres::types::Oid;

use super::progress::{sync_slot_name, system_identifier};
use super::subscription::set_enabled;
use super::teardown::is_race;
use super::{PgTenantReplicator, step_err};

/// Checks for the terminated walsenders to release their slots.
const RELEASE_ATTEMPTS: u32 = 10;

/// The pause between those checks.
const RELEASE_RETRY: Duration = Duration::from_millis(300);

/// Releases and drops the stale table-sync slots of a disabled subscription's unfinished
/// tables, then enables it. 409 `conflict` when the destination holds no subscription of the
/// move.
pub async fn enable(r: &PgTenantReplicator, m: &ReplicatedMove) -> Result<(), AppError> {
    let name = m.name();
    let mut destination = r.conn(&m.to).await?;
    let stale = stale_sync_slots(&mut destination, &name).await?;
    if !stale.unfinished.is_empty() {
        release(&mut *r.conn(&m.from).await?, &stale).await?;
    }
    set_enabled(&mut destination, &name, true).await
}

/// The table-sync slots of a disabled subscription's tables before `sync`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Stale {
    /// Every unfinished table's (`init`, `data`, `finished`): no walsender may hold them.
    unfinished: Vec<String>,
    /// Those of the tables in `init` or `data`: dropped.
    uncopied: Vec<String>,
}

/// The stale table-sync slots of `name`, none while it is enabled (its workers use them).
async fn stale_sync_slots(conn: &mut PgConnection, name: &str) -> Result<Stale, AppError> {
    let tables: Vec<(Oid, Oid, String)> = sqlx::query_as(
        "SELECT s.oid, sr.srrelid, sr.srsubstate::text
         FROM pg_subscription s JOIN pg_subscription_rel sr ON sr.srsubid = s.oid
         WHERE s.subname = $1 AND NOT s.subenabled AND sr.srsubstate IN ('i', 'd', 'f')
           AND s.subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(name)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| step_err("read the unfinished tables", e))?;
    if tables.is_empty() {
        return Ok(Stale::default());
    }
    let sysid = system_identifier(conn).await?;
    let mut stale = Stale::default();
    for (sub, rel, state) in tables {
        let slot = sync_slot_name(sub.0, rel.0, sysid);
        // `f`: copied, its worker resumes from the slot.
        if state != "f" {
            stale.uncopied.push(slot.clone());
        }
        stale.unfinished.push(slot);
    }
    Ok(stale)
}

/// Terminates the walsenders holding `stale.unfinished`, then drops `stale.uncopied` once
/// idle, checking a few times for the walsenders to exit. A slot still held after that, or
/// taken or dropped meanwhile, is left: a worker that finds its table in `data` drops it, and
/// one that fails on it stops the sync again, which `syncing` restarts without counting it
/// while the slot is held.
async fn release(conn: &mut PgConnection, stale: &Stale) -> Result<(), AppError> {
    sqlx::query(
        "SELECT pg_terminate_backend(active_pid) FROM pg_replication_slots
         WHERE database = current_database() AND slot_name = ANY($1) AND active_pid IS NOT NULL",
    )
    .bind(&stale.unfinished)
    .execute(&mut *conn)
    .await
    .map_err(|e| step_err("release the stale table-sync slots", e))?;
    for attempt in 1..=RELEASE_ATTEMPTS {
        drop_idle(conn, &stale.uncopied).await?;
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_replication_slots
             WHERE database = current_database() AND slot_name = ANY($1) AND active",
        )
        .bind(&stale.unfinished)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| step_err("read the stale table-sync slots", e))?;
        if held == 0 {
            return Ok(());
        }
        if attempt < RELEASE_ATTEMPTS {
            tokio::time::sleep(RELEASE_RETRY).await;
        }
    }
    Ok(())
}

/// Drops the slots `names` that no walsender holds.
async fn drop_idle(conn: &mut PgConnection, names: &[String]) -> Result<(), AppError> {
    let dropped = sqlx::query(
        "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots
         WHERE database = current_database() AND NOT active AND slot_name = ANY($1)",
    )
    .bind(names)
    .execute(conn)
    .await;
    match dropped {
        Err(err) if !is_race(&err) => Err(step_err("drop the stale table-sync slots", err)),
        _ => Ok(()),
    }
}
