//! The plan sync (quotas Q5, Q6): the `quotas.plan_sync` singleton of each shard and the
//! per-tenant `quotas.plan_sync_tenant` job (a new tenant, a refresh request).
//!
//! For one tenant the sync asks the [`EntitlementDirectory`] for its organization's grants
//! (outside any transaction, bounded by `quotas.sync_timeout_ms`), then in one gated
//! transaction stores the resolved plan ([`super::resolve`]), writes `quota.plan_changed`
//! (hidden, audited) when the plan or its limit changed, and recomputes the tenant's level.
//! When the directory fails, the cached plan and its entitlement stay (fail open): only the
//! failure is recorded, and the cached plan's limit is re-read from the plan table, so a
//! configuration change applies within one interval even while Pyloros is unreachable. A
//! tenant this shard does not hold `active` is skipped. No request path ever waits on it.
//!
//! The singleton ticks every [`PlanSync::TICK`] and syncs the tenants that are due: never
//! synced first, then those whose row last changed one interval ago, a share of the shard's
//! tenants per tick, so a pass is spread over the interval; at most `quotas.sync_concurrency`
//! lookups run at a time.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    EventKind, NewEvent, OrgId, PlanName, PlanStatus, SubjectId, TenantId, Timestamp,
};
use time::format_description::well_known::Rfc3339;

use super::{Meter, QuotaSettings, metrics, reevaluate, resolve};
use crate::error::AppError;
use crate::jobs::{JobError, JobHandler, SingletonTask};
use crate::ports::job_queue::Job;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{
    Clock, DirectoryError, Entitlement, EntitlementDirectory, SyncedPlan, TenantQuota,
};
use crate::uow::{Tx, UnitOfWork};

/// `quotas.*` as the sync reads them (Q20).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncSettings {
    /// The product whose entitlements name plans (`quotas.product_key`).
    pub product_key: String,
    /// How often each tenant is synced (`quotas.sync_interval_seconds`).
    pub interval: Duration,
    /// Lookups at a time (`quotas.sync_concurrency`).
    pub concurrency: usize,
    /// One lookup's timeout (`quotas.sync_timeout_ms`).
    pub timeout: Duration,
    /// Sync age past which the pass logs a warning (`quotas.sync_stale_alert_seconds`).
    pub stale_after: Duration,
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            product_key: "rustdrive".into(),
            interval: Duration::from_mins(15),
            concurrency: 4,
            timeout: Duration::from_secs(5),
            stale_after: Duration::from_hours(1),
        }
    }
}

/// What one tenant's sync did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncOutcome {
    /// The directory answered; `changed`: the plan or its limit moved.
    Synced { changed: bool },
    /// The directory failed; the cached plan stands.
    Failed(DirectoryError),
    /// The shard does not hold the tenant `active` (or it is gone).
    Skipped,
}

/// Why a plan changed, in the `quota.plan_changed` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeReason {
    /// A sync resolved the directory's grants.
    Sync,
    /// The cached plan's limit was re-read from the plan table (no directory answer).
    Configuration,
    /// An operator recorded a plan.
    Operator,
}

impl ChangeReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Configuration => "configuration",
            Self::Operator => "operator",
        }
    }
}

/// A failed lookup, once its transaction committed.
fn report_failure(tenant: TenantId, error: &DirectoryError) {
    metrics::record_sync_failure(error);
    tracing::warn!(%tenant, %error, "plan sync failed; the cached plan stands");
}

/// The plan sync of one shard: the singleton, and the engine of the per-tenant job.
#[derive(Debug)]
pub struct PlanSync {
    uow: Arc<dyn UnitOfWork>,
    directory: Arc<dyn EntitlementDirectory>,
    clock: Arc<dyn Clock>,
    quotas: QuotaSettings,
    settings: SyncSettings,
}

impl PlanSync {
    /// The singleton's lock name.
    pub const NAME: &'static str = "quotas.plan_sync";
    /// Pause between two ticks; each syncs the tenants due.
    pub const TICK: Duration = Duration::from_mins(1);

    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        directory: Arc<dyn EntitlementDirectory>,
        clock: Arc<dyn Clock>,
        quotas: QuotaSettings,
        settings: SyncSettings,
    ) -> Self {
        Self {
            uow,
            directory,
            clock,
            quotas,
            settings,
        }
    }

    /// Syncs `tenant` now: the directory's answer, or, on failure, the cached plan kept.
    pub async fn sync_tenant(&self, tenant: TenantId) -> Result<SyncOutcome, AppError> {
        let Some(org) = self.org_of(tenant).await? else {
            return Ok(SyncOutcome::Skipped);
        };
        let answer = self.lookup(&org).await;
        let now = self.clock.now();
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(SyncOutcome::Skipped);
        }
        let current = tx.quotas().get(tenant).await?;
        let current = current.as_ref();
        let outcome = match answer {
            Ok(grants) => {
                self.store(tx.as_mut(), (tenant, &org), current, &grants, now)
                    .await?
            }
            Err(error) => {
                self.keep(tx.as_mut(), tenant, current, &error, now).await?;
                SyncOutcome::Failed(error)
            }
        };
        tx.commit().await?;
        if let SyncOutcome::Failed(error) = &outcome {
            report_failure(tenant, error);
        }
        Ok(outcome)
    }

    /// A lookup that answered: the plan its grants name.
    async fn store(
        &self,
        tx: &mut dyn Tx,
        (tenant, org): (TenantId, &OrgId),
        current: Option<&TenantQuota>,
        grants: &[Entitlement],
        now: Timestamp,
    ) -> Result<SyncOutcome, AppError> {
        let source = self.directory.source();
        let resolved = resolve::resolve(grants, org, &self.quotas, source, now);
        if !resolved.unknown.is_empty() {
            tracing::warn!(%tenant, plans = ?resolved.unknown,
                "the tenant's entitlements name only plans missing from quotas.plans");
        }
        let stored = Stored {
            tenant,
            current,
            reason: ChangeReason::Sync,
            actor: None,
            at: now,
        };
        let changed = store_plan(tx, &self.quotas, stored, &resolved.plan).await?;
        Ok(SyncOutcome::Synced { changed })
    }

    async fn org_of(&self, tenant: TenantId) -> Result<Option<OrgId>, AppError> {
        let mut tx = self.uow.begin().await?;
        let row = tx.tenants().get(tenant).await?;
        tx.rollback().await?;
        Ok(row.map(|t| t.org))
    }

    /// The organization's grants, or why there are none to read.
    async fn lookup(&self, org: &OrgId) -> Result<Vec<Entitlement>, DirectoryError> {
        let read = self
            .directory
            .organization_entitlements(org, &self.settings.product_key);
        tokio::time::timeout(self.settings.timeout, read)
            .await
            .unwrap_or(Err(DirectoryError::Timeout))
    }

    /// A failed lookup: records it, keeps the cached plan, and re-reads its limit from the
    /// plan table (a tenant never synced gets the fallback plan).
    async fn keep(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        current: Option<&TenantQuota>,
        error: &DirectoryError,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let unauthorized = matches!(error, DirectoryError::Unauthorized(_));
        let text: String = error.to_string().chars().take(512).collect();
        tx.quotas()
            .record_sync_failure(tenant, &text, unauthorized, now)
            .await?;
        let Some(target) = self.reread_configuration(current) else {
            return Ok(());
        };
        tx.quotas()
            .set_plan_limit(
                tenant,
                target.plan.as_ref(),
                target.limit_bytes,
                target.status,
                now,
            )
            .await?;
        let stored = Stored {
            tenant,
            current,
            reason: ChangeReason::Configuration,
            actor: None,
            at: now,
        };
        let plan = SyncedPlan {
            plan: target.plan,
            status: target
                .status
                .or(current.map(|q| q.plan_status))
                .unwrap_or(PlanStatus::Fallback),
            entitlement_id: current.and_then(|q| q.entitlement_id.clone()),
            entitlement_expires_at: current.and_then(|q| q.entitlement_expires_at),
            limit_bytes: target.limit_bytes,
        };
        changed(tx, &self.quotas, stored, &plan).await
    }

    /// The cached plan with its limit as configured now, when that differs from the stored
    /// one: no limit without plans, the fallback plan for a tenant never given one, else the
    /// cached plan's configured limit (kept as stored when the plan left the table).
    fn reread_configuration(&self, current: Option<&TenantQuota>) -> Option<Reresolved> {
        let cached = current.and_then(|q| q.plan.clone());
        let target = match &cached {
            _ if !self.quotas.enforced() => Reresolved {
                plan: cached.clone(),
                limit_bytes: None,
                status: None,
            },
            None => {
                let fallback = resolve::fallback(&self.quotas, PlanStatus::Fallback);
                Reresolved {
                    plan: fallback.plan,
                    limit_bytes: fallback.limit_bytes,
                    status: Some(PlanStatus::Fallback),
                }
            }
            Some(plan) => Reresolved {
                limit_bytes: Some(self.quotas.limit_of(plan)?),
                plan: cached.clone(),
                status: None,
            },
        };
        let unchanged = current
            .is_some_and(|q| q.plan == target.plan && q.plan_limit_bytes == target.limit_bytes);
        (!unchanged).then_some(target)
    }

    /// How many tenants a tick syncs: its share of the shard's tenants for the pass to take
    /// one interval, at least one round of lookups.
    pub(crate) fn batch(&self, tenants: u64) -> u32 {
        let ticks = (self.settings.interval.as_secs() / Self::TICK.as_secs()).max(1);
        let share = tenants.div_ceil(ticks);
        let floor = u64::try_from(self.settings.concurrency).unwrap_or(1);
        u32::try_from(share.max(floor)).unwrap_or(u32::MAX)
    }

    /// One tick: syncs the tenants due, at most `concurrency` at a time, then reports the
    /// shard's health. Stops between rounds when the lock is lost.
    async fn pass(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let now = self.clock.now();
        let due = {
            let mut tx = self.uow.begin().await?;
            let health = tx.quotas().sync_health().await?;
            let due_before = now - self.settings.interval;
            let batch = self.batch(health.tenants);
            let due = tx.quotas().sync_due(due_before, batch).await?;
            tx.rollback().await?;
            due
        };
        for round in due.chunks(self.settings.concurrency.max(1)) {
            if !guard.still_held().await {
                return Ok(());
            }
            self.sync_round(round).await;
        }
        self.report().await
    }

    /// Syncs `round` concurrently; a tenant's error is logged and the others go on.
    async fn sync_round(&self, round: &[TenantId]) {
        let syncs = round.iter().map(|tenant| self.sync_tenant(*tenant));
        let results = futures::future::join_all(syncs).await;
        for (tenant, result) in round.iter().zip(results) {
            if let Err(err) = result {
                tracing::warn!(%tenant, error = ?err, "plan sync of a tenant failed");
            }
        }
    }

    /// Sets the staleness and unknown-plan gauges from the shard's rows.
    async fn report(&self) -> Result<(), AppError> {
        let health = self.uow.begin().await?.quotas().sync_health().await?;
        let now = self.clock.now();
        let age = health.oldest_sync.map_or(Duration::ZERO, |at| {
            (now - at).try_into().unwrap_or_default()
        });
        if age > self.settings.stale_after {
            tracing::warn!(age_seconds = age.as_secs(), "a tenant's plan sync is stale");
        }
        metrics::record_sync_health(age, health.unknown_plan);
        Ok(())
    }
}

#[async_trait]
impl SingletonTask for PlanSync {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::TICK
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.pass(guard).await
    }

    fn lock_changed(&self, held: bool) {
        if !held {
            metrics::clear_sync_gauges();
        }
    }
}

/// The `quotas.plan_sync_tenant` job: syncs its tenant now (a new tenant, a refresh). A failed
/// lookup is recorded like the singleton's and completes the job; the singleton retries.
#[derive(Debug)]
pub struct PlanSyncJob {
    sync: Arc<PlanSync>,
}

impl PlanSyncJob {
    pub fn new(sync: Arc<PlanSync>) -> Self {
        Self { sync }
    }
}

#[async_trait]
impl JobHandler for PlanSyncJob {
    fn kind(&self) -> &str {
        super::PLAN_SYNC_TENANT_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        self.sync.sync_tenant(job.tenant).await?;
        Ok(())
    }
}

/// The cached plan and limit re-read from the configuration; `status` replaces the stored
/// one when set.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reresolved {
    plan: Option<PlanName>,
    limit_bytes: Option<u64>,
    status: Option<PlanStatus>,
}

/// The tenant whose plan is stored, its row before, why, and who changed it (`None`: the
/// sync).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stored<'a> {
    pub tenant: TenantId,
    pub current: Option<&'a TenantQuota>,
    pub reason: ChangeReason,
    pub actor: Option<&'a SubjectId>,
    pub at: Timestamp,
}

/// Stores a resolved plan as synced; when the plan or its limit moved, writes
/// `quota.plan_changed` and recomputes the tenant's level. Returns whether it moved.
pub(crate) async fn store_plan(
    tx: &mut dyn Tx,
    quotas: &QuotaSettings,
    stored: Stored<'_>,
    plan: &SyncedPlan,
) -> Result<bool, AppError> {
    tx.quotas()
        .record_sync(stored.tenant, plan, stored.at)
        .await?;
    let moved = stored.current.is_none_or(|q| {
        q.plan != plan.plan
            || q.plan_limit_bytes != plan.limit_bytes
            || q.plan_status != plan.status
    });
    if moved {
        changed(tx, quotas, stored, plan).await?;
    }
    Ok(moved)
}

/// `quota.plan_changed` (hidden, audited) and the level it moves.
pub(crate) async fn changed(
    tx: &mut dyn Tx,
    quotas: &QuotaSettings,
    stored: Stored<'_>,
    plan: &SyncedPlan,
) -> Result<(), AppError> {
    let name = |p: Option<&PlanName>| p.map(|p| p.as_str().to_owned());
    let expires = plan
        .entitlement_expires_at
        .and_then(|at| at.format(&Rfc3339).ok());
    let before = stored.current;
    let actor = stored.actor.cloned();
    let event = NewEvent::new(stored.tenant, EventKind::QuotaPlanChanged, actor)
        .field("previousPlan", name(before.and_then(|q| q.plan.as_ref())))
        .field("plan", name(plan.plan.as_ref()))
        .field(
            "previousLimitBytes",
            before.and_then(|q| q.plan_limit_bytes),
        )
        .field("limitBytes", plan.limit_bytes)
        .field("status", plan.status.as_str())
        .field("entitlementId", plan.entitlement_id.clone())
        .field("expiresAt", expires)
        .field("reason", stored.reason.as_str());
    tx.events().append(&event).await?;
    let meter = Meter::new(&quotas.levels, stored.actor, stored.at);
    reevaluate(tx, meter, stored.tenant, None).await
}
