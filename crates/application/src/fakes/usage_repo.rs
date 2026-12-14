//! `UsageRepo` and `QuotaRepo` over the fake state: the counters, caps and plan cache of
//! `tenant_usage`, `user_usage` and `tenant_quotas`, with the Postgres adapter's rules
//! (conditional increases, decreases floored at zero, a missing tenant row created
//! unreconciled).

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    Level, PlanName, PlanStatus, QuotaScope, Refusal, SubjectId, TenantId, Timestamp, quota,
};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::{
    Counters, InitialPlan, QuotaRepo, TenantQuota, TenantUsage, UsageDelta, UsageOutcome, UsageRepo,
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
}
