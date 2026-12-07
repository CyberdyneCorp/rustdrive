//! The `audit.anchor_scan` singleton (task 4.2; decision C13).
//!
//! Every minute, for each tenant with anchoring enabled, it looks at the tenant's newest anchor
//! (locked) and its newest signed checkpoint:
//!
//! - no anchor yet: anchor the newest checkpoint;
//! - the newest anchor is `pending`: queue its job again (its deduplication key makes that a
//!   no-op while one is queued or running, and revives an anchor whose job died);
//! - it is `submitted`: its own polls are running; nothing to do;
//! - otherwise, once `interval_minutes` have passed since the anchored checkpoint was signed:
//!   anchor a newer checkpoint if there is one, or retry a `skipped_no_credits` anchor of the
//!   same checkpoint an interval later.
//!
//! So a tenant gets at most one anchor per interval, of its newest checkpoint, and a tenant
//! without credits one attempt per interval. A `failed` anchor is not retried: the next
//! checkpoint is anchored instead (its credits were refunded under the failed checkpoint's
//! reference, which a reservation cannot reuse).

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{AnchorState, AnchoringSettings, AuditAnchor, TenantId, Timestamp, Winston};

use super::{AnchorPorts, SCAN_NAME, anchor_job};
use crate::error::AppError;
use crate::jobs::SingletonTask;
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
    /// Make this skipped anchor pending again and queue its job an interval later.
    Retry(i64),
}

/// Decides what to do for a tenant whose newest anchor is `newest` (signed at `anchored_at`)
/// and whose newest checkpoint is `checkpoint`.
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
        AnchorState::Submitted => return Plan::Nothing,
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

    /// Plans and applies one tenant's step in one transaction.
    async fn scan(&self, settings: &AnchoringSettings) -> Result<(), AppError> {
        let tenant = settings.tenant;
        let mut tx = self.ports.uow.begin().await?;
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
            Some(a) => self.signed_at(tenant, a.checkpoint_seq).await?,
            None => None,
        };
        let interval = Duration::from_secs(u64::from(settings.interval_minutes) * 60);
        let now = self.ports.clock.now();
        let step = plan(newest.as_ref(), checkpoint, anchored_at, now, interval);
        self.apply(&mut *tx, tenant, step, now + interval).await?;
        tx.commit().await
    }

    /// When checkpoint `seq` was signed; `None` if it is gone.
    async fn signed_at(&self, tenant: TenantId, seq: i64) -> Result<Option<Timestamp>, AppError> {
        let from = self.ports.audit.checkpoints(tenant, seq).await?;
        Ok(from.into_iter().find(|c| c.seq == seq).map(|c| c.at))
    }

    async fn apply(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        step: Plan,
        retry_at: Timestamp,
    ) -> Result<(), AppError> {
        let now = self.ports.clock.now();
        let (seq, run_at) = match step {
            Plan::Nothing => return Ok(()),
            Plan::Anchor(seq) => {
                tx.audit_anchors().insert(&pending(tenant, seq)).await?;
                (seq, now)
            }
            Plan::Resume(seq) => (seq, now),
            Plan::Retry(seq) => {
                tx.audit_anchors().update(&pending(tenant, seq)).await?;
                (seq, retry_at)
            }
        };
        let job = anchor_job(self.ports.ids.next(), tenant, seq, run_at, true);
        tx.jobs().enqueue(&job).await?;
        Ok(())
    }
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
