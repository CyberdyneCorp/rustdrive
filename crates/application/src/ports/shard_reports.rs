//! What one shard answers the cross-shard reports (phase 8, decision T20; tui-console K13):
//! storage use, job backlog, audit state and daily usage snapshots of the tenants it serves. A service port, outside
//! any shard transaction; [`crate::tenancy::reports::fan_out`] asks every shard at once.
//!
//! The production adapter is the Postgres `ShardAdmin`. The row types are
//! [`crate::tenancy::reports`]'s; none of them is ever shown to a tenant.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use time::Date;

use crate::error::AppError;
use crate::tenancy::reports::{AuditState, JobBacklog, TenantUsage, UsageSnapshotRow};

#[async_trait]
pub trait ShardReports: Send + Sync + fmt::Debug {
    /// Each served tenant's live blobs and bytes, by organization.
    async fn usage(&self) -> Result<Vec<TenantUsage>, AppError>;

    /// [`Self::usage`] of the served tenants among `tenants`.
    async fn usage_of(&self, tenants: &[TenantId]) -> Result<Vec<TenantUsage>, AppError>;

    /// Queued, running and dead jobs of the served tenants, by kind.
    async fn job_backlog(&self) -> Result<Vec<JobBacklog>, AppError>;

    /// Each served tenant's audit chain head and last periodic verification.
    async fn audit_states(&self) -> Result<Vec<AuditState>, AppError>;

    /// [`Self::audit_states`] of the served tenants among `tenants`.
    async fn audit_states_of(&self, tenants: &[TenantId]) -> Result<Vec<AuditState>, AppError>;

    /// The daily usage snapshots of the served tenants among `tenants` from `from` to `to`
    /// (both included), by organization then day (quotas Q17).
    async fn usage_snapshots_of(
        &self,
        tenants: &[TenantId],
        from: Date,
        to: Date,
    ) -> Result<Vec<UsageSnapshotRow>, AppError>;
}
