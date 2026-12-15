//! What the usage endpoints read besides the counters (quotas Q15, Q17): the users' figures
//! page by page, the plan sync's state and the tenant's daily snapshots. Reached through
//! [`crate::uow::Tx::usage_reports`]; read-only.

use async_trait::async_trait;
use rustdrive_domain::{Level, PlanName, SubjectId, TenantId, Timestamp};
use time::Date;

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// The order of [`UsageReports::users`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UserSort {
    /// Most used bytes first, ties by subject.
    #[default]
    Used,
    /// Capped users first, largest cap first, ties by subject; then the uncapped by subject.
    Cap,
}

/// One user's `user_usage` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserUsage {
    pub subject: SubjectId,
    pub logical: u64,
    pub reserved: u64,
    pub cap: Option<u64>,
    pub level: Level,
}

/// The plan sync's state of a tenant (`tenant_quotas`), beyond what a charge reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlanSyncState {
    pub entitlement_expires_at: Option<Timestamp>,
    pub sync_error: Option<String>,
}

/// One tenant's figures of one UTC day (`usage_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyUsage {
    pub day: Date,
    pub logical: u64,
    pub peak: u64,
    pub reserved: u64,
    pub physical: u64,
    pub versions: u64,
    pub plan: Option<PlanName>,
    pub limit: Option<u64>,
    pub taken_at: Timestamp,
}

#[async_trait]
pub trait UsageReports: Send {
    /// One page of the tenant's users with a usage row, in `sort` order.
    async fn users(
        &mut self,
        tenant: TenantId,
        sort: UserSort,
        page: &PageRequest,
    ) -> Result<Page<UserUsage>, AppError>;

    /// The tenant's plan sync state; `None` without a `tenant_quotas` row.
    async fn plan_sync_state(
        &mut self,
        tenant: TenantId,
    ) -> Result<Option<PlanSyncState>, AppError>;

    /// The tenant's snapshots of the days `from..=to`, oldest first.
    async fn snapshots(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<DailyUsage>, AppError>;
}
