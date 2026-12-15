//! A new tenant's quota rows (design "Plan sync"): `tenant_quotas` on the fallback plan, never
//! synced, and `tenant_usage` at zero, reconciled (a new tenant stores nothing, so its counters
//! are exact and enforced at once), with the first plan sync enqueued so the organization's
//! real plan applies within seconds.

use rustdrive_domain::{JobId, TenantId, Timestamp};
use serde_json::json;

use super::QuotaSettings;
use crate::error::AppError;
use crate::ports::job_queue::NewJob;
use crate::uow::Tx;

/// The per-tenant plan sync job (`POST /v1/admin/usage/refresh-plan`, a new tenant). Its
/// handler registers with the `quotas.plan_sync` singleton; until then the job waits queued.
pub const PLAN_SYNC_TENANT_KIND: &str = "quotas.plan_sync_tenant";

/// The plan sync job of `tenant`, due at `now`; one queued per tenant.
pub fn plan_sync_job(id: JobId, tenant: TenantId, now: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant,
        kind: PLAN_SYNC_TENANT_KIND.to_owned(),
        payload: json!({}),
        run_at: now,
        max_attempts: u32::MAX,
        dedup_key: Some(PLAN_SYNC_TENANT_KIND.to_owned()),
    }
}

/// Inserts the quota rows of the new `tenant` in `tx` and enqueues its first plan sync.
pub async fn init_tenant(
    tx: &mut dyn Tx,
    settings: &QuotaSettings,
    (tenant, job): (TenantId, JobId),
    now: Timestamp,
) -> Result<(), AppError> {
    tx.quotas()
        .init_tenant(tenant, &settings.initial_plan(), now)
        .await?;
    tx.usage().init_tenant(tenant, true, now).await?;
    tx.jobs().enqueue(&plan_sync_job(job, tenant, now)).await?;
    Ok(())
}
