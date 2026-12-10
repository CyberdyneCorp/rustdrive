//! The `audit.anchor_scan` singleton (task 4.2; decision C13).
//!
//! Every minute, for each tenant with anchoring enabled, it looks at the tenant's newest anchor
//! (locked) and its newest signed checkpoint:
//!
//! - no anchor yet: anchor the newest checkpoint;
//! - the newest anchor is `pending`: queue its job again (its deduplication key makes that a
//!   no-op while one is queued or running, and revives an anchor whose job died);
//! - it is `submitted`: its polls are running, unless no `audit.anchor` job of its checkpoint is
//!   queued or running any more (the poll chain dead-lettered): then queue a poll again;
//! - otherwise, once `interval_minutes` have passed since the anchor's own time (its upload, or
//!   when it was skipped or failed: `submitted_at`, else `confirmed_at`, else the time its
//!   checkpoint was signed): anchor a newer checkpoint if there is one, or retry a
//!   `skipped_no_credits` anchor of the same checkpoint.
//!
//! So a tenant gets at most one anchor per interval, of its newest checkpoint, and a tenant
//! without credits one attempt per interval. A `failed` anchor is not retried: the next
//! checkpoint is anchored instead (its credits were refunded under the failed checkpoint's
//! reference, which a reservation cannot reuse).

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{AnchorState, AnchoringSettings, AuditAnchor, TenantId, Timestamp, Winston};

use super::{ANCHOR_KIND, AnchorPorts, SCAN_NAME, anchor_job, job_seq};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::job_queue::JobState;
use crate::ports::page::PageRequest;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::Tx;

/// Pause between two scans.
pub const SCAN_INTERVAL: Duration = Duration::from_mins(1);

/// What the scan does for one tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    Nothing,
    /// Record a new pending anchor of this checkpoint and queue its job now.
    Anchor(i64),
    /// Queue the job of this pending anchor again.
    Resume(i64),
    /// Queue a poll of this submitted anchor if no job of its checkpoint is queued or running.
    Revive(i64),
    /// Make this skipped anchor pending again and queue its job now.
    Retry(i64),
}

/// Decides what to do for a tenant whose newest anchor is `newest` (made at `anchored_at`, see
/// [`anchor_time`]) and whose newest checkpoint is `checkpoint`.
pub fn plan(
    newest: Option<&AuditAnchor>,
    checkpoint: i64,
    anchored_at: Option<Timestamp>,
    now: Timestamp,
    interval: Duration,
) -> Plan {
    let Some(anchor) = newest else {
        return Plan::Anchor(checkpoint);
    };
    let seq = anchor.checkpoint_seq;
    match anchor.state {
        AnchorState::Pending => return Plan::Resume(seq),
        AnchorState::Submitted => return Plan::Revive(seq),
        _ => {}
    }
    let due = anchored_at.is_none_or(|at| now - at >= interval);
    if !due {
        Plan::Nothing
    } else if checkpoint > seq {
        Plan::Anchor(checkpoint)
    } else if anchor.state == AnchorState::SkippedNoCredits {
        Plan::Retry(seq)
    } else {
        Plan::Nothing
    }
}

/// When `anchor` was made: uploaded, skipped or failed (`submitted_at`), or else confirmed.
/// `None` for an anchor that records neither.
pub fn anchor_time(anchor: &AuditAnchor) -> Option<Timestamp> {
    anchor.submitted_at.or(anchor.confirmed_at)
}

/// The `audit.anchor_scan` singleton.
#[derive(Debug)]
pub struct AnchorScan {
    ports: AnchorPorts,
}

impl AnchorScan {
    pub fn new(ports: AnchorPorts) -> Self {
        Self { ports }
    }

    async fn enabled(&self) -> Result<Vec<AnchoringSettings>, AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let enabled = tx.anchoring_settings().enabled().await?;
        tx.rollback().await?;
        Ok(enabled)
    }

    /// Plans and applies one tenant's step in one transaction, unless the shard no longer
    /// holds the tenant `active` (phase 8, T5).
    async fn scan(&self, settings: &AnchoringSettings) -> Result<(), AppError> {
        let tenant = settings.tenant;
        let mut tx = self.ports.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(());
        }
        let Some(checkpoint) = tx.audit_anchors().newest_checkpoint(tenant).await? else {
            return Ok(());
        };
        let newest = match tx.audit_anchors().newest(tenant).await? {
            Some(a) => {
                tx.audit_anchors()
                    .get_for_update(tenant, a.checkpoint_seq)
                    .await?
            }
            None => None,
        };
        let anchored_at = match &newest {
            Some(a) => self.anchored_at(a).await?,
            None => None,
        };
        let interval = Duration::from_secs(u64::from(settings.interval_minutes) * 60);
        let now = self.ports.clock.now();
        let step = plan(newest.as_ref(), checkpoint, anchored_at, now, interval);
        self.apply(&mut *tx, tenant, step).await?;
        tx.commit().await
    }

    /// The anchor's own time; for an anchor that records none, when its checkpoint was signed
    /// (`None` if that is gone too).
    async fn anchored_at(&self, anchor: &AuditAnchor) -> Result<Option<Timestamp>, AppError> {
        if let Some(at) = anchor_time(anchor) {
            return Ok(Some(at));
        }
        let (tenant, seq) = (anchor.tenant, anchor.checkpoint_seq);
        let from = self.ports.audit.checkpoints(tenant, seq).await?;
        Ok(from.into_iter().find(|c| c.seq == seq).map(|c| c.at))
    }

    async fn apply(&self, tx: &mut dyn Tx, tenant: TenantId, step: Plan) -> Result<(), AppError> {
        let seq = match step {
            Plan::Nothing => return Ok(()),
            Plan::Anchor(seq) => {
                tx.audit_anchors().insert(&pending(tenant, seq)).await?;
                seq
            }
            Plan::Resume(seq) => seq,
            Plan::Revive(seq) => {
                if job_in_flight(tx, tenant, seq).await? {
                    return Ok(());
                }
                seq
            }
            Plan::Retry(seq) => {
                tx.audit_anchors().update(&pending(tenant, seq)).await?;
                seq
            }
        };
        let now = self.ports.clock.now();
        let job = anchor_job(self.ports.ids.next(), tenant, seq, now, true);
        tx.jobs().enqueue(&job).await?;
        Ok(())
    }
}

/// Whether an `audit.anchor` job of checkpoint `seq` is running or queued. Running jobs are
/// read first: a poll that finishes between the two reads has queued its successor by then.
async fn job_in_flight(tx: &mut dyn Tx, tenant: TenantId, seq: i64) -> Result<bool, AppError> {
    for state in [JobState::Running, JobState::Queued] {
        let mut page = PageRequest::first(PageRequest::MAX_LIMIT);
        loop {
            let jobs = tx
                .jobs()
                .list(tenant, state, Some(ANCHOR_KIND), &page)
                .await?;
            if jobs.items.iter().any(|j| job_seq(j) == Some(seq)) {
                return Ok(true);
            }
            let Some(next) = jobs.next else { break };
            page = PageRequest::after(next, PageRequest::MAX_LIMIT);
        }
    }
    Ok(false)
}

/// A fresh pending anchor: no reservation, no item.
fn pending(tenant: TenantId, seq: i64) -> AuditAnchor {
    AuditAnchor {
        tenant,
        checkpoint_seq: seq,
        state: AnchorState::Pending,
        item_id: None,
        bundle_tx: None,
        cost: Winston::ZERO,
        submitted_at: None,
        confirmed_at: None,
    }
}

#[async_trait]
impl SingletonTask for AnchorScan {
    fn name(&self) -> &str {
        SCAN_NAME
    }

    fn interval(&self) -> Duration {
        SCAN_INTERVAL
    }

    /// Scans every enabled tenant; one tenant's failure does not stop the others, and the
    /// first one is returned at the end.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        if self.ports.arweave.is_none() {
            return Ok(());
        }
        let mut first_error = None;
        for settings in self.enabled().await? {
            if !guard.still_held().await {
                break;
            }
            if let Err(err) = self.scan(&settings).await {
                first_error.get_or_insert(err);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}
