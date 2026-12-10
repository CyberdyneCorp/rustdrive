//! The `arweave.reconcile` singleton (decisions C10 and C12): archives whose job died.
//!
//! The upload and poll handlers end an archive themselves when they fail on their last
//! attempt, but a job can also die without its handler finishing: a worker that crashes or is
//! killed on the last attempt leaves the job `running` until its lease expires, and the queue
//! then dead-letters it without calling the handler. Its archive would stay `pending` or
//! `submitted`, its credits reserved, forever.
//!
//! Every [`INTERVAL`] the singleton finds archives still `pending` or `submitted`, unchanged for
//! [`GRACE`], that no queued or running `arweave.upload` or `arweave.poll` job names, and:
//!
//! - a `pending` archive fails (`upload_failed`) and its credits are refunded, with the
//!   audited `arweave.failed` event, as the upload's last failed attempt does;
//! - a `submitted` archive gets a new `arweave.poll` job due now: the upload was sent, so only
//!   the gateway can say whether it is confirmed, still waiting, or failed past its window.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{ArchiveState, ArweaveArchive, JobId, Timestamp};

use super::poll;
use super::upload::ArchiveJobPorts;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;

/// The singleton's lock name.
pub const NAME: &str = "arweave.reconcile";
/// Pause between two passes.
pub const INTERVAL: Duration = Duration::from_mins(5);
/// How long an archive stays unchanged before a pass looks at it.
pub const GRACE: Duration = Duration::from_mins(10);
/// Archives handled per batch.
pub const BATCH: u32 = 100;

/// The `arweave.reconcile` singleton.
#[derive(Debug)]
pub struct ArchiveReconcile {
    ports: ArchiveJobPorts,
}

impl ArchiveReconcile {
    pub fn new(ports: ArchiveJobPorts) -> Self {
        Self { ports }
    }

    /// One batch; returns how many orphaned archives it found.
    pub async fn reconcile_batch(&self) -> Result<u32, AppError> {
        let now = self.ports.clock.now();
        let grace = time::Duration::try_from(GRACE).map_err(AppError::internal)?;
        let mut tx = self.ports.uow.begin().await?;
        let orphans = tx.arweave_archives().orphaned(now - grace, BATCH).await?;
        drop(tx);
        for orphan in &orphans {
            self.recover(orphan, now).await?;
        }
        u32::try_from(orphans.len()).map_err(AppError::internal)
    }

    /// Fails `orphan` or polls it again, if it is still in the state it was found in and the
    /// shard still holds its tenant `active` (phase 8, T5).
    async fn recover(&self, orphan: &ArweaveArchive, now: Timestamp) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        if !tx.gate_tenant(orphan.tenant, false).await? {
            return Ok(());
        }
        let archive = tx
            .arweave_archives()
            .get_for_update(orphan.tenant, orphan.id)
            .await?;
        let Some(archive) = archive.filter(|a| a.state == orphan.state) else {
            return Ok(());
        };
        match archive.state {
            ArchiveState::Pending => {
                poll::fail_archive(&mut *tx, archive, "upload_failed", now).await?;
            }
            ArchiveState::Submitted => {
                let id = JobId::from_uuid(self.ports.ids.next());
                tx.jobs().enqueue(&poll::job(id, &archive, now)).await?;
            }
            ArchiveState::Confirmed | ArchiveState::Failed => return Ok(()),
        }
        tx.commit().await
    }
}

#[async_trait]
impl SingletonTask for ArchiveReconcile {
    fn name(&self) -> &str {
        NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.reconcile_batch().await? == BATCH {
            if !guard.still_held().await {
                break;
            }
        }
        Ok(())
    }
}
