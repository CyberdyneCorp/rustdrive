//! The reconcile's consistent-snapshot read and the daily usage snapshots (quotas Q12, Q17).
//!
//! [`UsageReconcileReader::measure`] reads a tenant's counters **and** recomputes them from
//! `versions` and the open upload sessions in one `REPEATABLE READ, READ ONLY` transaction of
//! its own: every counter change commits with the rows it counts, so `computed - counted` is
//! exactly the drift at that instant, whatever commits meanwhile. It takes no lock a writer
//! waits for. [`UsageSnapshotRepo`] (in `Tx`) keeps one row per tenant and UTC day.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{OrgId, PlanName, SubjectId, TenantId, Timestamp};
use time::Date;

use crate::error::AppError;
use crate::ports::UsageDelta;

/// Stored (logical) and reserved bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Figures {
    pub logical: u64,
    pub reserved: u64,
}

impl Figures {
    /// `self - counted`, as the change that turns `counted` into `self`.
    pub fn drift_from(self, counted: Figures) -> UsageDelta {
        let diff = |a: u64, b: u64| {
            let d = i128::from(a) - i128::from(b);
            i64::try_from(d).unwrap_or(if d < 0 { i64::MIN } else { i64::MAX })
        };
        UsageDelta {
            logical: diff(self.logical, counted.logical),
            reserved: diff(self.reserved, counted.reserved),
        }
    }
}

/// One scope's counters and the sums they count, read in the same snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Measured {
    /// The counter row (zero without one).
    pub counted: Figures,
    /// Recomputed from the versions and upload sessions.
    pub computed: Figures,
}

impl Measured {
    pub fn drift(&self) -> UsageDelta {
        self.computed.drift_from(self.counted)
    }
}

/// A tenant's counters and sums, from one consistent snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Measurement {
    pub tenant: Measured,
    /// Every subject with a counter row or a version or session, in subject order.
    pub users: Vec<(SubjectId, Measured)>,
    /// The tenant's versions.
    pub versions: u64,
    /// The plaintext size of its active blobs: what the operator stores after deduplication.
    pub physical: u64,
}

#[async_trait]
pub trait UsageReconcileReader: Send + Sync + fmt::Debug {
    /// `tenant`'s counters and their recomputed sums, from one consistent snapshot whose
    /// statements stop after `timeout` (`usage.reconcile_timeout_seconds`).
    async fn measure(&self, tenant: TenantId, timeout: Duration) -> Result<Measurement, AppError>;
}

/// One tenant's usage on one UTC day (`usage_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSnapshot {
    pub tenant: TenantId,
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

/// Which snapshots to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotQuery {
    /// One tenant; `None`: every tenant resident `active` on the shard.
    pub tenant: Option<TenantId>,
    pub from: Date,
    pub to: Date,
}

#[async_trait]
pub trait UsageSnapshotRepo: Send {
    /// The tenant's latest snapshot day; `None` without any.
    async fn latest_day(&mut self, tenant: TenantId) -> Result<Option<Date>, AppError>;

    /// Stores `snapshot` unless its day is already recorded; returns whether it did.
    async fn insert(&mut self, snapshot: &UsageSnapshot) -> Result<bool, AppError>;

    /// Deletes the tenant's snapshots of days before `before`; returns how many.
    async fn prune(&mut self, tenant: TenantId, before: Date) -> Result<u64, AppError>;

    /// The snapshots of `query`, each with its tenant's organization, by organization then
    /// day.
    async fn list(
        &mut self,
        query: &SnapshotQuery,
    ) -> Result<Vec<(OrgId, UsageSnapshot)>, AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drift_turns_the_counter_into_the_sum() {
        let counted = Figures {
            logical: 10,
            reserved: 4,
        };
        let computed = Figures {
            logical: 7,
            reserved: 9,
        };
        let drift = computed.drift_from(counted);
        assert_eq!((drift.logical, drift.reserved), (-3, 5));
        let huge = Figures {
            logical: u64::MAX,
            reserved: 0,
        };
        assert_eq!(huge.drift_from(Figures::default()).logical, i64::MAX);
    }
}
