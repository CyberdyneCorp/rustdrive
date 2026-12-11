//! The destination's subscription (decisions L1, L2, L17), the `move_replication` records on
//! both shards (L9) and the applied-key log (L8).

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_application::ports::tenant_replicator::{
    AppliedKey, AppliedOp, ReplicatedMove, ReplicationSide, ReplicationStarted,
};
use rustdrive_domain::TenantId;
use serde_json::Value;
use sqlx::postgres::types::Oid;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

use super::publication::{self, published_tables};
use super::{PgTenantReplicator, exec, ident, literal, step_err};

/// Records the move on both shards, creates and checks the publication, then subscribes.
/// Idempotent: a resumed `preparing` finds what the first run created.
pub async fn start(
    r: &PgTenantReplicator,
    m: &ReplicatedMove,
) -> Result<ReplicationStarted, AppError> {
    if m.from == m.to {
        return Err(AppError::invalid("an online move needs two shards"));
    }
    let conninfo = r.conninfo(&m.from)?;
    let name = m.name();
    let mut destination = r.conn(&m.to).await?;
    let existing = oid(&mut destination, &name).await?;
    if existing.is_none() {
        ensure_empty(&mut destination, m.tenant).await?;
    }
    record(&mut destination, m, ReplicationSide::Destination, None).await?;
    let mut source = r.conn(&m.from).await?;
    record(&mut source, m, ReplicationSide::Source, Some(&name)).await?;
    check_publication(&mut source, m).await?;
    let oid = match existing {
        Some(oid) => oid,
        None => create(&mut destination, &name, &conninfo, r.settings.failover).await?,
    };
    // The subscription is created disabled and enabled only once both shards record its OID:
    // no table-sync slot can exist on the source before the source knows its name pattern.
    record_oid(&mut source, m.id, oid).await?;
    enable_once(&mut destination, m.id, &name, oid).await?;
    Ok(ReplicationStarted {
        name,
        subscription_oid: oid,
    })
}

/// The publication read back equals the manifest's definition; 409 `conflict` naming each
/// difference otherwise (L3).
async fn check_publication(conn: &mut PgConnection, m: &ReplicatedMove) -> Result<(), AppError> {
    let found = publication::read(conn, &m.name())
        .await?
        .ok_or_else(|| AppError::internal("the publication vanished after its creation"))?;
    let problems = publication::differences(&publication::expected(m.tenant), &found);
    if problems.is_empty() {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "the publication of move {} differs from the manifest: {}",
        m.id,
        problems.join("; ")
    )))
}

/// The destination holds no row of the tenant in any published table (L17); 409 `conflict`
/// naming the tables otherwise.
async fn ensure_empty(conn: &mut PgConnection, tenant: TenantId) -> Result<(), AppError> {
    let probes = published_tables()
        .into_iter()
        .map(|(table, key)| {
            format!(
                "SELECT '{table}' WHERE EXISTS (SELECT 1 FROM public.{} WHERE {} = $1)",
                ident(table),
                ident(key)
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let holding: Vec<String> = sqlx::query_scalar(AssertSqlSafe(probes))
        .bind(tenant.as_uuid())
        .fetch_all(conn)
        .await
        .map_err(|e| step_err("look for the tenant's rows on the destination", e))?;
    if holding.is_empty() {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "the destination already holds rows of tenant {tenant} in {}",
        holding.join(", ")
    )))
}

/// Inserts this shard's `move_replication` row under the shared schema lock, and on the
/// source creates the publication `publication` in the same transaction. 409 `conflict` when
/// the shard records the move with another tenant or side.
async fn record(
    conn: &mut PgConnection,
    m: &ReplicatedMove,
    side: ReplicationSide,
    publication: Option<&str>,
) -> Result<(), AppError> {
    let err = |e| step_err("record the move", e);
    let mut tx = conn.begin().await.map_err(err)?;
    // The schema lock `rustdrive migrate` holds exclusively for its run (L9), shared here:
    // a move and a migration never overlap.
    let (key1, key2) = crate::migrate_guard::SCHEMA_LOCK;
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1, $2)")
        .bind(key1)
        .bind(key2)
        .execute(&mut *tx)
        .await
        .map_err(err)?;
    let (tenant, role): (uuid::Uuid, String) = sqlx::query_as(
        "WITH inserted AS (
             INSERT INTO move_replication (move_id, tenant_id, role) VALUES ($1, $2, $3)
             ON CONFLICT (move_id) DO NOTHING RETURNING tenant_id, role)
         SELECT tenant_id, role FROM inserted
         UNION ALL SELECT tenant_id, role FROM move_replication WHERE move_id = $1
         LIMIT 1",
    )
    .bind(m.id.0)
    .bind(m.tenant.as_uuid())
    .bind(side.as_str())
    .fetch_one(&mut *tx)
    .await
    .map_err(err)?;
    if tenant != m.tenant.as_uuid() || role != side.as_str() {
        return Err(AppError::conflict(format!(
            "the shard records move {} for tenant {tenant} as {role}",
            m.id
        )));
    }
    if let Some(name) = publication {
        publication::create(&mut tx, name, m.tenant).await?;
    }
    tx.commit().await.map_err(err)
}

/// Records the subscription's OID in the source's `move_replication` row: it names the
/// table-sync slots the source's teardown drops.
async fn record_oid(conn: &mut PgConnection, id: MoveId, oid: u32) -> Result<(), AppError> {
    sqlx::query("UPDATE move_replication SET subscription_oid = $2 WHERE move_id = $1")
        .bind(id.0)
        .bind(Oid(oid))
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(|e| step_err("record the subscription", e))
}

/// Records the OID in the destination's row and enables the subscription in one
/// transaction, so the destination records an OID exactly when its subscription was enabled
/// once. A resumed `start` finds the OID recorded and leaves the subscription as it is: one
/// that `disable_on_error` (or the mover) disabled since stays disabled.
async fn enable_once(
    conn: &mut PgConnection,
    id: MoveId,
    name: &str,
    oid: u32,
) -> Result<(), AppError> {
    let err = |e| step_err("enable the subscription", e);
    let mut tx = conn.begin().await.map_err(err)?;
    let recorded = sqlx::query(
        "UPDATE move_replication SET subscription_oid = $2
         WHERE move_id = $1 AND subscription_oid IS NULL",
    )
    .bind(id.0)
    .bind(Oid(oid))
    .execute(&mut *tx)
    .await
    .map_err(err)?;
    if recorded.rows_affected() == 1 {
        let sql = format!("ALTER SUBSCRIPTION {} ENABLE", ident(name));
        exec(&mut tx, "enable the subscription", &sql).await?;
    }
    tx.commit().await.map_err(err)
}

/// The OID of subscription `name` in this database; `None` when it does not exist.
pub async fn oid(conn: &mut PgConnection, name: &str) -> Result<Option<u32>, AppError> {
    let oid: Option<Oid> = sqlx::query_scalar(
        "SELECT oid FROM pg_subscription
         WHERE subname = $1
           AND subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .bind(name)
    .fetch_optional(conn)
    .await
    .map_err(|e| step_err("find the subscription", e))?;
    Ok(oid.map(|o| o.0))
}

/// `CREATE SUBSCRIPTION` with the options of L2, disabled: it creates its slot (named after
/// the subscription) but starts no worker until [`enable_once`].
fn create_sql(name: &str, conninfo: &str, failover: bool) -> String {
    let failover = if failover { ", failover = true" } else { "" };
    format!(
        "CREATE SUBSCRIPTION {name} CONNECTION {conninfo} PUBLICATION {name} WITH (\
         copy_data = true, binary = true, streaming = parallel, origin = none, \
         disable_on_error = true, synchronous_commit = local, enabled = false{failover})",
        name = ident(name),
        conninfo = literal(conninfo),
    )
}

/// Creates the subscription, disabled (its slot on the source is created all the same), and
/// returns its OID.
async fn create(
    conn: &mut PgConnection,
    name: &str,
    conninfo: &str,
    failover: bool,
) -> Result<u32, AppError> {
    exec(
        conn,
        "create the subscription",
        &create_sql(name, conninfo, failover),
    )
    .await?;
    oid(conn, name)
        .await?
        .ok_or_else(|| AppError::internal("the subscription vanished after its creation"))
}

/// Enables or disables subscription `name`; 409 `conflict` when it does not exist.
pub async fn set_enabled(
    conn: &mut PgConnection,
    name: &str,
    enabled: bool,
) -> Result<(), AppError> {
    if oid(conn, name).await?.is_none() {
        return Err(AppError::conflict(format!(
            "subscription {name} does not exist"
        )));
    }
    let action = if enabled { "ENABLE" } else { "DISABLE" };
    let sql = format!("ALTER SUBSCRIPTION {} {action}", ident(name));
    exec(conn, "change the subscription", &sql).await
}

/// Turns the applied-key log on (L8); 409 `conflict` when the destination does not record
/// the move.
pub async fn start_tracking(conn: &mut PgConnection, id: MoveId) -> Result<(), AppError> {
    let updated = sqlx::query(
        "UPDATE move_replication SET tracking = true
         WHERE move_id = $1 AND role = 'destination'",
    )
    .bind(id.0)
    .execute(conn)
    .await
    .map_err(|e| step_err("start tracking", e))?;
    if updated.rows_affected() == 0 {
        return Err(AppError::conflict(format!(
            "the destination does not record move {id}"
        )));
    }
    Ok(())
}

/// The rows applied while the move was tracking.
pub async fn applied_keys(
    conn: &mut PgConnection,
    id: MoveId,
) -> Result<Vec<AppliedKey>, AppError> {
    let rows: Vec<(String, Value, String)> = sqlx::query_as(
        "SELECT table_name, pk, op FROM move_applied_keys
         WHERE move_id = $1 ORDER BY table_name, pk::text",
    )
    .bind(id.0)
    .fetch_all(conn)
    .await
    .map_err(|e| step_err("read the applied keys", e))?;
    rows.into_iter()
        .map(|(table, key, op)| {
            let op = AppliedOp::parse(&op)
                .ok_or_else(|| AppError::internal(format!("unknown applied operation {op}")))?;
            Ok(AppliedKey { table, key, op })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_subscription_has_the_l2_options() {
        let sql = create_sql("rd_move_0", "host=h user=r password='p'", false);
        assert_eq!(
            sql,
            "CREATE SUBSCRIPTION \"rd_move_0\" CONNECTION E'host=h user=r password=''p''' \
             PUBLICATION \"rd_move_0\" WITH (copy_data = true, binary = true, \
             streaming = parallel, origin = none, disable_on_error = true, \
             synchronous_commit = local, enabled = false)"
        );
        assert!(create_sql("rd_move_0", "x", true).ends_with(", failover = true)"));
    }
}
