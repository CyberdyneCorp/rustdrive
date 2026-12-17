//! Storage accounting (quotas Q8–Q13): the one place that changes the usage counters, refuses
//! with `quota_exceeded` and writes the level events.
//!
//! | Function | When | Checked |
//! | --- | --- | --- |
//! | [`charge`] | a version is inserted (upload commit, copy, version restore, file-request upload) | yes: `quota_exceeded` refuses |
//! | [`charge_unchecked`] | the safe-save merge, whose net change is never positive | no |
//! | [`reserve`] | a resumable session is created with its declared length | yes |
//! | [`settle`] | a reserved session commits: its bytes are stored, its reservation ends | no: what was reserved may be stored |
//! | [`unreserve`] / [`rereserve`] | a session ends without committing / a compensation puts a committed one back | no |
//! | [`release`] | versions are deleted (version delete, permanent delete, empty trash, purge, merge) | no |
//! | [`precheck`] | before a known-length body is read (advisory, Q11) | yes, without changing anything |
//!
//! The worker side (group 3 of the change) lives beside it: [`sync`] (`quotas.plan_sync` and
//! the `quotas.plan_sync_tenant` job, over an [`crate::ports::EntitlementDirectory`]:
//! Pyloros' or [`OperatorPlans`]), [`resolve`] (which grant names the plan), [`reconcile`]
//! (`usage.reconcile`: drift correction and daily snapshots), [`operator`] (the
//! `rustdrive admin quota|usage` commands) and [`metrics`].
//!
//! Each changes the counters in the caller's transaction ([`UsageRepo::apply`]: the tenant row,
//! then the user row), then, with a [`Meter`] carrying the level policy, recomputes the
//! tenant's level and the user's (when they have a cap) from the committed bytes and appends
//! `quota.warning`, `quota.exceeded` or `quota.cleared` when one moved (Q13). A refusal fails
//! the caller's transaction, which then rolls back. Use cases reach the counters through
//! [`crate::content::reference_version`] and [`crate::content::release_versions`], which keep
//! them next to the blob reference counts.
//!
//! [`UsageRepo::apply`]: crate::ports::UsageRepo::apply

pub mod metrics;
pub mod operator;
mod operator_plans;
pub mod reconcile;
pub mod resolve;
mod settings;
#[cfg(test)]
mod site_tests;
pub mod sync;
#[cfg(test)]
mod sync_tests;
mod tenant;
#[cfg(test)]
pub(crate) mod tests;

pub use operator_plans::{OPERATOR_ENTITLEMENT, OperatorPlans};
pub use reconcile::{Drift, ReconcileSettings, UsageReconcile};
pub use settings::{PlanLimits, QuotaSettings};
pub use sync::{PlanSync, PlanSyncJob, SyncOutcome, SyncSettings};
pub use tenant::{PLAN_SYNC_TENANT_KIND, init_tenant, plan_sync_job};

use std::collections::BTreeMap;

use rustdrive_domain::quota::level_event;
use rustdrive_domain::{
    Level, LevelPolicy, NewEvent, QuotaScope, Refusal, SubjectId, TenantId, Timestamp, quota,
};

use crate::error::AppError;
use crate::ports::{Counters, TenantUsage, UsageDelta, UsageOutcome};
use crate::uow::Tx;

/// Who changes usage, and the level policy that decides its events. Without a policy only the
/// counters change: a compensation that undoes what an operation just stored leaves the levels
/// to the tenant's next change.
#[derive(Debug, Clone, Copy)]
pub struct Meter<'a> {
    levels: Option<&'a LevelPolicy>,
    actor: Option<&'a SubjectId>,
    at: Timestamp,
}

impl<'a> Meter<'a> {
    pub fn new(levels: &'a LevelPolicy, actor: Option<&'a SubjectId>, at: Timestamp) -> Self {
        Self {
            levels: Some(levels),
            actor,
            at,
        }
    }

    /// Counters only, no level events.
    pub fn counters_only(at: Timestamp) -> Self {
        Self {
            levels: None,
            actor: None,
            at,
        }
    }

    /// When the change happens.
    pub fn at(&self) -> Timestamp {
        self.at
    }
}

/// `bytes` as a counter delta.
fn delta_of(bytes: u64) -> Result<i64, AppError> {
    i64::try_from(bytes).map_err(|_| AppError::invalid("the size is too large"))
}

/// Adds `bytes` of a new version created by `subject`; `quota_exceeded` (and nothing changed
/// once the caller rolls back) when the tenant's stored plus reserved bytes, or the subject's,
/// would exceed the limit or cap.
pub async fn charge(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: &SubjectId,
    bytes: u64,
) -> Result<(), AppError> {
    let delta = UsageDelta {
        logical: delta_of(bytes)?,
        reserved: 0,
    };
    apply(tx, meter, tenant, subject, delta, true).await
}

/// Like [`charge`], never refused: for the safe-save merge, which releases at least as much.
pub async fn charge_unchecked(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: &SubjectId,
    bytes: u64,
) -> Result<(), AppError> {
    let delta = UsageDelta {
        logical: delta_of(bytes)?,
        reserved: 0,
    };
    apply(tx, meter, tenant, subject, delta, false).await
}

/// Reserves a resumable session's declared `length` for `subject`, refused like [`charge`].
pub async fn reserve(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: &SubjectId,
    length: u64,
) -> Result<(), AppError> {
    let delta = UsageDelta {
        logical: 0,
        reserved: delta_of(length)?,
    };
    apply(tx, meter, tenant, subject, delta, true).await
}

/// A reserved session committed: `creator`'s version of `size` bytes is stored and the
/// reservation of `length` bytes `reserver` took ends. Never refused (Q10).
pub async fn settle(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    (creator, size): (&SubjectId, u64),
    (reserver, length): (&SubjectId, u64),
) -> Result<(), AppError> {
    if creator == reserver {
        let delta = UsageDelta {
            logical: delta_of(size)?,
            reserved: -delta_of(length)?,
        };
        return apply(tx, meter, tenant, creator, delta, false).await;
    }
    // Subject order, as every multi-user change takes the user rows.
    let mut changes = BTreeMap::new();
    changes.insert(creator, (delta_of(size)?, 0));
    changes.insert(reserver, (0, -delta_of(length)?));
    for (subject, (logical, reserved)) in changes {
        let delta = UsageDelta { logical, reserved };
        apply(tx, meter, tenant, subject, delta, false).await?;
    }
    Ok(())
}

/// A reserved session ended without committing (terminated, expired): its `length` bytes are
/// free again.
pub async fn unreserve(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: &SubjectId,
    length: u64,
) -> Result<(), AppError> {
    let delta = UsageDelta {
        logical: 0,
        reserved: -delta_of(length)?,
    };
    apply(tx, meter, tenant, subject, delta, false).await
}

/// A compensation put a committed session back to `committing`: it reserves its `length`
/// again, unchecked (it held the bytes a moment ago).
pub async fn rereserve(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: &SubjectId,
    length: u64,
) -> Result<(), AppError> {
    let delta = UsageDelta {
        logical: 0,
        reserved: delta_of(length)?,
    };
    apply(tx, meter, tenant, subject, delta, false).await
}

/// Deleted versions free their bytes: `sizes` per creator. Never refused.
pub async fn release(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    sizes: &[(SubjectId, u64)],
) -> Result<(), AppError> {
    let mut per_subject: BTreeMap<&SubjectId, u64> = BTreeMap::new();
    for (subject, size) in sizes {
        let total = per_subject.entry(subject).or_default();
        *total = total.saturating_add(*size);
    }
    for (subject, bytes) in per_subject.into_iter().filter(|(_, b)| *b > 0) {
        let delta = UsageDelta {
            logical: -delta_of(bytes)?,
            reserved: 0,
        };
        apply(tx, meter, tenant, subject, delta, false).await?;
    }
    Ok(())
}

/// Refuses early, without changing anything, an operation that would add `bytes` for
/// `subject` past a limit (Q11). Advisory: the commit checks again.
pub async fn precheck(
    tx: &mut dyn Tx,
    tenant: TenantId,
    subject: &SubjectId,
    bytes: u64,
) -> Result<(), AppError> {
    let Some(usage) = tx.usage().tenant(tenant).await? else {
        return Ok(());
    };
    if !usage.enforced() {
        return Ok(());
    }
    refuse_if_over(QuotaScope::Tenant, &usage.counters, bytes)?;
    if let Some(user) = tx.usage().user(tenant, subject).await? {
        refuse_if_over(QuotaScope::User, &user, bytes)?;
    }
    Ok(())
}

/// Recomputes the tenant's level (and `subject`'s, if named) after its limit or a cap changed,
/// writing the level events (Q13): what a plan sync, an override or a cap change calls in its
/// transaction once it wrote the new limit.
pub async fn reevaluate(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: Option<&SubjectId>,
) -> Result<(), AppError> {
    let Some(usage) = tx.usage().tenant(tenant).await? else {
        return Ok(());
    };
    let user = match subject {
        Some(subject) => tx
            .usage()
            .user(tenant, subject)
            .await?
            .map(|u| (subject, u)),
        None => None,
    };
    update_levels(tx, meter, tenant, &usage, user).await
}

fn refuse_if_over(scope: QuotaScope, counters: &Counters, bytes: u64) -> Result<(), AppError> {
    let used = counters.logical.saturating_add(counters.reserved);
    if quota::fits(counters.limit, used, bytes) {
        return Ok(());
    }
    Err(AppError::quota_exceeded(Refusal {
        scope,
        limit_bytes: counters.limit.unwrap_or(0),
        used_bytes: used,
        required_bytes: bytes,
    }))
}

/// Applies `delta` and updates the levels it moved.
async fn apply(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    subject: &SubjectId,
    delta: UsageDelta,
    enforce: bool,
) -> Result<(), AppError> {
    if delta == UsageDelta::default() {
        return Ok(());
    }
    let outcome = tx
        .usage()
        .apply(tenant, subject, delta, enforce, meter.at)
        .await?;
    let (usage, user) = match outcome {
        UsageOutcome::Applied { tenant, user } => (tenant, user),
        UsageOutcome::Refused(refusal) => return Err(AppError::quota_exceeded(refusal)),
    };
    let user = user.map(|counters| (subject, counters));
    update_levels(tx, meter, tenant, &usage, user).await
}

/// The new level of `counters` (committed bytes against the limit), when levels are computed
/// for the scope: a policy, a reconciled tenant and a limit.
fn next_level(meter: Meter<'_>, usage: &TenantUsage, counters: &Counters) -> Option<Level> {
    let levels = meter.levels?;
    let limit = counters.limit.filter(|_| usage.enforced())?;
    let next = levels.next(counters.level, counters.logical, limit);
    (next != counters.level).then_some(next)
}

/// Stores the moved levels of the tenant and the user, with their events.
async fn update_levels(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    usage: &TenantUsage,
    user: Option<(&SubjectId, Counters)>,
) -> Result<(), AppError> {
    if let Some(next) = next_level(meter, usage, &usage.counters) {
        tx.usage().set_tenant_level(tenant, next).await?;
        let moved = LevelMove {
            scope: QuotaScope::Tenant,
            subject: None,
            counters: &usage.counters,
            next,
        };
        append_level_event(tx, meter, tenant, usage, moved).await?;
    }
    let Some((subject, counters)) = user else {
        return Ok(());
    };
    if let Some(next) = next_level(meter, usage, &counters) {
        tx.usage().set_user_level(tenant, subject, next).await?;
        let moved = LevelMove {
            scope: QuotaScope::User,
            subject: Some(subject),
            counters: &counters,
            next,
        };
        append_level_event(tx, meter, tenant, usage, moved).await?;
    }
    Ok(())
}

/// A scope's level moving from its stored level to `next`.
struct LevelMove<'a> {
    scope: QuotaScope,
    subject: Option<&'a SubjectId>,
    counters: &'a Counters,
    next: Level,
}

/// `quota.warning`, `quota.exceeded` or `quota.cleared` for a level that moved, if the move
/// writes one: scope, the user of a user-scope event, the levels and the figures, and the plan
/// of a tenant-scope event (Q13).
async fn append_level_event(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    usage: &TenantUsage,
    moved: LevelMove<'_>,
) -> Result<(), AppError> {
    let previous = moved.counters.level;
    let Some(kind) = level_event(previous, moved.next) else {
        return Ok(());
    };
    let mut event = NewEvent::new(tenant, kind, meter.actor.cloned())
        .field("scope", moved.scope.as_str())
        .field("level", moved.next.percent())
        .field("previousLevel", previous.percent())
        .field("usedBytes", moved.counters.logical)
        .field("limitBytes", moved.counters.limit);
    event = match moved.subject {
        Some(subject) => event.field("subject", subject.as_str()),
        None => event.field("plan", usage.plan.as_ref().map(|p| p.as_str().to_owned())),
    };
    tx.events().append(&event).await?;
    Ok(())
}
