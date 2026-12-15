//! The usage reconcile (quotas Q12, Q17): the `usage.reconcile` singleton of each shard, and
//! `rustdrive admin usage reconcile`.
//!
//! For one tenant it reads the counters and their recomputed sums in one consistent snapshot
//! ([`UsageReconcileReader`]), then applies the difference as a delta in a second, short, gated
//! transaction: changes committed after the snapshot stay counted, and no writer ever waits on
//! the sums. The same transaction marks the tenant reconciled (a migrated tenant is enforced
//! from then on), deletes idle user rows, writes `usage.corrected` (hidden) when anything
//! drifted, recomputes the levels it may have moved, writes yesterday's snapshot on the first
//! visit after 00:00 UTC (late, with its time, when no worker ran at midnight; never
//! back-filled) and prunes snapshots past the retention.
//!
//! The singleton ticks every [`UsageReconcile::TICK`]: every never-reconciled tenant first,
//! then a share of the others so each is visited once per interval.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustdrive_domain::{
    EventKind, LevelPolicy, NewEvent, QuotaScope, SubjectId, TenantId, Timestamp,
};
use serde_json::{Value, json};
use time::{Date, UtcOffset};

use super::{Meter, metrics, reevaluate};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{Clock, Measurement, UsageDelta, UsageReconcileReader, UsageSnapshot};
use crate::uow::{Tx, UnitOfWork};

/// `usage.*` as the reconcile reads them (Q20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileSettings {
    /// How often each tenant is reconciled (`usage.reconcile_interval_seconds`).
    pub interval: Duration,
    /// One tenant's statement timeout (`usage.reconcile_timeout_seconds`).
    pub timeout: Duration,
    /// Days of snapshots kept (`usage.snapshot_retention_days`).
    pub retention_days: u16,
}

impl Default for ReconcileSettings {
    fn default() -> Self {
        Self {
            interval: Duration::from_hours(6),
            timeout: Duration::from_mins(5),
            retention_days: 400,
        }
    }
}

/// What a reconcile found: the drift of the tenant's counters and of each user's that
/// drifted, as the deltas that correct them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Drift {
    pub tenant: UsageDelta,
    pub users: Vec<(SubjectId, UsageDelta)>,
}

impl Drift {
    fn of(measured: &Measurement) -> Self {
        let users = measured
            .users
            .iter()
            .map(|(subject, m)| (subject.clone(), m.drift()))
            .filter(|(_, d)| *d != UsageDelta::default())
            .collect();
        Self {
            tenant: measured.tenant.drift(),
            users,
        }
    }

    /// Whether any counter differed from its sum.
    pub fn is_zero(&self) -> bool {
        self.tenant == UsageDelta::default() && self.users.is_empty()
    }
}

/// The reconcile of one shard.
#[derive(Debug)]
pub struct UsageReconcile {
    uow: Arc<dyn UnitOfWork>,
    reader: Arc<dyn UsageReconcileReader>,
    clock: Arc<dyn Clock>,
    levels: LevelPolicy,
    settings: ReconcileSettings,
}

impl UsageReconcile {
    /// The singleton's lock name.
    pub const NAME: &'static str = "usage.reconcile";
    /// Pause between two ticks; each reconciles the tenants due.
    pub const TICK: Duration = Duration::from_mins(1);

    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        reader: Arc<dyn UsageReconcileReader>,
        clock: Arc<dyn Clock>,
        levels: LevelPolicy,
        settings: ReconcileSettings,
    ) -> Self {
        Self {
            uow,
            reader,
            clock,
            levels,
            settings,
        }
    }

    /// Measures `tenant` and, unless `dry_run`, corrects it. Returns the drift found; `None`
    /// when the shard does not hold the tenant `active` (nothing was changed).
    pub async fn reconcile_tenant(
        &self,
        tenant: TenantId,
        dry_run: bool,
    ) -> Result<Option<Drift>, AppError> {
        let started = Instant::now();
        let timeout = self.settings.timeout;
        let measured = tokio::time::timeout(timeout, self.reader.measure(tenant, timeout))
            .await
            .map_err(|_| AppError::unavailable("the usage reconcile timed out"))??;
        let drift = Drift::of(&measured);
        if dry_run {
            return Ok(Some(drift));
        }
        let now = self.clock.now();
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(None);
        }
        self.correct(tx.as_mut(), tenant, &drift, now).await?;
        self.snapshot(tx.as_mut(), tenant, &measured, now).await?;
        let keep_from =
            utc_day(now) - time::Duration::days(i64::from(self.settings.retention_days));
        tx.usage_snapshots().prune(tenant, keep_from).await?;
        tx.commit().await?;
        record(&drift);
        metrics::record_reconcile_duration(started.elapsed());
        Ok(Some(drift))
    }

    /// Applies the drift, deletes idle user rows, writes `usage.corrected` and moves the
    /// levels.
    async fn correct(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        drift: &Drift,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let before = tx.usage().tenant(tenant).await?;
        let after = tx.usage().reconciled(tenant, drift.tenant, now).await?;
        let mut users = Vec::with_capacity(drift.users.len());
        for (subject, delta) in &drift.users {
            let counters = tx
                .usage()
                .correct_user(tenant, subject, *delta, now)
                .await?;
            users.push(json!({
                "subject": subject.as_str(),
                "logicalBytes": counters.logical,
                "reservedBytes": counters.reserved,
                "logicalDrift": delta.logical,
                "reservedDrift": delta.reserved,
            }));
        }
        tx.usage().delete_idle_users(tenant).await?;
        let meter = Meter::new(&self.levels, None, now);
        reevaluate(tx, meter, tenant, None).await?;
        for (subject, _) in &drift.users {
            reevaluate(tx, meter, tenant, Some(subject)).await?;
        }
        if drift.is_zero() {
            return Ok(());
        }
        let (old_logical, old_reserved) =
            before.map_or((0, 0), |u| (u.counters.logical, u.counters.reserved));
        let event = NewEvent::new(tenant, EventKind::UsageCorrected, None)
            .field(
                "logicalBytes",
                json!({"old": old_logical, "new": after.counters.logical}),
            )
            .field(
                "reservedBytes",
                json!({"old": old_reserved, "new": after.counters.reserved}),
            )
            .field("users", Value::Array(users));
        tx.events().append(&event).await?;
        Ok(())
    }

    /// Yesterday's snapshot, if not written yet and the tenant existed then; resets the peak.
    async fn snapshot(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        measured: &Measurement,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let Some(yesterday) = utc_day(now).previous_day() else {
            return Ok(());
        };
        let latest = tx.usage_snapshots().latest_day(tenant).await?;
        if latest.is_some_and(|day| day >= yesterday) {
            return Ok(());
        }
        let Some(row) = tx.tenants().get(tenant).await? else {
            return Ok(());
        };
        let Some(usage) = tx.usage().tenant(tenant).await? else {
            return Ok(());
        };
        if utc_day(row.created_at) > yesterday {
            return Ok(());
        }
        let snapshot = UsageSnapshot {
            tenant,
            day: yesterday,
            logical: usage.counters.logical,
            peak: usage.peak.max(usage.counters.logical),
            reserved: usage.counters.reserved,
            physical: measured.physical,
            versions: measured.versions,
            plan: usage.plan,
            limit: usage.counters.limit,
            taken_at: now,
        };
        tx.usage_snapshots().insert(&snapshot).await?;
        tx.usage().reset_peak(tenant).await
    }

    /// How many already reconciled tenants a tick visits: its share for each to be visited
    /// once per interval (at least one). Never-reconciled tenants come on top.
    fn batch(&self, tenants: u64) -> u32 {
        let ticks = (self.settings.interval.as_secs() / Self::TICK.as_secs()).max(1);
        u32::try_from(tenants.div_ceil(ticks).max(1)).unwrap_or(u32::MAX)
    }

    /// One tick: reconciles the tenants due, one at a time; a tenant's failure is logged and
    /// the tick goes on. Stops between tenants when the lock is lost.
    async fn pass(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        for tenant in self.due().await? {
            if !guard.still_held().await {
                return Ok(());
            }
            if let Err(err) = self.reconcile_tenant(tenant, false).await {
                tracing::warn!(%tenant, error = ?err, "usage reconcile of a tenant failed");
            }
        }
        Ok(())
    }

    /// The tenants this tick reconciles: every never-reconciled one, then its share of those
    /// due.
    async fn due(&self) -> Result<Vec<TenantId>, AppError> {
        let now = self.clock.now();
        let mut tx = self.uow.begin().await?;
        let tenants = tx.quotas().sync_health().await?.tenants;
        let due_before = now - self.settings.interval;
        let batch = self.batch(tenants);
        let due = tx.usage().reconcile_due(due_before, batch).await?;
        tx.rollback().await?;
        Ok(due)
    }
}

#[async_trait]
impl SingletonTask for UsageReconcile {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::TICK
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.pass(guard).await
    }
}

/// The UTC day of `at`.
pub fn utc_day(at: Timestamp) -> Date {
    at.to_offset(UtcOffset::UTC).date()
}

/// The drift metrics of a correction.
fn record(drift: &Drift) {
    let size = |d: &UsageDelta| {
        d.logical
            .unsigned_abs()
            .saturating_add(d.reserved.unsigned_abs())
    };
    if drift.tenant != UsageDelta::default() {
        metrics::record_correction(QuotaScope::Tenant, size(&drift.tenant));
    }
    for (_, delta) in &drift.users {
        metrics::record_correction(QuotaScope::User, size(delta));
    }
}
