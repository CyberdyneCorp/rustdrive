//! `QuotaRepo`: the tenant's plan cache and override (`tenant_quotas`) and the users' caps
//! (`user_usage.cap_bytes`; migration 1300, quotas Q1, Q5, Q7).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{InitialPlan, QuotaRepo, TenantQuota};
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
}

impl TryFrom<Row> for TenantQuota {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("tenant_quotas: bad {what}"));
        let plan = row
            .plan
            .map(|p| PlanName::parse(&p).map_err(|_| corrupt("plan")))
            .transpose()?;
        Ok(TenantQuota {
            tenant: TenantId::from_uuid(row.tenant_id),
            plan,
            plan_status: PlanStatus::parse(&row.plan_status).ok_or_else(|| corrupt("status"))?,
            plan_limit_bytes: from_db(row.plan_limit_bytes),
            synced_at: row.synced_at,
            override_bytes: from_db(row.override_bytes),
            override_reason: row.override_reason,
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
                    override_reason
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
}
