//! `QuotaRepo`: the tenant's plan cache and override (`tenant_quotas`) and the users' caps
//! (`user_usage.cap_bytes`; migrations 1300 and 1304, quotas Q1, Q4, Q5, Q7).
//!
//! The plan sync's listing reads only tenants this shard holds `active` (phase 8, T5); the
//! sync gates each tenant in the transaction that writes it.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{InitialPlan, QuotaRepo, SyncHealth, SyncedPlan, TenantQuota};
use rustdrive_domain::{PlanName, PlanStatus, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

fn to_db(value: Option<u64>) -> Result<Option<i64>, AppError> {
    value
        .map(|v| i64::try_from(v).map_err(|_| AppError::invalid("the size is too large")))
        .transpose()
}

fn from_db(value: Option<i64>) -> Option<u64> {
    value.map(|v| u64::try_from(v).unwrap_or(0))
}

struct Row {
    tenant_id: Uuid,
    plan: Option<String>,
    plan_status: String,
    plan_limit_bytes: Option<i64>,
    synced_at: Option<Timestamp>,
    override_bytes: Option<i64>,
    override_reason: Option<String>,
    entitlement_id: Option<String>,
    entitlement_expires_at: Option<Timestamp>,
    sync_error: Option<String>,
    sync_failures: i32,
    operator_plan: Option<String>,
    operator_plan_expires_at: Option<Timestamp>,
}

impl TryFrom<Row> for TenantQuota {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("tenant_quotas: bad {what}"));
        let parse = |name: Option<String>| {
            name.map(|p| PlanName::parse(&p).map_err(|_| corrupt("plan")))
                .transpose()
        };
        let plan = parse(row.plan)?;
        Ok(TenantQuota {
            tenant: TenantId::from_uuid(row.tenant_id),
            plan,
            plan_status: PlanStatus::parse(&row.plan_status).ok_or_else(|| corrupt("status"))?,
            plan_limit_bytes: from_db(row.plan_limit_bytes),
            synced_at: row.synced_at,
            override_bytes: from_db(row.override_bytes),
            override_reason: row.override_reason,
            entitlement_id: row.entitlement_id,
            entitlement_expires_at: row.entitlement_expires_at,
            sync_error: row.sync_error,
            sync_failures: u32::try_from(row.sync_failures).unwrap_or(0),
            operator_plan: parse(row.operator_plan)?,
            operator_plan_expires_at: row.operator_plan_expires_at,
        })
    }
}

#[async_trait]
impl QuotaRepo for PgTx {
    async fn init_tenant(
        &mut self,
        tenant: TenantId,
        initial: &InitialPlan,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO tenant_quotas (tenant_id, plan, plan_status, plan_limit_bytes, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id) DO NOTHING",
            tenant.as_uuid(),
            initial.plan.as_ref().map(PlanName::as_str),
            PlanStatus::Fallback.as_str(),
            to_db(initial.limit_bytes)?,
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId) -> Result<Option<TenantQuota>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, plan, plan_status, plan_limit_bytes, synced_at, override_bytes,
                    override_reason, entitlement_id, entitlement_expires_at, sync_error,
                    sync_failures, operator_plan, operator_plan_expires_at
             FROM tenant_quotas WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(TenantQuota::try_from).transpose()
    }

    async fn set_cap(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        cap: Option<u64>,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO user_usage (tenant_id, subject_id, cap_bytes, cap_set_by, cap_set_at,
                                     updated_at)
             VALUES ($1, $2, $3, $4, $5, $5)
             ON CONFLICT (tenant_id, subject_id) DO UPDATE
             SET cap_bytes = EXCLUDED.cap_bytes, cap_set_by = EXCLUDED.cap_set_by,
                 cap_set_at = EXCLUDED.cap_set_at, updated_at = EXCLUDED.updated_at",
            tenant.as_uuid(),
            subject.as_str(),
            to_db(cap)?,
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
    async fn sync_due(
        &mut self,
        due_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<TenantId>, AppError> {
        let rows = sqlx::query_scalar!(
            r#"SELECT tenant_id AS "tenant_id!" FROM tenant_quotas
               WHERE tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
                 AND ((synced_at IS NULL AND sync_failures = 0) OR updated_at <= $1)
               ORDER BY synced_at IS NOT NULL, updated_at, tenant_id
               LIMIT $2"#,
            due_before,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(TenantId::from_uuid).collect())
    }

    async fn sync_health(&mut self) -> Result<SyncHealth, AppError> {
        let row = sqlx::query!(
            r#"SELECT count(*) AS "tenants!",
                      min(COALESCE(synced_at, updated_at)) AS oldest,
                      count(*) FILTER (WHERE plan_status = 'unknown_plan') AS "unknown!"
               FROM tenant_quotas
               WHERE tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')"#,
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(SyncHealth {
            tenants: u64::try_from(row.tenants).unwrap_or(0),
            oldest_sync: row.oldest,
            unknown_plan: u64::try_from(row.unknown).unwrap_or(0),
        })
    }

    async fn record_sync(
        &mut self,
        tenant: TenantId,
        synced: &SyncedPlan,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_quotas
             SET plan = $2, plan_status = $3, entitlement_id = $4, entitlement_expires_at = $5,
                 plan_limit_bytes = $6, synced_at = $7, sync_error = NULL, sync_failures = 0,
                 updated_at = $7
             WHERE tenant_id = $1",
            tenant.as_uuid(),
            synced.plan.as_ref().map(PlanName::as_str),
            synced.status.as_str(),
            synced.entitlement_id.as_deref(),
            synced.entitlement_expires_at,
            to_db(synced.limit_bytes)?,
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn record_sync_failure(
        &mut self,
        tenant: TenantId,
        error: &str,
        unauthorized: bool,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_quotas
             SET sync_error = left($2, 512), sync_failures = sync_failures + 1,
                 plan_status = CASE WHEN $3 THEN 'unauthorized' ELSE plan_status END,
                 updated_at = $4
             WHERE tenant_id = $1",
            tenant.as_uuid(),
            error,
            unauthorized,
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn set_plan_limit(
        &mut self,
        tenant: TenantId,
        plan: Option<&PlanName>,
        limit: Option<u64>,
        status: Option<PlanStatus>,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_quotas
             SET plan = $2, plan_limit_bytes = $3, plan_status = COALESCE($4, plan_status),
                 updated_at = $5
             WHERE tenant_id = $1",
            tenant.as_uuid(),
            plan.map(PlanName::as_str),
            to_db(limit)?,
            status.map(PlanStatus::as_str),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn set_override(
        &mut self,
        tenant: TenantId,
        value: Option<(u64, &str)>,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_quotas
             SET override_bytes = $2, override_reason = $3, override_by = $4, override_at = $5,
                 updated_at = $5
             WHERE tenant_id = $1",
            tenant.as_uuid(),
            to_db(value.map(|(bytes, _)| bytes))?,
            value.map(|(_, reason)| reason),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn record_operator_plan(
        &mut self,
        tenant: TenantId,
        plan: Option<(&PlanName, Option<Timestamp>)>,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_quotas
             SET operator_plan = $2, operator_plan_expires_at = $3, operator_plan_by = $4,
                 operator_plan_at = $5, updated_at = $5
             WHERE tenant_id = $1",
            tenant.as_uuid(),
            plan.map(|(name, _)| name.as_str()),
            plan.and_then(|(_, expires)| expires),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
