//! What the usage endpoints read besides the counters and the plan cache (quotas Q15, Q17):
//! the users' figures page by page and the tenant's daily snapshots, which the reconcile
//! writes ([`crate::ports::UsageSnapshotRepo`]). Reached through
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

/// One tenant's figures of one UTC day (`usage_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyUsage {
    pub day: Date,
    /// The day's closing stored bytes.
    pub logical: u64,
    pub peak: u64,
    pub reserved: u64,
    pub physical: u64,
    pub versions: u64,
    pub plan: Option<PlanName>,
    /// The effective limit; `None`: unlimited.
    pub limit: Option<u64>,
    /// When it was taken: after the day ended, late when no worker ran at midnight.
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

    /// The tenant's snapshots of the days `from..=to`, oldest first.
    async fn snapshots(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<DailyUsage>, AppError>;
}
