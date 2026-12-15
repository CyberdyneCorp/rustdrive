//! `UsageRepo`, `QuotaRepo` and `UsageSnapshotRepo` over the fake state: the counters, caps,
//! plan cache and snapshots of `tenant_usage`, `user_usage`, `tenant_quotas` and
//! `usage_snapshots`, with the Postgres adapter's rules (conditional increases, decreases
//! floored at zero, a missing tenant row created unreconciled). Listings ignore residency, as a
//! listing taken just before a fence does; the gate refuses. The fake unit of work is also the
//! reconcile's [`UsageReconcileReader`], summing the fake versions and sessions.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    BlobState, Level, OrgId, PlanName, PlanStatus, QuotaScope, Refusal, SubjectId, TenantId,
    Timestamp, UploadState, quota,
};
use time::Date;

use super::{FakeState, FakeTx, FakeUnitOfWork};
use crate::error::AppError;
use crate::ports::{
    Counters, Figures, InitialPlan, Measured, Measurement, QuotaRepo, SnapshotQuery, SyncHealth,
    SyncedPlan, TenantQuota, TenantUsage, UsageDelta, UsageOutcome, UsageReconcileReader,
    UsageRepo, UsageSnapshot, UsageSnapshotRepo,
};

/// A `tenant_usage` row joined with its `tenant_quotas` row.
#[derive(Debug, Clone, Default)]
pub struct QuotaRow {
    pub logical: u64,
    pub reserved: u64,
    pub peak: u64,
    pub level: Level,
    pub reconciled_at: Option<Timestamp>,
    pub plan: Option<PlanName>,
    pub plan_status: Option<PlanStatus>,
    pub plan_limit_bytes: Option<u64>,
    pub synced_at: Option<Timestamp>,
    pub override_bytes: Option<u64>,
    pub override_reason: Option<String>,
    pub entitlement_id: Option<String>,
    pub entitlement_expires_at: Option<Timestamp>,
    pub sync_error: Option<String>,
    pub sync_failures: u32,
    pub operator_plan: Option<PlanName>,
    pub operator_plan_expires_at: Option<Timestamp>,
    /// The `tenant_quotas` row's last change (`None`: before any).
    pub updated_at: Option<Timestamp>,
}

impl QuotaRow {
    pub fn limit(&self) -> Option<u64> {
        self.override_bytes.or(self.plan_limit_bytes)
    }
}

/// A `user_usage` row.
#[derive(Debug, Clone, Default)]
pub struct UserRow {
    pub logical: u64,
    pub reserved: u64,
    pub cap: Option<u64>,
    pub level: Level,
}

#[derive(Debug, Clone, Default)]
pub struct UsageTable {
    pub tenants: BTreeMap<TenantId, QuotaRow>,
    pub users: BTreeMap<(TenantId, SubjectId), UserRow>,
    pub snapshots: BTreeMap<(TenantId, Date), UsageSnapshot>,
}

impl UsageTable {
    /// A reconciled tenant row with `limit` (`None`: unlimited), as a test seeds it.
    pub fn limit_tenant(&mut self, tenant: TenantId, limit: Option<u64>, at: Timestamp) {
        let row = self.tenants.entry(tenant).or_default();
        row.plan_limit_bytes = limit;
        row.reconciled_at.get_or_insert(at);
    }
}

/// `value + delta`, never below zero.
fn shifted(value: u64, delta: i64) -> u64 {
    let moved = i128::from(value) + i128::from(delta);
    u64::try_from(moved.max(0)).unwrap_or(u64::MAX)
}

fn tenant_usage(row: &QuotaRow) -> TenantUsage {
    TenantUsage {
        counters: Counters {
            logical: row.logical,
            reserved: row.reserved,
            limit: row.limit(),
            level: row.level,
        },
        peak: row.peak,
        plan: row.plan.clone(),
        reconciled_at: row.reconciled_at,
    }
}

fn user_counters(row: &UserRow) -> Counters {
    Counters {
        logical: row.logical,
        reserved: row.reserved,
        limit: row.cap,
        level: row.level,
    }
}

/// The refusal of `delta` against `limit`, if it does not fit.
fn refusal(scope: QuotaScope, used: u64, limit: Option<u64>, delta: UsageDelta) -> Option<Refusal> {
    let required = delta.added();
    let limit = limit?;
    (!quota::fits(Some(limit), used, required)).then_some(Refusal {
        scope,
        limit_bytes: limit,
        used_bytes: used,
        required_bytes: required,
    })
}

#[async_trait]
impl UsageRepo for FakeTx {
    async fn init_tenant(
        &mut self,
        tenant: TenantId,
        reconciled: bool,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        if reconciled {
            row.reconciled_at.get_or_insert(at);
        }
        Ok(())
    }

    async fn apply(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        delta: UsageDelta,
        enforce: bool,
        _at: Timestamp,
    ) -> Result<UsageOutcome, AppError> {
        let table = &mut self.state().usage;
        let row = table.tenants.entry(tenant).or_default();
        let enforce = enforce && row.reconciled_at.is_some();
        if enforce
            && let Some(refused) = refusal(
                QuotaScope::Tenant,
                row.logical + row.reserved,
                row.limit(),
                delta,
            )
        {
            return Ok(UsageOutcome::Refused(refused));
        }
        row.logical = shifted(row.logical, delta.logical);
        row.reserved = shifted(row.reserved, delta.reserved);
        row.peak = row.peak.max(row.logical);
        let tenant_after = tenant_usage(row);
        let key = (tenant, subject.clone());
        let increases = delta.logical > 0 || delta.reserved > 0;
        if !increases && !table.users.contains_key(&key) {
            return Ok(UsageOutcome::Applied {
                tenant: tenant_after,
                user: None,
            });
        }
        let user = table.users.entry(key).or_default();
        if enforce
            && let Some(refused) = refusal(
                QuotaScope::User,
                user.logical + user.reserved,
                user.cap,
                delta,
            )
        {
            return Ok(UsageOutcome::Refused(refused));
        }
        user.logical = shifted(user.logical, delta.logical);
        user.reserved = shifted(user.reserved, delta.reserved);
        Ok(UsageOutcome::Applied {
            tenant: tenant_after,
            user: Some(user_counters(user)),
        })
    }

    async fn tenant(&mut self, tenant: TenantId) -> Result<Option<TenantUsage>, AppError> {
        Ok(self.state().usage.tenants.get(&tenant).map(tenant_usage))
    }

    async fn user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
    ) -> Result<Option<Counters>, AppError> {
        let key = (tenant, subject.clone());
        Ok(self.state().usage.users.get(&key).map(user_counters))
    }

    async fn set_tenant_level(&mut self, tenant: TenantId, level: Level) -> Result<(), AppError> {
        if let Some(row) = self.state().usage.tenants.get_mut(&tenant) {
            row.level = level;
        }
        Ok(())
    }

    async fn set_user_level(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        level: Level,
    ) -> Result<(), AppError> {
        let key = (tenant, subject.clone());
        if let Some(row) = self.state().usage.users.get_mut(&key) {
            row.level = level;
        }
        Ok(())
    }
    async fn reconcile_due(
        &mut self,
        due_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<TenantId>, AppError> {
        let tenants = &self.state().usage.tenants;
        let never = tenants
            .iter()
            .filter(|(_, row)| row.reconciled_at.is_none())
            .map(|(id, _)| *id);
        let mut due: Vec<(Timestamp, TenantId)> = tenants
            .iter()
            .filter_map(|(id, row)| row.reconciled_at.map(|at| (at, *id)))
            .filter(|(at, _)| *at <= due_before)
            .collect();
        due.sort();
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(never
            .chain(due.into_iter().take(limit).map(|(_, id)| id))
            .collect())
    }

    async fn reconciled(
        &mut self,
        tenant: TenantId,
        drift: UsageDelta,
        at: Timestamp,
    ) -> Result<TenantUsage, AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        row.logical = shifted(row.logical, drift.logical);
        row.reserved = shifted(row.reserved, drift.reserved);
        row.peak = row.peak.max(row.logical);
        row.reconciled_at = Some(at);
        Ok(tenant_usage(row))
    }

    async fn correct_user(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        drift: UsageDelta,
        _at: Timestamp,
    ) -> Result<Counters, AppError> {
        let key = (tenant, subject.clone());
        let row = self.state().usage.users.entry(key).or_default();
        row.logical = shifted(row.logical, drift.logical);
        row.reserved = shifted(row.reserved, drift.reserved);
        Ok(user_counters(row))
    }

    async fn delete_idle_users(&mut self, tenant: TenantId) -> Result<u64, AppError> {
        let users = &mut self.state().usage.users;
        let before = users.len();
        users.retain(|(t, _), row| {
            *t != tenant || row.logical > 0 || row.reserved > 0 || row.cap.is_some()
        });
        Ok((before - users.len()) as u64)
    }

    async fn reset_peak(&mut self, tenant: TenantId) -> Result<(), AppError> {
        if let Some(row) = self.state().usage.tenants.get_mut(&tenant) {
            row.peak = row.logical;
        }
        Ok(())
    }
}

#[async_trait]
impl QuotaRepo for FakeTx {
    async fn init_tenant(
        &mut self,
        tenant: TenantId,
        initial: &InitialPlan,
        _at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        if row.plan_status.is_none() {
            row.plan.clone_from(&initial.plan);
            row.plan_limit_bytes = initial.limit_bytes;
            row.plan_status = Some(PlanStatus::Fallback);
        }
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId) -> Result<Option<TenantQuota>, AppError> {
        Ok(self
            .state()
            .usage
            .tenants
            .get(&tenant)
            .map(|row| TenantQuota {
                tenant,
                plan: row.plan.clone(),
                plan_status: row.plan_status.unwrap_or(PlanStatus::Fallback),
                plan_limit_bytes: row.plan_limit_bytes,
                synced_at: row.synced_at,
                override_bytes: row.override_bytes,
                override_reason: row.override_reason.clone(),
                entitlement_id: row.entitlement_id.clone(),
                entitlement_expires_at: row.entitlement_expires_at,
                sync_error: row.sync_error.clone(),
                sync_failures: row.sync_failures,
                operator_plan: row.operator_plan.clone(),
                operator_plan_expires_at: row.operator_plan_expires_at,
            }))
    }

    async fn set_cap(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        cap: Option<u64>,
        _by: &SubjectId,
        _at: Timestamp,
    ) -> Result<(), AppError> {
        let key = (tenant, subject.clone());
        self.state().usage.users.entry(key).or_default().cap = cap;
        Ok(())
    }
    async fn sync_due(
        &mut self,
        due_before: Timestamp,
        limit: u32,
    ) -> Result<Vec<TenantId>, AppError> {
        let tenants = &self.state().usage.tenants;
        let mut due: Vec<(bool, Option<Timestamp>, TenantId)> = tenants
            .iter()
            .filter(|(_, row)| {
                let never = row.synced_at.is_none() && row.sync_failures == 0;
                never || row.updated_at.is_none_or(|at| at <= due_before)
            })
            .map(|(id, row)| (row.synced_at.is_some(), row.updated_at, *id))
            .collect();
        due.sort();
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(due.into_iter().take(limit).map(|(_, _, id)| id).collect())
    }

    async fn sync_health(&mut self) -> Result<SyncHealth, AppError> {
        let tenants = &self.state().usage.tenants;
        Ok(SyncHealth {
            tenants: tenants.len() as u64,
            oldest_sync: tenants
                .values()
                .filter_map(|row| row.synced_at.or(row.updated_at))
                .min(),
            unknown_plan: tenants
                .values()
                .filter(|row| row.plan_status == Some(PlanStatus::UnknownPlan))
                .count() as u64,
        })
    }

    async fn record_sync(
        &mut self,
        tenant: TenantId,
        synced: &SyncedPlan,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        row.plan.clone_from(&synced.plan);
        row.plan_status = Some(synced.status);
        row.entitlement_id.clone_from(&synced.entitlement_id);
        row.entitlement_expires_at = synced.entitlement_expires_at;
        row.plan_limit_bytes = synced.limit_bytes;
        row.synced_at = Some(at);
        row.sync_error = None;
        row.sync_failures = 0;
        row.updated_at = Some(at);
        Ok(())
    }

    async fn record_sync_failure(
        &mut self,
        tenant: TenantId,
        error: &str,
        unauthorized: bool,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        row.sync_error = Some(error.to_owned());
        row.sync_failures += 1;
        if unauthorized {
            row.plan_status = Some(PlanStatus::Unauthorized);
        }
        row.updated_at = Some(at);
        Ok(())
    }

    async fn set_plan_limit(
        &mut self,
        tenant: TenantId,
        plan: Option<&PlanName>,
        limit: Option<u64>,
        status: Option<PlanStatus>,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        row.plan = plan.cloned();
        row.plan_limit_bytes = limit;
        if status.is_some() {
            row.plan_status = status;
        }
        row.updated_at = Some(at);
        Ok(())
    }

    async fn set_override(
        &mut self,
        tenant: TenantId,
        value: Option<(u64, &str)>,
        _by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        row.override_bytes = value.map(|(bytes, _)| bytes);
        row.override_reason = value.map(|(_, reason)| reason.to_owned());
        row.updated_at = Some(at);
        Ok(())
    }

    async fn record_operator_plan(
        &mut self,
        tenant: TenantId,
        plan: Option<(&PlanName, Option<Timestamp>)>,
        _by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let row = self.state().usage.tenants.entry(tenant).or_default();
        row.operator_plan = plan.map(|(name, _)| name.clone());
        row.operator_plan_expires_at = plan.and_then(|(_, expires)| expires);
        row.updated_at = Some(at);
        Ok(())
    }
}

#[async_trait]
impl UsageSnapshotRepo for FakeTx {
    async fn latest_day(&mut self, tenant: TenantId) -> Result<Option<Date>, AppError> {
        let snapshots = &self.state().usage.snapshots;
        Ok(snapshots
            .keys()
            .filter(|(t, _)| *t == tenant)
            .map(|(_, day)| *day)
            .max())
    }

    async fn insert(&mut self, snapshot: &UsageSnapshot) -> Result<bool, AppError> {
        let key = (snapshot.tenant, snapshot.day);
        let snapshots = &mut self.state().usage.snapshots;
        if snapshots.contains_key(&key) {
            return Ok(false);
        }
        snapshots.insert(key, snapshot.clone());
        Ok(true)
    }

    async fn prune(&mut self, tenant: TenantId, before: Date) -> Result<u64, AppError> {
        let snapshots = &mut self.state().usage.snapshots;
        let count = snapshots.len();
        snapshots.retain(|(t, day), _| *t != tenant || *day >= before);
        Ok((count - snapshots.len()) as u64)
    }

    async fn list(
        &mut self,
        query: &SnapshotQuery,
    ) -> Result<Vec<(OrgId, UsageSnapshot)>, AppError> {
        let state = self.state();
        let mut rows: Vec<(OrgId, UsageSnapshot)> = state
            .usage
            .snapshots
            .values()
            .filter(|s| query.tenant.is_none_or(|t| t == s.tenant))
            .filter(|s| s.day >= query.from && s.day <= query.to)
            .filter_map(|s| {
                let org = state.tenants.tenants.get(&s.tenant)?.org.clone();
                Some((org, s.clone()))
            })
            .collect();
        rows.sort_by(|a, b| (a.0.as_str(), a.1.day).cmp(&(b.0.as_str(), b.1.day)));
        Ok(rows)
    }
}

/// The counters and recomputed sums of `tenant` in the fake state.
fn measure(state: &FakeState, tenant: TenantId) -> Measurement {
    let mut users: BTreeMap<SubjectId, Measured> = BTreeMap::new();
    for ((t, subject), row) in &state.usage.users {
        if *t == tenant {
            users.entry(subject.clone()).or_default().counted = Figures {
                logical: row.logical,
                reserved: row.reserved,
            };
        }
    }
    let versions = state
        .versions
        .versions
        .values()
        .filter(|v| v.tenant == tenant);
    let mut count = 0;
    for version in versions {
        count += 1;
        let user = users.entry(version.created_by.clone()).or_default();
        user.computed.logical += version.size;
    }
    let open = |u: &&rustdrive_domain::Upload| {
        u.tenant == tenant && matches!(u.state, UploadState::Active | UploadState::Committing)
    };
    for upload in state.uploads.uploads.values().filter(open) {
        let user = users.entry(upload.created_by.clone()).or_default();
        user.computed.reserved += upload.length;
    }
    let counted = state
        .usage
        .tenants
        .get(&tenant)
        .map_or_else(Figures::default, |row| Figures {
            logical: row.logical,
            reserved: row.reserved,
        });
    let computed = users.values().fold(Figures::default(), |sum, m| Figures {
        logical: sum.logical + m.computed.logical,
        reserved: sum.reserved + m.computed.reserved,
    });
    let physical = state
        .blobs
        .blobs
        .values()
        .filter(|b| b.tenant == tenant && b.state == BlobState::Active)
        .map(|b| b.size)
        .sum();
    Measurement {
        tenant: Measured { counted, computed },
        users: users.into_iter().collect(),
        versions: count,
        physical,
    }
}

#[async_trait]
impl UsageReconcileReader for FakeUnitOfWork {
    async fn measure(&self, tenant: TenantId, _timeout: Duration) -> Result<Measurement, AppError> {
        Ok(measure(&self.state().await, tenant))
    }
}
