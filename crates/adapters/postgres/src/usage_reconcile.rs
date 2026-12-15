//! The reconcile's reads and the daily snapshots (quotas Q12, Q17).
//!
//! [`PgUsageReconcileReader`] measures a tenant in one `REPEATABLE READ READ ONLY` transaction
//! of its own: the counter rows and the sums they should equal come from the same snapshot,
//! and nothing is locked, so uploads committing meanwhile never wait on it. The reconcile then
//! applies the difference as a delta in a second, short transaction: a change committed
//! between the two is in neither the snapshot's counter nor its sums, so the delta still
//! corrects only what drifted before. `statement_timeout` bounds each statement.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{
    Figures, Measured, Measurement, SnapshotQuery, UsageReconcileReader, UsageSnapshot,
    UsageSnapshotRepo,
};
use rustdrive_domain::{OrgId, PlanName, SubjectId, TenantId};
use sqlx::types::time::Date;
use sqlx::{Executor as _, PgPool};

use crate::db::Database;
use crate::error::db_err;
use crate::tx::PgTx;

fn bytes(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn to_db(value: u64) -> Result<i64, AppError> {
    i64::try_from(value).map_err(|_| AppError::invalid("the size is too large"))
}

/// Reads a tenant's counters and recomputed sums for the reconcile.
#[derive(Debug, Clone)]
pub struct PgUsageReconcileReader {
    pool: PgPool,
}

impl PgUsageReconcileReader {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }
}

/// One subject's counter row and sums, as read.
struct UserFigures {
    subject_id: String,
    counted_logical: i64,
    counted_reserved: i64,
    logical: i64,
    reserved: i64,
}

/// The tenant's counter row and its totals, as read.
struct TenantFigures {
    logical_bytes: Option<i64>,
    reserved_bytes: Option<i64>,
    versions: i64,
    physical: i64,
}

fn measured(counted: (i64, i64), computed: (i64, i64)) -> Measured {
    Measured {
        counted: Figures {
            logical: bytes(counted.0),
            reserved: bytes(counted.1),
        },
        computed: Figures {
            logical: bytes(computed.0),
            reserved: bytes(computed.1),
        },
    }
}

#[async_trait]
impl UsageReconcileReader for PgUsageReconcileReader {
    async fn measure(&self, tenant: TenantId, timeout: Duration) -> Result<Measurement, AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        tx.execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .await
            .map_err(db_err)?;
        let millis = timeout.as_millis().clamp(1, i32::MAX as u128).to_string();
        sqlx::query_scalar!("SELECT set_config('statement_timeout', $1, true)", millis)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_err)?;
        let users = sqlx::query_as!(
            UserFigures,
            r#"WITH v AS (
                   SELECT created_by AS subject_id, sum(size)::bigint AS logical
                   FROM versions WHERE tenant_id = $1 GROUP BY 1
               ), u AS (
                   SELECT created_by AS subject_id, sum(length)::bigint AS reserved
                   FROM uploads
                   WHERE tenant_id = $1 AND state IN ('active', 'committing') GROUP BY 1
               ), sums AS (
                   SELECT subject_id, COALESCE(v.logical, 0) AS logical,
                          COALESCE(u.reserved, 0) AS reserved
                   FROM v FULL JOIN u USING (subject_id)
               ), counted AS (
                   SELECT subject_id, logical_bytes, reserved_bytes
                   FROM user_usage WHERE tenant_id = $1
               )
               SELECT subject_id AS "subject_id!",
                      COALESCE(c.logical_bytes, 0) AS "counted_logical!",
                      COALESCE(c.reserved_bytes, 0) AS "counted_reserved!",
                      COALESCE(s.logical, 0) AS "logical!",
                      COALESCE(s.reserved, 0) AS "reserved!"
               FROM sums s FULL JOIN counted c USING (subject_id)
               ORDER BY subject_id"#,
            tenant.as_uuid(),
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(db_err)?;
        let totals = sqlx::query_as!(
            TenantFigures,
            r#"SELECT (SELECT logical_bytes FROM tenant_usage WHERE tenant_id = $1)
                          AS logical_bytes,
                      (SELECT reserved_bytes FROM tenant_usage WHERE tenant_id = $1)
                          AS reserved_bytes,
                      (SELECT count(*) FROM versions WHERE tenant_id = $1) AS "versions!",
                      (SELECT COALESCE(sum(size), 0)::bigint FROM blobs
                       WHERE tenant_id = $1 AND state = 'active') AS "physical!""#,
            tenant.as_uuid(),
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.rollback().await.map_err(db_err)?;
        Ok(measurement(users, &totals))
    }
}

fn measurement(users: Vec<UserFigures>, totals: &TenantFigures) -> Measurement {
    let (mut logical, mut reserved) = (0_i64, 0_i64);
    let mut by_subject = BTreeMap::new();
    for row in users {
        logical = logical.saturating_add(row.logical);
        reserved = reserved.saturating_add(row.reserved);
        let figures = measured(
            (row.counted_logical, row.counted_reserved),
            (row.logical, row.reserved),
        );
        by_subject.insert(SubjectId::new(row.subject_id), figures);
    }
    let counted = (
        totals.logical_bytes.unwrap_or(0),
        totals.reserved_bytes.unwrap_or(0),
    );
    Measurement {
        tenant: measured(counted, (logical, reserved)),
        users: by_subject.into_iter().collect(),
        versions: bytes(totals.versions),
        physical: bytes(totals.physical),
    }
}

/// A `usage_snapshots` row with its tenant's organization.
struct SnapshotRow {
    org_id: String,
    tenant_id: uuid::Uuid,
    day: Date,
    logical_bytes: i64,
    peak_bytes: i64,
    reserved_bytes: i64,
    physical_bytes: i64,
    versions: i64,
    plan: Option<String>,
    limit_bytes: Option<i64>,
    taken_at: rustdrive_domain::Timestamp,
}

impl From<SnapshotRow> for (OrgId, UsageSnapshot) {
    fn from(row: SnapshotRow) -> Self {
        let snapshot = UsageSnapshot {
            tenant: TenantId::from_uuid(row.tenant_id),
            day: row.day,
            logical: bytes(row.logical_bytes),
            peak: bytes(row.peak_bytes),
            reserved: bytes(row.reserved_bytes),
            physical: bytes(row.physical_bytes),
            versions: bytes(row.versions),
            plan: row.plan.and_then(|p| PlanName::parse(&p).ok()),
            limit: row.limit_bytes.map(bytes),
            taken_at: row.taken_at,
        };
        (OrgId::new(row.org_id), snapshot)
    }
}

#[async_trait]
impl UsageSnapshotRepo for PgTx {
    async fn latest_day(&mut self, tenant: TenantId) -> Result<Option<Date>, AppError> {
        sqlx::query_scalar!(
            "SELECT max(day) FROM usage_snapshots WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }

    async fn insert(&mut self, s: &UsageSnapshot) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "INSERT INTO usage_snapshots (tenant_id, day, logical_bytes, peak_bytes,
                                          reserved_bytes, physical_bytes, versions, plan,
                                          limit_bytes, taken_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (tenant_id, day) DO NOTHING",
            s.tenant.as_uuid(),
            s.day,
            to_db(s.logical)?,
            to_db(s.peak)?,
            to_db(s.reserved)?,
            to_db(s.physical)?,
            to_db(s.versions)?,
            s.plan.as_ref().map(PlanName::as_str),
            s.limit.map(to_db).transpose()?,
            s.taken_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn prune(&mut self, tenant: TenantId, before: Date) -> Result<u64, AppError> {
        let done = sqlx::query!(
            "DELETE FROM usage_snapshots WHERE tenant_id = $1 AND day < $2",
            tenant.as_uuid(),
            before,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }

    async fn list(
        &mut self,
        query: &SnapshotQuery,
    ) -> Result<Vec<(OrgId, UsageSnapshot)>, AppError> {
        let rows = sqlx::query_as!(
            SnapshotRow,
            r#"SELECT t.org_id, s.tenant_id, s.day, s.logical_bytes, s.peak_bytes,
                      s.reserved_bytes, s.physical_bytes, s.versions, s.plan, s.limit_bytes,
                      s.taken_at
               FROM usage_snapshots s JOIN tenants t ON t.id = s.tenant_id
               WHERE ($1::uuid IS NULL OR s.tenant_id = $1)
                 AND s.tenant_id IN (SELECT tenant_id FROM tenant_residency
                                     WHERE state = 'active')
                 AND s.day BETWEEN $2 AND $3
               ORDER BY t.org_id, s.day"#,
            query.tenant.map(|t| t.as_uuid()),
            query.from,
            query.to,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(Into::into).collect())
    }
}
