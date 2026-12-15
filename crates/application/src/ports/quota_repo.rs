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
    /// The entitlement that named the plan, and its expiry, at the last successful sync.
    pub entitlement_id: Option<String>,
    pub entitlement_expires_at: Option<Timestamp>,
    /// Why the last sync failed (cleared by a successful one), and how many failed in a row.
    pub sync_error: Option<String>,
    pub sync_failures: u32,
    /// The plan an operator recorded (`rustdrive admin quota plan`, Q4), and its expiry.
    pub operator_plan: Option<PlanName>,
    pub operator_plan_expires_at: Option<Timestamp>,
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

/// What a successful plan sync resolved (Q2, Q5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedPlan {
    pub plan: Option<PlanName>,
    pub status: PlanStatus,
    pub entitlement_id: Option<String>,
    pub entitlement_expires_at: Option<Timestamp>,
    pub limit_bytes: Option<u64>,
}

/// The shard's plan-sync health (the staleness and unknown-plan gauges, Q6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyncHealth {
    /// Resident `active` tenants.
    pub tenants: u64,
    /// The oldest successful sync among them; a tenant never synced counts from its row's
    /// last change. `None` without tenants.
    pub oldest_sync: Option<Timestamp>,
    /// Tenants whose current entitlements named only unconfigured plans.
    pub unknown_plan: u64,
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

    // The plan sync (Q5, Q6).

    /// Up to `limit` resident `active` tenants due for a plan sync: never synced (and never
    /// failed) first, then those whose row last changed at or before `due_before`, oldest
    /// first.
    async fn sync_due(
        &mut self,
        due_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<TenantId>, AppError>;

    /// The shard's plan-sync health.
    async fn sync_health(&mut self) -> Result<SyncHealth, AppError>;

    /// A successful sync: the resolved plan, `synced_at`, no error, no failure.
    async fn record_sync(
        &mut self,
        tenant: TenantId,
        synced: &SyncedPlan,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// A failed sync: the error and one more failure; the plan, its limit and the entitlement
    /// fields stay. `unauthorized` sets the status `unauthorized` (Q4).
    async fn record_sync_failure(
        &mut self,
        tenant: TenantId,
        error: &str,
        unauthorized: bool,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// The cached plan and its limit re-resolved from the configuration without a directory
    /// answer (Q1): `status` replaces the stored one when given.
    async fn set_plan_limit(
        &mut self,
        tenant: TenantId,
        plan: Option<&PlanName>,
        limit: Option<u64>,
        status: Option<PlanStatus>,
        at: Timestamp,
    ) -> Result<(), AppError>;

    // Operators (Q4, Q7).

    /// Sets (`Some((bytes, reason))`) or clears the limit override.
    async fn set_override(
        &mut self,
        tenant: TenantId,
        value: Option<(u64, &str)>,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// Records (`Some((plan, expiry))`) or clears the plan an operator recorded.
    async fn record_operator_plan(
        &mut self,
        tenant: TenantId,
        plan: Option<(&PlanName, Option<Timestamp>)>,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;
}
