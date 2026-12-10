//! Deleting a tenant's rows from a shard it no longer lives on (decision T18).
//!
//! Allowed only when `rustdrive_departed_purgeable` (migration 1121) holds: the shard's
//! residency is `departed` or `importing`, and the shard either never served the tenant (the
//! partial copy an aborted move leaves on its destination) or the tenant left longer than the
//! retention ago (the source of a finished move), and never less than an hour ago; otherwise
//! 409 `conflict`. The database records those facts itself, so no caller can fake them. One
//! call is one
//! transaction deleting at most `batch_rows` rows (rows a parent's `ON DELETE CASCADE` takes
//! along are not counted), walking the manifest backwards so children go before their
//! parents. Blob rows are deleted directly, not through the reference counts, so the GC
//! trigger never marks them, and this adapter holds no blob store: the objects stay, in use
//! by the shard the tenant moved to. Audit rows go through `rustdrive_purge_departed_audit`
//! (migration 1122), which re-checks the same predicate itself.
//!
//! Neither is allowed while the shard records the tenant in an online move
//! (`move_replication`, phase 9, L11): on a source its publication would replicate the
//! deletes, and on a destination the subscription could re-insert rows. The move's teardown
//! deletes the record, so a finished or aborted move's rows are purged afterwards.

use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_mover::PurgeProgress;
use rustdrive_domain::TenantId;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::manifest::{Entry, MANIFEST, Purge};
use super::{ident, shard_err};

/// The `departed` tenants of the shard `pool` reaches that may be purged (see the module
/// documentation) and whose rows are not all gone yet (the purge deletes `tenants` last),
/// oldest change first.
pub(super) async fn departed(
    pool: &PgPool,
    retention: Duration,
) -> Result<Vec<TenantId>, AppError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.tenant_id FROM tenant_residency r
         WHERE r.state = 'departed'
           AND rustdrive_departed_purgeable(r.tenant_id, make_interval(secs => $1))
           AND EXISTS (SELECT 1 FROM tenants t WHERE t.id = r.tenant_id)
           AND NOT EXISTS (SELECT 1 FROM move_replication m WHERE m.tenant_id = r.tenant_id)
         ORDER BY r.changed_at, r.tenant_id",
    )
    .bind(retention.as_secs_f64())
    .fetch_all(pool)
    .await
    .map_err(shard_err)?;
    Ok(ids.into_iter().map(TenantId::from_uuid).collect())
}

/// No residency of `tenant` on the shard, or one the departed purge may delete.
pub(super) async fn may_receive(
    pool: &PgPool,
    tenant: TenantId,
    retention: Duration,
) -> Result<bool, AppError> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM tenant_residency WHERE tenant_id = $1)
                OR rustdrive_departed_purgeable($1, make_interval(secs => $2))",
    )
    .bind(tenant.as_uuid())
    .bind(retention.as_secs_f64())
    .fetch_one(pool)
    .await
    .map_err(shard_err)
}

pub(super) async fn purge(
    pool: &PgPool,
    tenant: TenantId,
    retention: Duration,
    batch_rows: u32,
) -> Result<PurgeProgress, AppError> {
    let mut tx = pool.begin().await.map_err(shard_err)?;
    require_departed(&mut tx, tenant, retention).await?;
    let mut batch = Batch {
        tenant: tenant.as_uuid(),
        retention,
        left: i64::from(batch_rows),
    };
    for entry in MANIFEST.iter().rev() {
        batch.empty(&mut tx, entry).await?;
        if batch.left == 0 {
            break;
        }
    }
    tx.commit().await.map_err(shard_err)?;
    Ok(PurgeProgress {
        deleted: u64::try_from(i64::from(batch_rows) - batch.left).unwrap_or_default(),
        // Rows were left over only if the budget ran out.
        done: batch.left > 0,
    })
}

/// 409 `conflict` unless the tenant may be purged here; holds its residency row until the
/// transaction ends, so the state cannot change underneath.
async fn require_departed(
    conn: &mut PgConnection,
    tenant: TenantId,
    retention: Duration,
) -> Result<(), AppError> {
    let found: Option<(String, bool)> = sqlx::query_as(
        "SELECT state, rustdrive_departed_purgeable(tenant_id, make_interval(secs => $2))
         FROM tenant_residency WHERE tenant_id = $1 FOR SHARE",
    )
    .bind(tenant.as_uuid())
    .bind(retention.as_secs_f64())
    .fetch_optional(&mut *conn)
    .await
    .map_err(shard_err)?;
    match found
        .as_ref()
        .map(|(state, purgeable)| (state.as_str(), *purgeable))
    {
        Some((_, true)) => require_no_replication(conn, tenant).await,
        Some(("departed" | "importing", false)) => Err(AppError::conflict(
            "the shard served the tenant less than the retention ago",
        )),
        _ => Err(AppError::conflict("the tenant has not departed this shard")),
    }
}

/// 409 `conflict` while the shard records the tenant in an online move (see the module
/// documentation). Read while the residency row is held: a new move of the tenant from this
/// shard needs it `active`, and one to this shard makes it `importing` (which waits for the
/// row, and is not purgeable within the hour) before it records itself.
async fn require_no_replication(conn: &mut PgConnection, tenant: TenantId) -> Result<(), AppError> {
    let moves: Vec<Uuid> = sqlx::query_scalar(
        "SELECT move_id FROM move_replication WHERE tenant_id = $1 ORDER BY move_id",
    )
    .bind(tenant.as_uuid())
    .fetch_all(conn)
    .await
    .map_err(shard_err)?;
    if moves.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = moves.iter().map(ToString::to_string).collect();
    Err(AppError::conflict(format!(
        "the shard still takes part in online move {} of the tenant",
        names.join(", ")
    )))
}

/// One purge call's budget.
struct Batch {
    tenant: Uuid,
    retention: Duration,
    /// Rows this call may still delete.
    left: i64,
}

impl Batch {
    /// Deletes the tenant's rows of `entry`'s table until none is left or the budget is spent.
    async fn empty(&mut self, conn: &mut PgConnection, entry: &Entry) -> Result<(), AppError> {
        while self.left > 0 {
            let deleted = self.delete(conn, entry).await?;
            self.left -= deleted.min(self.left);
            if deleted == 0 {
                break;
            }
        }
        Ok(())
    }

    /// One statement's worth of `entry`'s rows; how many it deleted.
    async fn delete(&self, conn: &mut PgConnection, entry: &Entry) -> Result<i64, AppError> {
        let sql = match entry.purge {
            Purge::Rows => rows_statement(entry),
            Purge::Audit => return self.delete_audit(conn).await,
            Purge::Tree => LEAVES.to_owned(),
            Purge::WithRoots => DRIVES_WITH_ROOTS.to_owned(),
            Purge::Cascade | Purge::Never => return Ok(0),
        };
        let done = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.tenant)
            .bind(self.left)
            .execute(conn)
            .await
            .map_err(shard_err)?;
        Ok(i64::try_from(done.rows_affected()).unwrap_or(i64::MAX))
    }

    async fn delete_audit(&self, conn: &mut PgConnection) -> Result<i64, AppError> {
        sqlx::query_scalar(
            "SELECT rustdrive_purge_departed_audit($1, make_interval(secs => $2), $3)",
        )
        .bind(self.tenant)
        .bind(self.retention.as_secs_f64())
        .bind(i32::try_from(self.left).unwrap_or(i32::MAX))
        .fetch_one(conn)
        .await
        .map_err(shard_err)
    }
}

/// At most `$2` rows of the tenant `$1`.
fn rows_statement(entry: &Entry) -> String {
    let table = ident(entry.table);
    format!(
        "DELETE FROM {table} WHERE ctid = ANY (ARRAY(
             SELECT ctid FROM {table} WHERE {} = $1 LIMIT $2))",
        ident(entry.key())
    )
}

/// Nodes with no child that are not a drive's root: deleting them never breaks the parent
/// key, and their versions, grants, comments and the like go with them (`ON DELETE CASCADE`).
const LEAVES: &str = "DELETE FROM nodes n USING (
         SELECT c.id FROM nodes c
         WHERE c.tenant_id = $1
           AND NOT EXISTS (SELECT 1 FROM nodes k WHERE k.tenant_id = $1 AND k.parent_id = c.id)
           AND NOT EXISTS (SELECT 1 FROM drives d WHERE d.tenant_id = $1 AND d.root_id = c.id)
         LIMIT $2) l
     WHERE n.tenant_id = $1 AND n.id = l.id";

/// Drives with their root nodes, once nothing else is left in them: the drive references its
/// root (deferred) and the root its drive, so both go in one statement.
const DRIVES_WITH_ROOTS: &str = "WITH gone AS (
         DELETE FROM drives WHERE tenant_id = $1 AND id IN (
             SELECT id FROM drives WHERE tenant_id = $1 LIMIT $2)
         RETURNING root_id)
     DELETE FROM nodes n USING gone g WHERE n.tenant_id = $1 AND n.id = g.root_id";
