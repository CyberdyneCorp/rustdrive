//! The `audit.anchor` job (task 4.2; decisions C12, C13 and C20): one step of one checkpoint's
//! anchor per run, driven by the anchor's state in `audit_anchors`.
//!
//! - `pending`: reserve the estimate (the gateway's price plus `arweave.price_margin_percent`)
//!   from the tenant's credits, upload `{tenant, seq, headHash, signature, kmsKeyId, at}`
//!   ([`crate::audit::anchors`]) and record the item as `submitted`, queueing the first poll. A
//!   tenant without enough credits gets `skipped_no_credits` (with the time in `submitted_at`)
//!   and nothing is uploaded; the scan tries again an interval later. The reservation is recorded in the anchor's `cost` before
//!   the upload, so a retried attempt never reserves twice; a zero estimate reserves nothing,
//!   and an anchor that cost nothing is never settled or refunded.
//! - `submitted`: ask the gateway once. At `arweave.confirmations` the anchor is `confirmed` and
//!   the reservation settled; past `arweave.confirm_window_hours` after the submission it is
//!   `failed` and refunded; otherwise the next poll is queued `arweave.poll_interval_seconds`
//!   later. An unreachable gateway counts as "not confirmed yet".
//! - anything else: nothing to do.
//!
//! An upload that still fails at the job's last attempt fails the anchor and refunds it.

use async_trait::async_trait;
use rustdrive_domain::{AnchorState, AuditAnchor, TenantId, Timestamp, Winston};

use super::{AnchorPorts, anchor_job, credit_ref};
use crate::audit::anchors::{anchor_body, anchor_tags};
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler};
use crate::ports::arweave::{DataItem, ItemData, ItemStatus, Submission};
use crate::ports::audit_log::Checkpoint;
use crate::ports::job_queue::Job;
use crate::uow::Tx;

/// The `audit.anchor` handler.
#[derive(Debug)]
pub struct AnchorJob {
    ports: AnchorPorts,
}

/// What one poll concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Poll {
    Confirmed,
    Failed,
    Wait,
}

impl AnchorJob {
    pub fn new(ports: AnchorPorts) -> Self {
        Self { ports }
    }

    async fn step(&self, tenant: TenantId, seq: i64, last_attempt: bool) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let anchor = tx.audit_anchors().get_for_update(tenant, seq).await?;
        tx.rollback().await?;
        match anchor {
            Some(a) if a.state == AnchorState::Pending => self.submit(a, last_attempt).await,
            Some(a) if a.state == AnchorState::Submitted => self.poll(a).await,
            _ => Ok(()),
        }
    }

    async fn submit(&self, anchor: AuditAnchor, last_attempt: bool) -> Result<(), AppError> {
        let (tenant, seq) = (anchor.tenant, anchor.checkpoint_seq);
        let arweave = self.ports.arweave()?;
        let Some(checkpoint) = self.checkpoint(tenant, seq).await? else {
            // Checkpoints are append-only: one that is gone cannot be anchored.
            return self.fail(tenant, seq).await;
        };
        let body = anchor_body(&checkpoint)?;
        let price = arweave.price(body.len() as u64).await?;
        let estimate = price.with_margin(self.ports.settings.price_margin_percent);
        if !self.reserve(tenant, seq, estimate).await? {
            return Ok(());
        }
        let item = DataItem {
            tags: anchor_tags(tenant, seq),
            data: ItemData::Bytes(body),
        };
        match arweave.submit(vec![item]).await {
            Ok(submission) => self.submitted(tenant, seq, submission).await,
            Err(_) if last_attempt => self.fail(tenant, seq).await,
            Err(err) => Err(err),
        }
    }

    /// The checkpoint `seq` of `tenant`, from the audit log.
    async fn checkpoint(&self, tenant: TenantId, seq: i64) -> Result<Option<Checkpoint>, AppError> {
        let from = self.ports.audit.checkpoints(tenant, seq).await?;
        Ok(from.into_iter().find(|c| c.seq == seq))
    }

    /// Reserves `estimate` for a pending anchor that has no reservation yet. `false` when the
    /// anchor is no longer pending or the tenant lacks the credits (then it is skipped).
    async fn reserve(
        &self,
        tenant: TenantId,
        seq: i64,
        estimate: Winston,
    ) -> Result<bool, AppError> {
        let now = self.ports.clock.now();
        let mut tx = self.ports.uow.begin().await?;
        let Some(mut anchor) = pending(&mut *tx, tenant, seq).await? else {
            return Ok(false);
        };
        if anchor.cost != Winston::ZERO || estimate == Winston::ZERO {
            return Ok(true);
        }
        let reference = credit_ref(tenant, seq);
        match tx
            .credits()
            .reserve(tenant, estimate, reference, None, now)
            .await
        {
            Ok(_) => {
                anchor.cost = estimate;
                tx.audit_anchors().update(&anchor).await?;
                tx.commit().await?;
                Ok(true)
            }
            Err(err) if err.code() == ErrorCode::InsufficientCredits => {
                // A fresh transaction: the failed reservation may have aborted this one.
                drop(tx);
                self.skip(tenant, seq).await?;
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    /// Skips a pending anchor; `submitted_at` records when, so the scan retries it an interval
    /// later.
    async fn skip(&self, tenant: TenantId, seq: i64) -> Result<(), AppError> {
        let now = self.ports.clock.now();
        let mut tx = self.ports.uow.begin().await?;
        if let Some(mut anchor) = pending(&mut *tx, tenant, seq).await? {
            anchor.state = AnchorState::SkippedNoCredits;
            anchor.submitted_at = Some(now);
            tx.audit_anchors().update(&anchor).await?;
        }
        tx.commit().await
    }

    async fn submitted(
        &self,
        tenant: TenantId,
        seq: i64,
        submission: Submission,
    ) -> Result<(), AppError> {
        let item = submission
            .item_ids
            .first()
            .cloned()
            .ok_or_else(|| AppError::internal("the gateway returned no item ID"))?;
        let now = self.ports.clock.now();
        let mut tx = self.ports.uow.begin().await?;
        let Some(mut anchor) = pending(&mut *tx, tenant, seq).await? else {
            return Ok(());
        };
        anchor.state = AnchorState::Submitted;
        anchor.item_id = Some(item);
        anchor.bundle_tx = submission.bundle_tx;
        anchor.submitted_at = Some(now);
        tx.audit_anchors().update(&anchor).await?;
        self.next_poll(&mut *tx, &anchor, now).await?;
        tx.commit().await
    }

    async fn poll(&self, anchor: AuditAnchor) -> Result<(), AppError> {
        let (tenant, seq) = (anchor.tenant, anchor.checkpoint_seq);
        let arweave = self.ports.arweave()?;
        let submission = Submission {
            item_ids: anchor.item_id.iter().cloned().collect(),
            bundle_tx: anchor.bundle_tx.clone(),
        };
        let status = arweave.status(&submission).await.ok();
        let now = self.ports.clock.now();
        let submitted_at = anchor.submitted_at.unwrap_or(now);
        let poll = self.decide(status, submitted_at, now);
        let mut tx = self.ports.uow.begin().await?;
        let locked = tx.audit_anchors().get_for_update(tenant, seq).await?;
        let Some(mut anchor) = locked.filter(|a| a.state == AnchorState::Submitted) else {
            return Ok(());
        };
        match poll {
            Poll::Confirmed => {
                anchor.state = AnchorState::Confirmed;
                anchor.confirmed_at = Some(now);
                tx.audit_anchors().update(&anchor).await?;
                if anchor.cost != Winston::ZERO {
                    tx.credits()
                        .settle(tenant, credit_ref(tenant, seq), now)
                        .await?;
                }
            }
            Poll::Failed => end_failed(&mut *tx, anchor, now).await?,
            Poll::Wait => self.next_poll(&mut *tx, &anchor, now).await?,
        }
        tx.commit().await
    }

    fn decide(&self, status: Option<ItemStatus>, submitted_at: Timestamp, now: Timestamp) -> Poll {
        let settings = &self.ports.settings;
        let seen = match status {
            Some(ItemStatus::Confirmed { confirmations }) => confirmations,
            _ => 0,
        };
        if seen >= settings.confirmations {
            Poll::Confirmed
        } else if now - submitted_at >= settings.confirm_window {
            Poll::Failed
        } else {
            Poll::Wait
        }
    }

    async fn next_poll(
        &self,
        tx: &mut dyn Tx,
        anchor: &AuditAnchor,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let run_at = now + self.ports.settings.poll_interval;
        let id = self.ports.ids.next();
        let job = anchor_job(id, anchor.tenant, anchor.checkpoint_seq, run_at, false);
        tx.jobs().enqueue(&job).await?;
        Ok(())
    }

    /// Fails an anchor still in flight and refunds its reservation.
    async fn fail(&self, tenant: TenantId, seq: i64) -> Result<(), AppError> {
        let now = self.ports.clock.now();
        let mut tx = self.ports.uow.begin().await?;
        let locked = tx.audit_anchors().get_for_update(tenant, seq).await?;
        let in_flight =
            |a: &AuditAnchor| matches!(a.state, AnchorState::Pending | AnchorState::Submitted);
        if let Some(anchor) = locked.filter(in_flight) {
            end_failed(&mut *tx, anchor, now).await?;
        }
        tx.commit().await
    }
}

/// The pending anchor of checkpoint `seq`, locked; `None` once it moved on.
async fn pending(
    tx: &mut dyn Tx,
    tenant: TenantId,
    seq: i64,
) -> Result<Option<AuditAnchor>, AppError> {
    let anchor = tx.audit_anchors().get_for_update(tenant, seq).await?;
    Ok(anchor.filter(|a| a.state == AnchorState::Pending))
}

async fn end_failed(
    tx: &mut dyn Tx,
    mut anchor: AuditAnchor,
    now: Timestamp,
) -> Result<(), AppError> {
    anchor.state = AnchorState::Failed;
    // One that failed before its upload records when it failed: the scan's interval runs from
    // there.
    anchor.submitted_at.get_or_insert(now);
    tx.audit_anchors().update(&anchor).await?;
    if anchor.cost != Winston::ZERO {
        let reference = credit_ref(anchor.tenant, anchor.checkpoint_seq);
        tx.credits().refund(anchor.tenant, reference, now).await?;
    }
    Ok(())
}

#[async_trait]
impl JobHandler for AnchorJob {
    fn kind(&self) -> &str {
        super::ANCHOR_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let seq = super::job_seq(job)
            .ok_or_else(|| JobError::permanent("the payload names no checkpoint sequence"))?;
        let last_attempt = job.attempts >= job.max_attempts;
        self.step(job.tenant, seq, last_attempt).await?;
        Ok(())
    }
}
