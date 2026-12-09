//! The `arweave.poll` job (task 3.4; decision C20): tracks one submission until it is confirmed
//! or its window has passed.
//!
//! A job names what the submission paid for, as the credit ledger does (`ref`, `id`). This
//! build polls archives (`arweave_archive`); the anchor and site streams add their own `ref`
//! here and reuse [`decide`]. Each run asks `ArweavePort::status` once, outside any
//! transaction, then in one transaction (the archive locked, still `submitted`):
//!
//! - at `arweave.confirmations` the archive is `confirmed` with the confirmations seen, its
//!   reservation is settled and the audited `arweave.confirmed` event is written;
//! - past `arweave.confirm_window_hours` after submission, if the gateway shows no mined item
//!   (not found, pending, or not reachable), it is `failed` (`not_confirmed`), its reservation
//!   refunded and the audited `arweave.failed` event written. An item mined with fewer
//!   confirmations than the threshold is already permanent and paid for by the wallet: it
//!   keeps waiting, since its confirmations only grow;
//! - otherwise the confirmations seen are recorded and the next poll is queued
//!   `arweave.poll_interval_seconds` later; the job itself succeeds.
//!
//! A gateway that cannot be reached counts as "not confirmed yet", so an outage never fails an
//! upload before its window ends. Time comes from the `Clock` port.

use async_trait::async_trait;
use rustdrive_domain::{
    ArchiveId, ArchiveState, ArweaveArchive, CreditRef, CreditRefKind, EventKind, JobId, NewEvent,
    TenantId, Timestamp,
};
use serde_json::json;
use uuid::Uuid;

use super::upload::{ArchiveJobPorts, after};
use crate::error::AppError;
use crate::jobs::{JobError, JobHandler};
use crate::ports::arweave::{ItemStatus, Submission};
use crate::ports::job_queue::{Job, NewJob};
use crate::publishing::ArweaveSettings;
use crate::uow::Tx;

/// The job kind that tracks one submission's confirmations (archives, anchors, sites).
pub const KIND: &str = "arweave.poll";

/// What one poll concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollDecision {
    /// The threshold is reached, with this many confirmations.
    Confirmed(u32),
    /// The window has passed without confirmation.
    Failed,
    /// Not yet: poll again later; this many confirmations so far.
    Wait(u32),
}

/// Decides from one status answer (`None` when the gateway could not be asked) whether a
/// submission made at `submitted_at` is confirmed, failed or still waiting at `now`. Only an
/// item the gateway does not show mined fails past the window.
pub fn decide(
    status: Option<ItemStatus>,
    submitted_at: Timestamp,
    now: Timestamp,
    settings: &ArweaveSettings,
) -> Result<PollDecision, AppError> {
    let seen = match status {
        Some(ItemStatus::Confirmed { confirmations }) => confirmations,
        _ => 0,
    };
    if seen >= settings.confirmations {
        return Ok(PollDecision::Confirmed(seen));
    }
    if seen == 0 && now >= after(submitted_at, settings.confirm_window)? {
        return Ok(PollDecision::Failed);
    }
    Ok(PollDecision::Wait(seen))
}

/// The poll job of a submitted `archive`, due at `run_at`.
pub fn job(id: JobId, archive: &ArweaveArchive, run_at: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant: archive.tenant,
        kind: KIND.to_owned(),
        payload: json!({
            "ref": CreditRefKind::Archive.as_str(),
            "id": archive.id.to_string(),
        }),
        run_at,
        max_attempts: u32::MAX,
        // Each poll queues the next while it still runs: no deduplication key.
        dedup_key: None,
    }
}

/// The `arweave.poll` handler.
#[derive(Debug)]
pub struct PollJob {
    ports: ArchiveJobPorts,
}

impl PollJob {
    pub fn new(ports: ArchiveJobPorts) -> Self {
        Self { ports }
    }

    async fn poll_archive(&self, tenant: TenantId, id: ArchiveId) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let archive = tx.arweave_archives().get(tenant, id).await?;
        drop(tx);
        let Some(archive) = archive.filter(|a| a.state == ArchiveState::Submitted) else {
            return Ok(());
        };
        let Some(submission) = submission_of(&archive) else {
            return Err(AppError::internal("a submitted archive has no item ID"));
        };
        let status = self.ports.arweave.status(&submission).await.ok();
        let now = self.ports.clock.now();
        let submitted_at = archive.submitted_at.unwrap_or(archive.updated_at);
        let decision = decide(status, submitted_at, now, &self.ports.settings)?;
        self.apply(tenant, id, decision, now).await
    }

    async fn apply(
        &self,
        tenant: TenantId,
        id: ArchiveId,
        decision: PollDecision,
        now: Timestamp,
    ) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let archive = tx.arweave_archives().get_for_update(tenant, id).await?;
        let Some(archive) = archive.filter(|a| a.state == ArchiveState::Submitted) else {
            return Ok(());
        };
        match decision {
            PollDecision::Confirmed(seen) => confirm_archive(&mut *tx, archive, seen, now).await?,
            PollDecision::Failed => fail_archive(&mut *tx, archive, "not_confirmed", now).await?,
            PollDecision::Wait(seen) => self.wait(&mut *tx, archive, seen, now).await?,
        }
        tx.commit().await
    }

    async fn wait(
        &self,
        tx: &mut dyn Tx,
        mut archive: ArweaveArchive,
        seen: u32,
        now: Timestamp,
    ) -> Result<(), AppError> {
        if archive.confirmations != seen {
            archive.confirmations = seen;
            archive.updated_at = now;
            tx.arweave_archives().update(&archive).await?;
        }
        let run_at = after(now, self.ports.settings.poll_interval)?;
        let next = job(JobId::from_uuid(self.ports.ids.next()), &archive, run_at);
        tx.jobs().enqueue(&next).await?;
        Ok(())
    }
}

#[async_trait]
impl JobHandler for PollJob {
    fn kind(&self) -> &str {
        KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let kind = job.payload["ref"].as_str().and_then(CreditRefKind::parse);
        let id = job.payload["id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok());
        match (kind, id) {
            (Some(CreditRefKind::Archive), Some(id)) => Ok(self
                .poll_archive(job.tenant, ArchiveId::from_uuid(id))
                .await?),
            (Some(other), Some(_)) => Err(JobError::permanent(format!(
                "polling {} submissions is not implemented in this build",
                other.as_str()
            ))),
            _ => Err(JobError::permanent("the payload names no submission")),
        }
    }
}

/// The submission an archive's poll asks about.
fn submission_of(archive: &ArweaveArchive) -> Option<Submission> {
    Some(Submission {
        item_ids: vec![archive.item_id.clone()?],
        bundle_tx: archive.bundle_tx.clone(),
    })
}

fn credit_ref(archive: &ArweaveArchive) -> CreditRef {
    CreditRef {
        kind: CreditRefKind::Archive,
        id: archive.id.as_uuid(),
    }
}

/// Marks `archive` confirmed with `seen` confirmations, settles its reservation and writes the
/// audited `arweave.confirmed` event, in `tx`.
async fn confirm_archive(
    tx: &mut dyn Tx,
    mut archive: ArweaveArchive,
    seen: u32,
    now: Timestamp,
) -> Result<(), AppError> {
    archive.state = ArchiveState::Confirmed;
    archive.confirmations = seen;
    archive.updated_at = now;
    tx.arweave_archives().update(&archive).await?;
    tx.credits()
        .settle(archive.tenant, credit_ref(&archive), now)
        .await?;
    let item = archive.item_id.as_ref().map(ToString::to_string);
    let bundle = archive.bundle_tx.as_ref().map(ToString::to_string);
    let event = file_event(tx, &archive, EventKind::ArweaveConfirmed)
        .await?
        .field("itemId", item)
        .field("bundleTx", bundle);
    tx.events().append(&event).await?;
    Ok(())
}

/// Marks `archive` failed for `reason`, refunds its reservation and writes the audited
/// `arweave.failed` event, in `tx`.
pub(super) async fn fail_archive(
    tx: &mut dyn Tx,
    mut archive: ArweaveArchive,
    reason: &str,
    now: Timestamp,
) -> Result<(), AppError> {
    archive.state = ArchiveState::Failed;
    archive.failed_reason = Some(reason.to_owned());
    archive.updated_at = now;
    tx.arweave_archives().update(&archive).await?;
    let refunded = tx
        .credits()
        .refund(archive.tenant, credit_ref(&archive), now)
        .await?;
    let event = file_event(tx, &archive, EventKind::ArweaveFailed)
        .await?
        .field("reason", reason)
        .field("refunded", refunded);
    tx.events().append(&event).await?;
    Ok(())
}

/// A system event about `archive`'s file: on the file and its drive while the file exists,
/// naming the archive, version, mode and cost. Never any content.
async fn file_event(
    tx: &mut dyn Tx,
    archive: &ArweaveArchive,
    kind: EventKind,
) -> Result<NewEvent, AppError> {
    let node = tx.tree().get(archive.tenant, archive.node).await?;
    let event = NewEvent::new(archive.tenant, kind, None);
    let event = match &node {
        Some(node) => event.node(node),
        None => event.node_id(archive.node),
    };
    Ok(event
        .field("archiveId", archive.id.to_string())
        .field("versionId", archive.version.to_string())
        .field("mode", archive.mode.as_str())
        .field("cost", archive.cost.to_string()))
}
