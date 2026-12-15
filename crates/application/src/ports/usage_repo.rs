//! Usage counters (`tenant_usage`, `user_usage`; quotas Q9, Q10). Reached through
//! [`crate::uow::Tx::usage`]; [`crate::quota`] is its only writer.
//!
//! [`UsageRepo::apply`] changes the tenant's counters, then one user's, in that order (the
//! lock order of every charge and release, so two of them never deadlock). With `enforce`, the
//! change is conditional: it is refused when the scope's stored plus reserved bytes plus what
//! it adds would exceed the effective limit (tenant) or the cap (user). A refused change may
//! leave the tenant's half applied in the transaction: the caller fails and rolls back.
//! Decreases never go below zero (a drifted counter never blocks a delete; the reconcile
//! corrects it).

use async_trait::async_trait;
use rustdrive_domain::{Level, PlanName, Refusal, SubjectId, TenantId, Timestamp};

use crate::error::AppError;

/// A change of logical (stored) and reserved bytes. Bytes added count against the limit when
/// enforced: their sum, when positive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsageDelta {
    pub logical: i64,
    pub reserved: i64,
}

impl UsageDelta {
    /// The bytes the change adds, checked against a limit.
    pub fn added(&self) -> u64 {
        u64::try_from(self.logical.saturating_add(self.reserved)).unwrap_or(0)
    }
}

/// One scope's counters after a change, with its limit (tenant) or cap (user).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counters {
    pub logical: u64,
    pub reserved: u64,
    /// `None`: unlimited.
    pub limit: Option<u64>,
    /// The stored level.
    pub level: Level,
}

/// The tenant's counters, limit and plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantUsage {
    pub counters: Counters,
    /// The day's peak of logical bytes.
    pub peak: u64,
    /// The cached plan, `None` before the first plan sync.
    pub plan: Option<PlanName>,
    /// When the counters were last recomputed from the tables; `None`: never, so nothing is
    /// enforced and no level is computed.
    pub reconciled_at: Option<Timestamp>,
}

impl TenantUsage {
    /// Limits apply to the tenant (and its users) once its counters were reconciled.
    pub fn enforced(&self) -> bool {
        self.reconciled_at.is_some()
    }
}

/// What [`UsageRepo::apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageOutcome {
    /// Applied: the tenant's counters, and the user's (`None` when a decrease found no row).
    Applied {
        tenant: TenantUsage,
        user: Option<Counters>,
    },
    /// Refused; nothing of the refused scope changed.
    Refused(Refusal),
}

#[async_trait]
pub trait UsageRepo: Send {
    /// The tenant's zero counters, at its creation. `reconciled`: the counters are exact from
    /// the start (a new tenant has no versions), so limits apply at once.
    async fn init_tenant(
        &mut self,
        tenant: TenantId,
        reconciled: bool,
        at: Timestamp,
    ) -> Result<(), AppError>;

    /// Applies `delta` to the tenant's counters and `subject`'s, as the module describes. A
    /// tenant without a counter row (created by an older release) gets one, never reconciled,
    /// so nothing is refused for it.
    async fn apply(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        delta: UsageDelta,
        enforce: bool,
        at: Timestamp,
    ) -> Result<UsageOutcome, AppError>;

    /// The tenant's counters, limit and plan; `None` without a row.
    async fn tenant(&mut self, tenant: TenantId) -> Result<Option<TenantUsage>, AppError>;

    /// `subject`'s counters and cap; `None` without a row.
    async fn user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Option<Counters>, AppError>;

    /// Stores the tenant's level.
    async fn set_tenant_level(&mut self, tenant: TenantId, level: Level) -> Result<(), AppError>;

    /// Stores `subject`'s level.
    async fn set_user_level(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        level: Level,
    ) -> Result<(), AppError>;

    // The reconcile (Q12, Q17).

    /// Up to `limit` resident `active` tenants due for a reconcile: every never-reconciled one
    /// first (whatever `limit`), then those reconciled at or before `due_before`, oldest first.
    async fn reconcile_due(
        &mut self,
        due_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<TenantId>, AppError>;

    /// Adds the reconcile's `drift` to the tenant's counters (floored at zero, the peak kept at
    /// least the new figure) and marks them reconciled at `at`; returns them. Creates the row,
    /// at zero, when the tenant has none.
    async fn reconciled(
        &mut self,
        tenant: TenantId,
        drift: UsageDelta,
        at: Timestamp,
    ) -> Result<TenantUsage, AppError>;

    /// Adds `drift` to `subject`'s counters (floored at zero), creating the row when missing;
    /// returns them.
    async fn correct_user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        drift: UsageDelta,
        at: Timestamp,
    ) -> Result<Counters, AppError>;

    /// Deletes the tenant's user rows with nothing stored or reserved and no cap; returns how
    /// many.
    async fn delete_idle_users(&mut self, tenant: TenantId) -> Result<u64, AppError>;

    /// Starts a new day's peak at the current stored bytes (after the daily snapshot).
    async fn reset_peak(&mut self, tenant: TenantId) -> Result<(), AppError>;
}
