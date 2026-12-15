//! The tenant's plan cache and limit override (`tenant_quotas`) and the users' caps
//! (`user_usage.cap_bytes`; quotas Q1, Q5, Q7, Q15). Reached through
//! [`crate::uow::Tx::quotas`]. Every charge reads the effective limit through
//! [`crate::ports::UsageRepo`] in the same statement; this port reads and writes the rest.

use async_trait::async_trait;
use rustdrive_domain::{PlanName, PlanStatus, SubjectId, TenantId, Timestamp};

use crate::error::AppError;

/// A tenant's `tenant_quotas` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantQuota {
    pub tenant: TenantId,
    /// `None` until the first plan sync of a migrated tenant.
    pub plan: Option<PlanName>,
    pub plan_status: PlanStatus,
    /// The plan's limit as the last sync resolved it from the configuration; `None`: no plans
    /// configured (unlimited).
    pub plan_limit_bytes: Option<u64>,
    pub synced_at: Option<Timestamp>,
    /// The operator override, which replaces the plan's limit while set.
    pub override_bytes: Option<u64>,
    pub override_reason: Option<String>,
}

impl TenantQuota {
    /// The limit in force: the override, else the plan's; `None` is unlimited.
    pub fn effective_limit(&self) -> Option<u64> {
        self.override_bytes.or(self.plan_limit_bytes)
    }
}

/// The plan a new tenant starts on: the fallback plan and its limit (`None` and `None` when no
/// plan is configured).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialPlan {
    pub plan: Option<PlanName>,
    pub limit_bytes: Option<u64>,
}

#[async_trait]
pub trait QuotaRepo: Send {
    /// The tenant's plan cache at its creation: `initial`, status `fallback`, never synced.
    async fn init_tenant(
        &mut self,
        tenant: TenantId,
        initial: &InitialPlan,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// The tenant's row; `None` without one.
    async fn get(&mut self, tenant: TenantId) -> Result<Option<TenantQuota>, AppError>;

    /// Sets (`Some`) or clears (`None`) `subject`'s cap, creating their usage row when
    /// missing. The caller recomputes their level.
    async fn set_cap(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        cap: Option<u64>,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;
}
