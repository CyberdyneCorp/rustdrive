//! Tenant moves (phase 8, decision T16): [`PgMoveStore`] keeps `tenant_moves` (1151, 1165)
//! and the placement writes of a move in the catalog; [`PgShardMoveControl`] (`shard`) holds
//! the residency, fence, drain and cut-over statements on the shards.
//!
//! Leases are compare-and-set updates: a statement that records anything for a node names the
//! node and requires its lease to be unexpired by the catalog's clock, so two nodes never both
//! believe they hold a move. A placement write locks the move's row with that check in its own
//! transaction (`claim` skips locked rows), so no other node can take the move over before the
//! write commits.

mod shard;

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_moves::{
    MoveId, MoveMode, MoveStep, MoveStore, NewMove, StepChange, TenantMove, VerifyMode,
};
use rustdrive_domain::shard::{PlacementEpoch, PlacementState, ShardId};
use rustdrive_domain::{TenantId, Timestamp};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::postgres::PgQueryResult;
use uuid::Uuid;

pub use shard::PgShardMoveControl;

use super::CatalogDb;
use crate::error::db_err;

/// The columns every query returns.
const COLUMNS: &str = "id, tenant_id, from_shard, to_shard, from_epoch, mode, step, force, \
    estimate_seconds, fenced_at, verification, error, abort_requested_at IS NOT NULL AS \
    abort_requested, lease_owner, started_by, started_at, step_started_at, run_after, \
    finished_at, verify_mode, replication, fence_attempts";

/// The [`MoveStore`] over the catalog database.
#[derive(Debug, Clone)]
pub struct PgMoveStore {
    pool: PgPool,
}

impl PgMoveStore {
    pub fn new(catalog: &CatalogDb) -> Self {
        Self {
            pool: catalog.pool().clone(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct MoveRow {
    id: Uuid,
    tenant_id: Uuid,
    from_shard: String,
    to_shard: String,
    from_epoch: i64,
    mode: String,
    step: String,
    force: bool,
    estimate_seconds: Option<i64>,
    fenced_at: Option<Timestamp>,
    verification: Option<Value>,
    error: Option<String>,
    abort_requested: bool,
    lease_owner: Option<String>,
    started_by: String,
    started_at: Timestamp,
    step_started_at: Timestamp,
    run_after: Option<Timestamp>,
    finished_at: Option<Timestamp>,
    verify_mode: String,
    replication: Option<Value>,
    fence_attempts: i32,
}

impl TryFrom<MoveRow> for TenantMove {
    type Error = AppError;

    fn try_from(row: MoveRow) -> Result<Self, AppError> {
        let corrupt =
            || AppError::internal(format!("the catalog holds an invalid move {}", row.id));
        let shard = |id: &str| ShardId::parse(id).map_err(|_| corrupt());
        Ok(Self {
            id: MoveId(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            from: shard(&row.from_shard)?,
            to: shard(&row.to_shard)?,
            from_epoch: PlacementEpoch(row.from_epoch),
            mode: MoveMode::parse(&row.mode).ok_or_else(corrupt)?,
            verify_mode: VerifyMode::parse(&row.verify_mode).ok_or_else(corrupt)?,
            step: MoveStep::parse(&row.step).ok_or_else(corrupt)?,
            force: row.force,
            estimate_seconds: row.estimate_seconds.and_then(|s| u64::try_from(s).ok()),
            fenced_at: row.fenced_at,
            verification: row.verification,
            replication: row.replication,
            fence_attempts: u32::try_from(row.fence_attempts).map_err(|_| corrupt())?,
            error: row.error,
            abort_requested: row.abort_requested,
            lease_owner: row.lease_owner,
            started_by: row.started_by,
            started_at: row.started_at,
            step_started_at: row.step_started_at,
            run_after: row.run_after,
            finished_at: row.finished_at,
        })
    }
}

fn to_move(row: Option<MoveRow>) -> Result<Option<TenantMove>, AppError> {
    row.map(TenantMove::try_from).transpose()
}

/// A lease length as whole milliseconds for `make_interval`.
fn millis(lease: Duration) -> f64 {
    // Leases are seconds to minutes: exact in an f64.
    #[allow(clippy::cast_precision_loss, reason = "leases are far below 2^53 ms")]
    let ms = lease.as_millis() as f64;
    ms
}

/// The steps an abort may still be requested in, of either mode.
fn abortable() -> Vec<&'static str> {
    MoveStep::ALL
        .into_iter()
        .filter(|step| step.can_abort())
        .map(MoveStep::as_str)
        .collect()
}

#[async_trait]
impl MoveStore for PgMoveStore {
    async fn create(&self, new: &NewMove) -> Result<TenantMove, AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        // A move resting after cut-over only waits for the retention: close it.
        sqlx::query(
            "UPDATE tenant_moves SET step = 'done', finished_at = now(), lease_owner = NULL,
                 lease_until = NULL, step_started_at = now()
             WHERE tenant_id = $1 AND step = 'cleanup_pending'",
        )
        .bind(new.tenant.as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        let sql = format!(
            "INSERT INTO tenant_moves (id, tenant_id, from_shard, to_shard, from_epoch, force,
                 estimate_seconds, started_by, mode, verify_mode)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             RETURNING {COLUMNS}"
        );
        let estimate = i64::try_from(new.estimate_seconds).unwrap_or(i64::MAX);
        let inserted: Result<MoveRow, _> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(new.id.0)
            .bind(new.tenant.as_uuid())
            .bind(new.from.as_str())
            .bind(new.to.as_str())
            .bind(new.from_epoch.0)
            .bind(new.force)
            .bind(estimate)
            .bind(&new.started_by)
            .bind(new.mode.as_str())
            .bind(new.verify_mode.as_str())
            .fetch_one(&mut *tx)
            .await;
        let row = inserted.map_err(|err| match unique_violation(&err) {
            Some("tenant_moves_one_active") => {
                AppError::conflict("the tenant has an unfinished move; abort it or wait")
            }
            _ => db_err(err),
        })?;
        tx.commit().await.map_err(db_err)?;
        TenantMove::try_from(row)
    }

    async fn get(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        let sql = format!("SELECT {COLUMNS} FROM tenant_moves WHERE id = $1");
        let row = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.0)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        to_move(row)
    }

    async fn latest(&self, tenant: TenantId) -> Result<Option<TenantMove>, AppError> {
        let sql = format!(
            "SELECT {COLUMNS} FROM tenant_moves WHERE tenant_id = $1
             ORDER BY started_at DESC, id DESC LIMIT 1"
        );
        let row = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(tenant.as_uuid())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        to_move(row)
    }

    async fn claim(
        &self,
        id: Option<MoveId>,
        owner: &str,
        lease: Duration,
    ) -> Result<Option<TenantMove>, AppError> {
        let sql = format!(
            "UPDATE tenant_moves
             SET lease_owner = $2, lease_until = now() + make_interval(secs => $3 / 1000.0)
             WHERE id = (
                 SELECT id FROM tenant_moves
                 WHERE finished_at IS NULL
                   AND ($1::uuid IS NULL OR id = $1)
                   AND (lease_until IS NULL OR lease_until < now() OR lease_owner = $2)
                   AND (run_after IS NULL OR run_after <= now())
                 ORDER BY started_at, id
                 LIMIT 1
                 FOR UPDATE SKIP LOCKED)
             RETURNING {COLUMNS}"
        );
        let row = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.map(|id| id.0))
            .bind(owner)
            .bind(millis(lease))
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        to_move(row)
    }

    async fn renew(&self, id: MoveId, owner: &str, lease: Duration) -> Result<bool, AppError> {
        let done: PgQueryResult = sqlx::query(
            "UPDATE tenant_moves
             SET lease_until = now() + make_interval(secs => $3 / 1000.0)
             WHERE id = $1 AND lease_owner = $2 AND lease_until > now() AND finished_at IS NULL",
        )
        .bind(id.0)
        .bind(owner)
        .bind(millis(lease))
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn advance(
        &self,
        id: MoveId,
        owner: &str,
        from: MoveStep,
        change: &StepChange,
    ) -> Result<Option<TenantMove>, AppError> {
        let step = change.step.unwrap_or(from);
        let sql = format!(
            "UPDATE tenant_moves
             SET step = $4,
                 step_started_at = CASE WHEN step = $4 THEN step_started_at ELSE now() END,
                 fenced_at = CASE WHEN $8 THEN NULL ELSE coalesce(fenced_at, $5) END,
                 verification = coalesce($6, verification),
                 run_after = $7,
                 replication = coalesce($9, replication),
                 fence_attempts = coalesce($10, fence_attempts),
                 finished_at = CASE WHEN $4 IN ('done', 'aborted') THEN now() END,
                 lease_owner = CASE WHEN $4 IN ('done', 'aborted') THEN NULL ELSE lease_owner END,
                 lease_until = CASE WHEN $4 IN ('done', 'aborted') THEN NULL ELSE lease_until END
             WHERE id = $1 AND lease_owner = $2 AND lease_until > now() AND step = $3
               AND (abort_requested_at IS NULL OR $4 = 'aborted')
             RETURNING {COLUMNS}"
        );
        let row = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.0)
            .bind(owner)
            .bind(from.as_str())
            .bind(step.as_str())
            .bind(change.fenced_at)
            .bind(change.verification.as_ref())
            .bind(change.run_after)
            .bind(change.unfenced)
            .bind(change.replication.as_ref())
            .bind(
                change
                    .fence_attempts
                    .map(|n| i32::try_from(n).unwrap_or(i32::MAX)),
            )
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        to_move(row)
    }

    async fn release(&self, id: MoveId, owner: &str) -> Result<(), AppError> {
        sqlx::query(
            "UPDATE tenant_moves SET lease_owner = NULL, lease_until = NULL
             WHERE id = $1 AND lease_owner = $2",
        )
        .bind(id.0)
        .bind(owner)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn defer(&self, id: MoveId, owner: &str, until: Timestamp) -> Result<(), AppError> {
        // `greatest` ignores a NULL `run_after`.
        sqlx::query(
            "UPDATE tenant_moves
             SET lease_owner = NULL, lease_until = NULL, run_after = greatest(run_after, $3)
             WHERE id = $1 AND lease_owner = $2 AND finished_at IS NULL",
        )
        .bind(id.0)
        .bind(owner)
        .bind(until)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn request_abort(
        &self,
        id: MoveId,
        reason: &str,
        verification: Option<&Value>,
    ) -> Result<TenantMove, AppError> {
        let sql = format!(
            "UPDATE tenant_moves
             SET abort_requested_at = now(), error = left($2, 2048),
                 verification = coalesce($3, verification)
             WHERE id = $1 AND abort_requested_at IS NULL AND step = ANY($4)
             RETURNING {COLUMNS}"
        );
        let row: Option<MoveRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.0)
            .bind(reason)
            .bind(verification)
            .bind(abortable())
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        if let Some(requested) = to_move(row)? {
            return Ok(requested);
        }
        // Already aborting or aborted: as it is. Past verification: too late.
        let current = self.get(id).await?.ok_or_else(AppError::not_found)?;
        if current.abort_requested || current.step == MoveStep::Aborted {
            return Ok(current);
        }
        Err(AppError::conflict(format!(
            "the move is {}: past verification, it can only be followed by a move back",
            current.step
        )))
    }

    async fn release_source(&self, id: MoveId, by: &str) -> Result<Option<TenantMove>, AppError> {
        let sql = format!(
            "UPDATE tenant_moves
             SET verification = jsonb_set(
                     jsonb_set(verification, '{{post_verify,source_held}}', 'false'),
                     '{{post_verify,released_by}}', to_jsonb($2::text)),
                 run_after = now()
             WHERE id = $1 AND finished_at IS NULL
               AND verification #>> '{{post_verify,source_held}}' = 'true'
             RETURNING {COLUMNS}"
        );
        let row: Option<MoveRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id.0)
            .bind(by)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        to_move(row)
    }

    async fn unfinished(&self) -> Result<Vec<(MoveStep, u64)>, AppError> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT step, count(*) FROM tenant_moves WHERE finished_at IS NULL GROUP BY step",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .filter_map(|(step, n)| Some((MoveStep::parse(&step)?, u64::try_from(n).ok()?)))
            .collect())
    }

    async fn running(&self) -> Result<Vec<TenantMove>, AppError> {
        let sql = format!(
            "SELECT {COLUMNS} FROM tenant_moves WHERE finished_at IS NULL
             ORDER BY started_at, id"
        );
        let rows: Vec<MoveRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        rows.into_iter().map(TenantMove::try_from).collect()
    }

    async fn set_placement(
        &self,
        m: &TenantMove,
        owner: &str,
        shard: &ShardId,
        epoch: PlacementEpoch,
        state: PlacementState,
    ) -> Result<bool, AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        let held: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM tenant_moves
             WHERE id = $1 AND lease_owner = $2 AND lease_until > now() AND finished_at IS NULL
             FOR UPDATE",
        )
        .bind(m.id.0)
        .bind(owner)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        if held.is_none() {
            return Ok(false);
        }
        let current: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT shard_id, epoch, state FROM tenant_placements WHERE tenant_id = $1
             FOR UPDATE",
        )
        .bind(m.tenant.as_uuid())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_err)?;
        let (at_shard, at_epoch, at_state) = current.ok_or_else(AppError::not_found)?;
        let target = (shard.as_str(), epoch.0, state.as_str());
        if (at_shard.as_str(), at_epoch, at_state.as_str()) == target {
            return Ok(true);
        }
        if (at_shard.as_str(), at_epoch) != (m.from.as_str(), m.from_epoch.0) {
            return Err(AppError::conflict(format!(
                "the placement is {at_state} on {at_shard} at epoch {at_epoch}, not on the \
                 move's source {} at epoch {}",
                m.from, m.from_epoch.0
            )));
        }
        // The trigger of 1150 notifies `rustdrive_placements` on every change.
        sqlx::query(
            "UPDATE tenant_placements
             SET shard_id = $2, epoch = $3, state = $4, updated_at = now(),
                 moved_at = CASE WHEN shard_id = $2 THEN moved_at ELSE now() END
             WHERE tenant_id = $1",
        )
        .bind(m.tenant.as_uuid())
        .bind(shard.as_str())
        .bind(epoch.0)
        .bind(state.as_str())
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)?;
        Ok(true)
    }
}

/// The constraint a unique violation names.
fn unique_violation(err: &sqlx::Error) -> Option<&str> {
    let sqlx::Error::Database(db) = err else {
        return None;
    };
    (db.code().as_deref() == Some("23505"))
        .then(|| db.constraint())
        .flatten()
}
