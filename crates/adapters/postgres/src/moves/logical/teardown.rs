//! Teardown of one side of a move, the other side up or down (decision L11), and the
//! replication objects a shard holds (the janitor's work list).
//!
//! Destination: the subscription is disabled and detached from its slot
//! (`SET (slot_name = NONE)`), so dropping it never needs the source; then the applied-key
//! log, the markers and the shard's `move_replication` row go. Source: the walsenders holding
//! the move's slots are terminated, the main slot and every table-sync slot
//! (`pg_<suboid>_sync_%`, from the recorded subscription OID) dropped, then the publication,
//! and only then the markers (their deletion must not replicate) and the record. Every part
//! is idempotent; a call that fails part-way is simply repeated.

use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_application::ports::tenant_replicator::{
    NAME_PREFIX, ObjectKind, ReplicationObject, ReplicationSide, move_of, replication_name,
};
use rustdrive_domain::{TenantId, Timestamp};
use sqlx::PgConnection;
use sqlx::postgres::types::Oid;
use uuid::Uuid;

use super::progress::sync_slots;
use super::subscription::oid;
use super::{exec, ident, step_err};

/// Attempts to drop slots a reconnecting walsender holds again.
const SLOT_ATTEMPTS: u32 = 10;

/// The pause between those attempts.
const SLOT_RETRY: Duration = Duration::from_millis(300);

/// Removes the destination side of move `id`.
pub async fn destination(conn: &mut PgConnection, id: MoveId) -> Result<(), AppError> {
    let name = replication_name(id);
    if oid(conn, &name).await?.is_some() {
        let name = ident(&name);
        for (step, sql) in [
            (
                "disable the subscription",
                format!("ALTER SUBSCRIPTION {name} DISABLE"),
            ),
            (
                "detach the subscription",
                format!("ALTER SUBSCRIPTION {name} SET (slot_name = NONE)"),
            ),
            (
                "drop the subscription",
                format!("DROP SUBSCRIPTION IF EXISTS {name}"),
            ),
        ] {
            exec(conn, step, &sql).await?;
        }
    }
    forget(conn, id, ReplicationSide::Destination).await
}

/// Removes the source side of move `id`.
pub async fn source(conn: &mut PgConnection, id: MoveId) -> Result<(), AppError> {
    let name = replication_name(id);
    let recorded: Option<Option<Oid>> =
        sqlx::query_scalar("SELECT subscription_oid FROM move_replication WHERE move_id = $1")
            .bind(id.0)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| step_err("read the move's record", e))?;
    // Without a recorded OID no table-sync slot can be the move's (the subscription is enabled
    // only after the source records it): the empty pattern matches no slot name.
    let pattern = recorded
        .flatten()
        .map_or_else(String::new, |oid| sync_slots(oid.0));
    drop_slots(conn, &name, &pattern).await?;
    let sql = format!("DROP PUBLICATION IF EXISTS {}", ident(&name));
    exec(conn, "drop the publication", &sql).await?;
    forget(conn, id, ReplicationSide::Source).await
}

/// Terminates the walsenders holding the slots named `name` or matching `pattern`, and drops
/// the slots, until none is left; 503 `shard_unavailable` when a subscriber keeps taking them
/// back (the teardown is retried), `internal` naming the SQLSTATE when a statement fails
/// otherwise (a `move_admin_url` without `REPLICATION` or `pg_signal_backend`: 42501).
async fn drop_slots(conn: &mut PgConnection, name: &str, pattern: &str) -> Result<(), AppError> {
    const MATCH: &str = "database = current_database() AND (slot_name = $1 OR slot_name LIKE $2)";
    let terminate = format!(
        "SELECT count(pg_terminate_backend(active_pid)) FROM pg_replication_slots
         WHERE {MATCH} AND active_pid IS NOT NULL"
    );
    let drop = format!(
        "SELECT count(pg_drop_replication_slot(slot_name)) FROM pg_replication_slots
         WHERE {MATCH} AND NOT active"
    );
    let left = format!("SELECT count(*) FROM pg_replication_slots WHERE {MATCH}");
    let err = |e| step_err("drop the slots", e);
    for attempt in 1..=SLOT_ATTEMPTS {
        for sql in [&terminate, &drop] {
            // A race is retried by the next attempt; anything else (such as a missing
            // privilege) fails now, naming its SQLSTATE.
            match scalar(conn, sql, name, pattern).await {
                Err(e) if !is_race(&e) => return Err(err(e)),
                _ => {}
            }
        }
        if scalar(conn, &left, name, pattern).await.map_err(err)? == 0 {
            return Ok(());
        }
        if attempt < SLOT_ATTEMPTS {
            tokio::time::sleep(SLOT_RETRY).await;
        }
    }
    Err(AppError::shard_unavailable().with_source("the move's replication slots are still in use"))
}

/// A failure a slot drop races with: a walsender took the slot back between the terminate
/// and the drop (`object_in_use`), or a table-sync worker dropped its own slot first
/// (`undefined_object`).
pub(super) fn is_race(err: &sqlx::Error) -> bool {
    const RACES: [&str; 2] = ["55006", "42704"];
    err.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| RACES.contains(&code.as_ref()))
}

async fn scalar(
    conn: &mut PgConnection,
    sql: &str,
    name: &str,
    pattern: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(name)
        .bind(pattern)
        .fetch_one(conn)
        .await
}

/// Deletes the move's markers, applied keys and this side's record.
async fn forget(
    conn: &mut PgConnection,
    id: MoveId,
    side: ReplicationSide,
) -> Result<(), AppError> {
    sqlx::query(
        "WITH keys AS (DELETE FROM move_applied_keys WHERE move_id = $1),
              markers AS (DELETE FROM move_markers WHERE move_id = $1)
         DELETE FROM move_replication WHERE move_id = $1 AND role = $2",
    )
    .bind(id.0)
    .bind(side.as_str())
    .execute(conn)
    .await
    .map(|_| ())
    .map_err(|e| step_err("forget the move", e))
}

/// A shard's `move_replication` row.
#[derive(sqlx::FromRow)]
struct Record {
    move_id: Uuid,
    tenant_id: Uuid,
    role: String,
    subscription_oid: Option<Oid>,
    created_at: sqlx::types::time::OffsetDateTime,
}

/// Every publication, subscription and slot of a move on this shard, and its records.
pub async fn list_objects(conn: &mut PgConnection) -> Result<Vec<ReplicationObject>, AppError> {
    let records: Vec<Record> = sqlx::query_as(
        "SELECT move_id, tenant_id, role, subscription_oid, created_at FROM move_replication",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| step_err("read the move records", e))?;
    let pattern = format!("{}%", NAME_PREFIX.replace('_', "\\_"));
    let named: Vec<(String, String)> = sqlx::query_as(
        "SELECT 'publication', pubname::text FROM pg_publication WHERE pubname LIKE $1
         UNION ALL
         SELECT 'subscription', subname::text FROM pg_subscription
         WHERE subname LIKE $1
           AND subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())
         UNION ALL
         SELECT 'slot', slot_name::text FROM pg_replication_slots
         WHERE database = current_database()
           AND (slot_name LIKE $1 OR slot_name LIKE 'pg\\_%\\_sync\\_%')
         ORDER BY 1, 2",
    )
    .bind(&pattern)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| step_err("list the replication objects", e))?;
    let mut objects: Vec<ReplicationObject> = named
        .into_iter()
        .map(|(kind, name)| object(&records, &kind, name))
        .collect();
    objects.extend(records.iter().map(|r| ReplicationObject {
        kind: ObjectKind::Record,
        name: replication_name(MoveId(r.move_id)),
        ..described(Some(r))
    }));
    Ok(objects)
}

/// A named object, tied to the record of its move when there is one.
fn object(records: &[Record], kind: &str, name: String) -> ReplicationObject {
    let kind = match kind {
        "publication" => ObjectKind::Publication,
        "subscription" => ObjectKind::Subscription,
        _ => ObjectKind::Slot,
    };
    let record = records.iter().find(|r| {
        move_of(&name) == Some(MoveId(r.move_id))
            || sync_slot_oid(&name).is_some_and(|oid| r.subscription_oid.map(|o| o.0) == Some(oid))
    });
    ReplicationObject {
        kind,
        move_id: move_of(&name).or_else(|| record.map(|r| MoveId(r.move_id))),
        name,
        ..described(record)
    }
}

/// The tenant, side and time a record gives an object (nothing without a record).
fn described(record: Option<&Record>) -> ReplicationObject {
    ReplicationObject {
        kind: ObjectKind::Record,
        name: String::new(),
        move_id: record.map(|r| MoveId(r.move_id)),
        tenant: record.map(|r| TenantId::from_uuid(r.tenant_id)),
        side: record.and_then(|r| ReplicationSide::parse(&r.role)),
        recorded_at: record.and_then(|r| {
            Timestamp::from_unix_timestamp_nanos(r.created_at.unix_timestamp_nanos()).ok()
        }),
    }
}

/// The subscription OID in a table-sync slot's name (`pg_<oid>_sync_<relid>_<sysid>`).
fn sync_slot_oid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("pg_")?;
    let (oid, rest) = rest.split_once('_')?;
    rest.starts_with("sync_")
        .then(|| oid.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::super::tests::db_error;
    use super::*;

    #[test]
    fn only_races_with_a_walsender_or_a_sync_worker_are_retried() {
        assert!(is_race(&db_error("55006")));
        assert!(is_race(&db_error("42704")));
        for other in [
            db_error("42501"),
            db_error("08006"),
            sqlx::Error::PoolTimedOut,
        ] {
            assert!(!is_race(&other), "{other:?}");
        }
    }

    #[test]
    fn sync_slot_names_carry_their_subscription() {
        assert_eq!(
            sync_slot_oid("pg_16384_sync_16390_7000000000000000000"),
            Some(16384)
        );
        for other in ["pg_16384_other", "rd_move_00", "pg_x_sync_1_2", "pg_16384"] {
            assert_eq!(sync_slot_oid(other), None, "{other}");
        }
    }

    #[test]
    fn objects_are_tied_to_their_move_by_name_or_recorded_oid() {
        let id = MoveId(Uuid::from_u128(5));
        let record = Record {
            move_id: id.0,
            tenant_id: Uuid::from_u128(6),
            role: "source".into(),
            subscription_oid: Some(Oid(16384)),
            created_at: sqlx::types::time::OffsetDateTime::UNIX_EPOCH,
        };
        let records = [record];
        let slot = object(&records, "slot", "pg_16384_sync_1_2".into());
        assert_eq!((slot.kind, slot.move_id), (ObjectKind::Slot, Some(id)));
        assert_eq!(slot.side, Some(ReplicationSide::Source));
        assert_eq!(slot.tenant, Some(TenantId::from_uuid(Uuid::from_u128(6))));
        let publication = object(&records, "publication", replication_name(id));
        assert_eq!(publication.move_id, Some(id));
        let stranger = object(&records, "slot", "pg_99_sync_1_2".into());
        assert_eq!((stranger.move_id, stranger.side), (None, None));
        let orphan = object(&[], "subscription", replication_name(id));
        assert_eq!((orphan.move_id, orphan.tenant), (Some(id), None));
    }
}
