//! What `rustdrive admin quota ...` and `rustdrive admin usage snapshots` do (quotas Q4, Q7,
//! Q17). Operators act through the database, as `operator:cli` in the audit log; no REST
//! endpoint changes a plan or an override. An unknown organization is `not_found`.

use rustdrive_domain::{
    EventKind, JobId, NewEvent, OrgId, PlanName, PlanStatus, SubjectId, TenantId, Timestamp,
};
use serde_json::json;

use super::operator_plans::recorded_grant;
use super::sync::{ChangeReason, Stored, changed};
use super::{Meter, QuotaSettings, plan_sync_job, reevaluate, resolve};
use crate::error::AppError;
use crate::ports::{SnapshotQuery, TenantQuota, TenantUsage, UsageSnapshot};
use crate::uow::{Tx, UnitOfWork};

/// A tenant's plan cache and counters, for `quota status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaStatus {
    pub tenant: TenantId,
    pub quota: Option<TenantQuota>,
    pub usage: Option<TenantUsage>,
}

/// A plan an operator records (`quota plan`): `None` clears the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPlan {
    pub plan: PlanName,
    pub expires_at: Option<Timestamp>,
}

/// The tenant of `org`, in `tx`.
async fn tenant_of(tx: &mut dyn Tx, org: &OrgId) -> Result<TenantId, AppError> {
    let tenant = tx.tenants().find_by_org(org).await?;
    Ok(tenant.ok_or_else(AppError::not_found)?.id)
}

/// Records (or clears) `org`'s plan and resolves it at once, as the next sync would: the
/// tenant is on the plan (or the fallback plan, when it expired or is not configured) when
/// this returns. Audited as `quota.plan_changed` with `actor`, whether or not it moved.
pub async fn record_plan(
    uow: &dyn UnitOfWork,
    quotas: &QuotaSettings,
    (org, recorded): (&OrgId, Option<&RecordedPlan>),
    actor: &SubjectId,
    now: Timestamp,
) -> Result<TenantQuota, AppError> {
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    let current = tx.quotas().get(tenant).await?;
    let record = recorded.map(|r| (&r.plan, r.expires_at));
    tx.quotas()
        .record_operator_plan(tenant, record, actor, now)
        .await?;
    let grants: Vec<_> = recorded
        .map(|r| recorded_grant(org, &r.plan, r.expires_at))
        .into_iter()
        .collect();
    let resolved = resolve::resolve(&grants, org, quotas, PlanStatus::Operator, now);
    tx.quotas().record_sync(tenant, &resolved.plan, now).await?;
    let stored = Stored {
        tenant,
        current: current.as_ref(),
        reason: ChangeReason::Operator,
        actor: Some(actor),
        at: now,
    };
    changed(tx.as_mut(), quotas, stored, &resolved.plan).await?;
    let after = tx.quotas().get(tenant).await?;
    tx.commit().await?;
    after.ok_or_else(|| AppError::internal("the tenant's quota row is missing"))
}

/// An override change (`quota override`): `bytes` set, or `None` to clear; either way with
/// the operator's `reason`, kept on the event (and on the row while set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverrideChange<'a> {
    pub bytes: Option<u64>,
    pub reason: &'a str,
}

/// Sets or clears `org`'s limit override, audited as `quota.override_set` with its reason,
/// and recomputes the tenant's level.
pub async fn set_override(
    uow: &dyn UnitOfWork,
    quotas: &QuotaSettings,
    (org, change): (&OrgId, OverrideChange<'_>),
    actor: &SubjectId,
    now: Timestamp,
) -> Result<TenantQuota, AppError> {
    let reason = change.reason.trim();
    if reason.is_empty() || reason.chars().count() > 512 {
        return Err(AppError::invalid("the reason is 1 to 512 characters"));
    }
    if change
        .bytes
        .is_some_and(|bytes| i64::try_from(bytes).is_err())
    {
        return Err(AppError::invalid("the override is too large"));
    }
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    let before = tx.quotas().get(tenant).await?;
    let value = change.bytes.map(|bytes| (bytes, reason));
    tx.quotas().set_override(tenant, value, actor, now).await?;
    let old = before.as_ref().and_then(|q| q.override_bytes);
    let event = NewEvent::new(tenant, EventKind::QuotaOverrideSet, Some(actor.clone()))
        .field("overrideBytes", json!({"old": old, "new": change.bytes}))
        .field("reason", reason);
    tx.events().append(&event).await?;
    let meter = Meter::new(&quotas.levels, Some(actor), now);
    reevaluate(tx.as_mut(), meter, tenant, None).await?;
    let after = tx.quotas().get(tenant).await?;
    tx.commit().await?;
    after.ok_or_else(|| AppError::internal("the tenant's quota row is missing"))
}

/// `org`'s plan cache and counters.
pub async fn status(uow: &dyn UnitOfWork, org: &OrgId) -> Result<QuotaStatus, AppError> {
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    let quota = tx.quotas().get(tenant).await?;
    let usage = tx.usage().tenant(tenant).await?;
    tx.rollback().await?;
    Ok(QuotaStatus {
        tenant,
        quota,
        usage,
    })
}

/// Queues `org`'s plan sync now (`quota sync`); a sync already queued is reused. Returns the
/// job.
pub async fn request_sync(
    uow: &dyn UnitOfWork,
    org: &OrgId,
    job: JobId,
    now: Timestamp,
) -> Result<JobId, AppError> {
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    let queued = tx.jobs().enqueue(&plan_sync_job(job, tenant, now)).await?;
    tx.commit().await?;
    Ok(queued)
}

/// The tenant of `org`, for commands that act on it through another service.
pub async fn tenant(uow: &dyn UnitOfWork, org: &OrgId) -> Result<TenantId, AppError> {
    let mut tx = uow.begin().await?;
    let tenant = tenant_of(tx.as_mut(), org).await?;
    tx.rollback().await?;
    Ok(tenant)
}

/// Daily snapshots of `org` (or, with `None`, of every tenant the shard holds) between `from`
/// and `to`, with each tenant's organization.
pub async fn snapshots(
    uow: &dyn UnitOfWork,
    org: Option<&OrgId>,
    (from, to): (time::Date, time::Date),
) -> Result<Vec<(OrgId, UsageSnapshot)>, AppError> {
    if from > to {
        return Err(AppError::invalid("--from is after --to"));
    }
    let mut tx = uow.begin().await?;
    let tenant = match org {
        Some(org) => Some(tenant_of(tx.as_mut(), org).await?),
        None => None,
    };
    let query = SnapshotQuery { tenant, from, to };
    let rows = tx.usage_snapshots().list(&query).await?;
    tx.rollback().await?;
    Ok(rows)
}
