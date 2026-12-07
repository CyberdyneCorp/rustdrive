//! Unpin requests and the `ipfs.unpin` job (W2-IPFS-PIN, task 2.3; decision C2).
//!
//! - [`request_unpin`] (`DELETE /v1/files/{fileId}/ipfs/pin`) needs what a pin request needs.
//!   It ends every live pin of the file, whatever version it pins: a row whose job has not
//!   added the content yet becomes `unpinned` at once (`ipfs.unpinned`); one with a CID becomes
//!   `unpinning` and gets an `ipfs.unpin` job. A file without a live pin is 409.
//! - The [`UnpinJob`] releases the node's pin only when no other `pinning` or `pinned` row of
//!   the tenant names the CID (another file with the same content keeps it), then marks the
//!   row `unpinned` and writes `ipfs.unpinned`, then removes the remote service's pin (best
//!   effort: Rustdrive never promises removal from other IPFS nodes). The orphan sweep
//!   ([`super::sweep`]) reuses it for rows whose version is gone.

use async_trait::async_trait;
use rustdrive_domain::{EventKind, IpfsPin, JobId, NodeId, PinId, PinState, SubjectId, Timestamp};
use serde_json::json;

use super::pin::{IpfsJobPorts, authorize_change, job_target, pin_event};
use super::remote;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::{Job, NewJob};
use crate::publishing::Publishing;
use crate::uow::Tx;
use crate::usecases::Services;

/// The job kind that releases one file version's pin.
pub const KIND: &str = "ipfs.unpin";

/// Ends every live pin of `file`; returns the newest one as it now stands.
pub async fn request_unpin(
    s: &Services,
    publishing: &Publishing,
    ctx: &RequestContext,
    file: NodeId,
) -> Result<IpfsPin, AppError> {
    authorize_change(s, ctx, file, "ipfs.unpin").await?;
    publishing.ipfs()?;
    let mut tx = s.uow.begin().await?;
    let live: Vec<PinId> = tx
        .ipfs_pins()
        .for_file(ctx.tenant, file)
        .await?
        .into_iter()
        .filter(|p| p.state.is_live())
        .map(|p| p.id)
        .collect();
    if live.is_empty() {
        return Err(AppError::conflict("the file is not pinned"));
    }
    let now = s.clock.now();
    let mut ended = Vec::with_capacity(live.len());
    for id in live {
        let Some(mut pin) = tx.ipfs_pins().get_for_update(ctx.tenant, id).await? else {
            continue;
        };
        let job = JobId::from_uuid(s.ids.next());
        end_pin(tx.as_mut(), &mut pin, Some(&ctx.subject), (job, now)).await?;
        ended.push(pin);
    }
    tx.commit().await?;
    ended
        .into_iter()
        .next()
        .ok_or_else(|| AppError::conflict("the file is not pinned"))
}

/// Ends one live `pin` in `tx`: `unpinned` at once when nothing was added yet, else
/// `unpinning` with an `ipfs.unpin` job. `by` is who asked (`None` for the orphan sweep).
pub(super) async fn end_pin(
    tx: &mut dyn Tx,
    pin: &mut IpfsPin,
    by: Option<&SubjectId>,
    (job, now): (JobId, Timestamp),
) -> Result<(), AppError> {
    match (pin.state, &pin.cid) {
        (PinState::Pinning, None) => {
            pin.state = PinState::Unpinned;
            pin.updated_at = now;
            tx.ipfs_pins().update(pin).await?;
            let node = tx.tree().get(pin.tenant, pin.node).await?;
            let event = pin_event(EventKind::IpfsUnpinned, pin, node.as_ref(), by.cloned());
            tx.events().append(&event).await?;
            Ok(())
        }
        (PinState::Pinning | PinState::Pinned, Some(_)) => {
            pin.state = PinState::Unpinning;
            pin.updated_at = now;
            tx.ipfs_pins().update(pin).await?;
            tx.jobs().enqueue(&unpin_job(job, pin, by, now)).await?;
            Ok(())
        }
        // Already ending (re-enqueued for a dead-lettered job) or ended.
        (PinState::Unpinning, _) => {
            tx.jobs().enqueue(&unpin_job(job, pin, by, now)).await?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn unpin_job(id: JobId, pin: &IpfsPin, by: Option<&SubjectId>, now: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant: pin.tenant,
        kind: KIND.to_owned(),
        payload: json!({ "pin": pin.id.to_string(), "by": by.map(SubjectId::as_str) }),
        run_at: now,
        max_attempts: u32::MAX,
        dedup_key: Some(format!("{KIND}:{}", pin.id)),
    }
}

/// Runs `ipfs.unpin` jobs.
#[derive(Debug, Clone)]
pub struct UnpinJob {
    ports: IpfsJobPorts,
}

impl UnpinJob {
    pub fn new(ports: IpfsJobPorts) -> Self {
        Self { ports }
    }

    async fn unpin(&self, pin: &IpfsPin, by: Option<SubjectId>) -> Result<(), JobError> {
        if let Some(cid) = &pin.cid {
            self.ports.release(pin, cid).await?;
        }
        let ended = self
            .ports
            .transition(pin, PinState::Unpinning, |row, node| {
                row.state = PinState::Unpinned;
                Some(pin_event(EventKind::IpfsUnpinned, row, node, by))
            })
            .await?;
        if let Some((row, _)) = ended {
            remote::remove(&self.ports, &row).await;
        }
        Ok(())
    }
}

#[async_trait]
impl JobHandler for UnpinJob {
    fn kind(&self) -> &str {
        KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let (id, _) = job_target(job)?;
        let by = job.payload["by"].as_str().map(SubjectId::new);
        match self.ports.load(job.tenant, id).await? {
            Some(pin) if pin.state == PinState::Unpinning => self.unpin(&pin, by).await,
            _ => Ok(()),
        }
    }
}
