//! `ai.sweep`, a singleton: ends the insights nobody may see any more, and queues the files that
//! wait for the gateway (AI3, AI10, AI15, AI17; deletion paths P34 and P36).
//!
//! Every minute it
//!
//! 1. dates the consents that lapsed because the operator changed the provider or the notice;
//! 2. deletes the insights of organizations that withdrew their consent, or whose consent lapsed
//!    30 days ago;
//! 3. once an hour, deletes the insights of contents that no eligible file holds: deleted for
//!    good, replaced and pruned, or below a confidential folder;
//! 4. while the feature is on, queues the files whose wait is over, and forgets those that may
//!    not be sent any more. Whether the person who asked still has write access is for the job
//!    to find out, just before it would send.
//!
//! Steps 1 to 3 run with the feature off too: switching it off must not keep what a person or
//! an organization ended. One tenant's failure is logged and does not stop the others'.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    AiConsent, BlobId, Insight, InsightOutcome, JobId, LAPSED_CONSENT_GRACE, TenantId, Timestamp,
};

use super::purge::{PURGE_BATCH, PurgeCause, PurgeReport, drop_batch, purged};
use super::standing::{Asked, Purpose, stands, waits_for};
use crate::content::drop_insights;
use crate::error::AppError;
use crate::insights::{AiSettings, metrics};
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{Clock, IdGen};
use crate::uow::{Tx, UnitOfWork};

/// Tenants, contents or files read at a time.
const PAGE: u16 = 200;

#[derive(Debug)]
pub struct AiSweep {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    settings: AiSettings,
    /// When contents without an eligible file are looked for next; `None`: at the next tick.
    next_search: Mutex<Option<Timestamp>>,
}

impl AiSweep {
    /// The singleton's lock name.
    pub const NAME: &'static str = "ai.sweep";
    /// Pause between two passes.
    pub const INTERVAL: Duration = Duration::from_mins(1);
    /// Pause between two searches for contents without an eligible file.
    pub const SEARCH_INTERVAL: Duration = Duration::from_hours(1);

    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        settings: AiSettings,
    ) -> Self {
        Self {
            uow,
            clock,
            ids,
            settings,
            next_search: Mutex::new(None),
        }
    }

    fn set_next_search(&self, at: Option<Timestamp>) {
        *self
            .next_search
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = at;
    }

    fn search_is_due(&self, now: Timestamp) -> bool {
        let next = self
            .next_search
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        next.is_none_or(|at| now >= at)
    }

    /// Step 1. Without a configured provider nobody's consent is compared with anything.
    async fn date_lapses(&self) -> Result<(), AppError> {
        let Some(provider) = &self.settings.provider else {
            return Ok(());
        };
        let mut tx = self.uow.begin().await?;
        let changed = tx
            .ai_consent()
            .mark_lapses(provider, self.clock.now())
            .await?;
        tx.commit().await?;
        if changed > 0 {
            tracing::info!(
                changed,
                "consents to AI processing lapsed or are valid again"
            );
        }
        Ok(())
    }

    /// Step 2.
    async fn purge_expired(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let lapsed_by = self.clock.now() - LAPSED_CONSENT_GRACE;
        let tenants = {
            let mut tx = self.uow.begin().await?;
            tx.ai_consent().expired(lapsed_by, PAGE).await?
        };
        for tenant in tenants {
            while guard.still_held().await {
                let dropped = self.purge_batch(tenant, lapsed_by).await;
                if warned(tenant, dropped) == 0 {
                    break;
                }
            }
        }
        Ok(())
    }

    /// One batch of `tenant`, whose consent may have been given again since it was listed;
    /// returns how many records went.
    async fn purge_batch(&self, tenant: TenantId, lapsed_by: Timestamp) -> Result<u64, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(0);
        }
        let consent = tx.ai_consent().lock(tenant).await?;
        let Some(cause) = consent.and_then(|c| ended(&c, lapsed_by)) else {
            return Ok(0);
        };
        let dropped = drop_batch(tx.as_mut(), tenant, PURGE_BATCH).await?;
        self.commit_purge(tx, (tenant, cause), dropped).await
    }

    async fn commit_purge(
        &self,
        mut tx: Box<dyn Tx>,
        (tenant, cause): (TenantId, PurgeCause),
        dropped: PurgeReport,
    ) -> Result<u64, AppError> {
        if dropped.records > 0 {
            let event = purged(tenant, None, cause, dropped);
            tx.events().append(&event).await?;
            tx.commit().await?;
        }
        Ok(dropped.records)
    }

    /// Step 3 (P36).
    async fn purge_ineligible(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let mut after = None;
        while guard.still_held().await {
            let page = {
                let mut tx = self.uow.begin().await?;
                tx.insights().without_eligible_file(after, PAGE).await?
            };
            for group in page.chunk_by(|a, b| a.0 == b.0) {
                let tenant = group[0].0;
                let sources: Vec<BlobId> = group.iter().map(|(_, source)| *source).collect();
                warned(tenant, self.drop_ineligible(tenant, &sources).await);
            }
            after = page.last().copied();
            if page.len() < usize::from(PAGE) {
                self.set_next_search(Some(self.clock.now() + Self::SEARCH_INTERVAL));
                break;
            }
        }
        Ok(())
    }

    /// A file that became eligible since it was listed loses its insights all the same: they can
    /// be asked for again.
    async fn drop_ineligible(&self, tenant: TenantId, sources: &[BlobId]) -> Result<u64, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(0);
        }
        let dropped = drop_insights(tx.as_mut(), tenant, sources).await?;
        let cause = PurgeCause::NoEligibleFile;
        self.commit_purge(tx, (tenant, cause), PurgeReport::of(&dropped))
            .await
    }

    /// Step 4.
    async fn queue_waiting(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let Some(provider) = self.settings.active_provider() else {
            return Ok(());
        };
        let due = {
            let mut tx = self.uow.begin().await?;
            let now = self.clock.now();
            tx.insights().waiting_due(provider, now, PAGE).await?
        };
        for record in due {
            if !guard.still_held().await {
                break;
            }
            let tenant = record.tenant;
            if let Some(asked) = asked_by(record) {
                warned(tenant, self.queue(&asked).await);
            }
        }
        Ok(())
    }

    /// Queues the job of a file that waited, or forgets it when it may not be sent any more:
    /// nothing was made of it, so there is nothing to audit. A record that was deleted, or
    /// replaced, since it was listed stays that way: it is read again under the lock.
    pub(super) async fn queue(&self, asked: &Asked) -> Result<u64, AppError> {
        let Some(provider) = self.settings.active_provider() else {
            return Ok(0);
        };
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(asked.tenant, false).await? {
            return Ok(0);
        }
        let standing = stands(tx.as_mut(), asked, provider, Purpose::Send).await?;
        if standing.is_none() {
            let insights = tx.insights();
            insights
                .lock_source_for_deletion(asked.tenant, asked.source)
                .await?;
        }
        let record = tx.insights().find(asked.tenant, asked.source).await?;
        if !record.is_some_and(|r| waits_for(&r, asked)) {
            return Ok(0);
        }
        if standing.is_some() {
            let id = JobId::from_uuid(self.ids.next());
            let job = asked.job(id, self.clock.now());
            tx.jobs().enqueue(&job).await?;
        } else {
            drop_insights(tx.as_mut(), asked.tenant, &[asked.source]).await?;
        }
        tx.commit().await?;
        Ok(1)
    }

    async fn count_waiting(&self) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        metrics::set_waiting(tx.insights().count_waiting().await?);
        Ok(())
    }
}

/// Why the insights under `consent` go, if they do.
fn ended(consent: &AiConsent, lapsed_by: Timestamp) -> Option<PurgeCause> {
    if consent.withdrawn.is_some() {
        Some(PurgeCause::Withdrawn)
    } else if consent.lapsed_at.is_some_and(|at| at <= lapsed_by) {
        Some(PurgeCause::Lapsed)
    } else {
        None
    }
}

fn asked_by(record: Insight) -> Option<Asked> {
    match record.outcome {
        InsightOutcome::Waiting { request, .. } => Some(Asked {
            tenant: record.tenant,
            source: record.source,
            request,
        }),
        _ => None,
    }
}

/// What one tenant's step changed; 0 for a failure, which is logged.
fn warned(tenant: TenantId, changed: Result<u64, AppError>) -> u64 {
    changed.unwrap_or_else(|err| {
        tracing::warn!(%tenant, error = %err, "ai.sweep: one organization's insights failed");
        0
    })
}

#[async_trait]
impl SingletonTask for AiSweep {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.date_lapses().await?;
        self.purge_expired(guard).await?;
        if self.search_is_due(self.clock.now()) {
            self.purge_ineligible(guard).await?;
        }
        self.queue_waiting(guard).await?;
        self.count_waiting().await
    }

    /// A node that takes the lock searches at once; one that lost it reports no queue.
    fn lock_changed(&self, _held: bool) {
        self.set_next_search(None);
        metrics::set_waiting(0);
    }
}
