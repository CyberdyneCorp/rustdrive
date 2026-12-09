//! Pin requests and the `ipfs.pin` job (W2-IPFS-PIN, tasks 2.2 and 2.3; decisions C2, C3, C5
//! and C6).
//!
//! - [`request_pin`] (`POST /v1/files/{fileId}/ipfs/pin`) needs `rustdrive:write`,
//!   `drive.storage.pin_ipfs` and write access to the file (404 when the caller cannot read it,
//!   403 when it can but lacks either), and 503 when `ipfs.mode` is `off`. It records a
//!   `pinning` row for the file's current version, enqueues the job and writes
//!   `ipfs.pin_requested`, all in one transaction. A version that already has a live pin
//!   returns that pin: one live row per file version (also when a concurrent request inserted
//!   it first); while that pin is `unpinning` the request is 409, retried once it ends.
//! - The [`PinJob`] streams the version's stored ciphertext from the blob store (never the
//!   decrypting reader, decision C27) through the local UnixFS builder, adds the same bytes to
//!   the node without pinning, and compares the two CIDs. On a mismatch the row is `failed`
//!   with reason `cid_mismatch`, `ipfs.pin_failed` is written and nothing is pinned. On a match
//!   it records the CID (still `pinning`, so an unpin of another row naming the CID keeps the
//!   node's pin), pins, then marks the row `pinned` and writes `ipfs.pinned`. A row that was
//!   unpinned meanwhile releases the node's pin again when no other `pinning` or `pinned` row
//!   names the CID.
//! - With a remote Pinning Service API configured, the pinned CID is then submitted there
//!   ([`super::remote`]); follow-up `ipfs.pin` jobs (`remotePoll` in the payload) poll its
//!   status every minute for an hour.
//!
//! The job is idempotent: a rerun finds the row past `pinning` and does nothing.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use rustdrive_domain::{
    Access, Blob, Cid, EventKind, IpfsPin, JobId, NewEvent, Node, NodeId, NodeKind, Permission,
    PinId, PinState, Scope, SubjectId, TenantId, Timestamp, Version,
};
use serde_json::json;
use time::Duration as Span;
use uuid::Uuid;

use super::{remote, status};
use crate::content::ContentKeys;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ipfs::unixfs::{Chunker, UnixFsBuilder};
use crate::jobs::{JobError, JobHandler};
use crate::ports::ipfs::AddOptions;
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{BlobStore, Clock, IdGen, IpfsPort};
use crate::publishing::{CiphertextStream, Publishing};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::{Services, access};

/// The job kind that pins one file version.
pub const KIND: &str = "ipfs.pin";

/// Polls of a remote pin's status, one a minute.
const REMOTE_POLLS: u32 = 60;
const REMOTE_POLL_INTERVAL: Span = Span::minutes(1);

/// Requests a pin of `file`'s current version; returns the live pin (`pinning` when new).
pub async fn request_pin(
    s: &Services,
    publishing: &Publishing,
    ctx: &RequestContext,
    file: NodeId,
) -> Result<IpfsPin, AppError> {
    authorize_change(s, ctx, file, "ipfs.pin").await?;
    publishing.ipfs()?;
    let mut tx = s.uow.begin().await?;
    let (node, version, blob) = current_content(tx.as_mut(), ctx.tenant, file).await?;
    if status::is_shredded(tx.as_mut(), &blob).await? {
        return Err(AppError::new(
            ErrorCode::ContentDestroyed,
            "the file's content was destroyed",
        ));
    }
    let live = tx
        .ipfs_pins()
        .live_for_version(ctx.tenant, node.id, version.id)
        .await?;
    if let Some(existing) = live {
        tx.rollback().await?;
        return existing_pin(existing);
    }
    let now = s.clock.now();
    let pin = IpfsPin {
        id: PinId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        node: node.id,
        version: version.id,
        blob: blob.id,
        cid: None,
        state: PinState::Pinning,
        reason: None,
        requested_by: ctx.subject.clone(),
        remote_state: None,
        remote_request_id: None,
        created_at: now,
        updated_at: now,
    };
    if let Err(err) = tx.ipfs_pins().insert(&pin).await {
        tx.rollback().await?;
        return match err.code() {
            // A concurrent request inserted the version's pin first: answer with that one.
            ErrorCode::Conflict => concurrent_pin(s, ctx.tenant, &pin).await,
            _ => Err(err),
        };
    }
    let job = pin_job(JobId::from_uuid(s.ids.next()), &pin, now, None);
    tx.jobs().enqueue(&job).await?;
    let actor = Some(ctx.subject.clone());
    let event = pin_event(EventKind::IpfsPinRequested, &pin, Some(&node), actor);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(pin)
}

/// The answer to a pin request for a version that already has a live pin: that pin, or 409
/// while it is being unpinned (the unpin job would otherwise end the pin just requested).
fn existing_pin(existing: IpfsPin) -> Result<IpfsPin, AppError> {
    if existing.state == PinState::Unpinning {
        return Err(AppError::conflict(
            "an unpin of this version is in progress; retry once it finishes",
        ));
    }
    Ok(existing)
}

/// The live pin another request inserted for `pin`'s version.
async fn concurrent_pin(
    s: &Services,
    tenant: TenantId,
    pin: &IpfsPin,
) -> Result<IpfsPin, AppError> {
    let mut tx = s.uow.begin().await?;
    let live = tx
        .ipfs_pins()
        .live_for_version(tenant, pin.node, pin.version)
        .await?;
    tx.rollback().await?;
    let existing =
        live.ok_or_else(|| AppError::conflict("the version's pin changed; retry the request"))?;
    existing_pin(existing)
}

/// `rustdrive:write`, `drive.storage.pin_ipfs` and write access to `file`; each denial is
/// audited naming `operation`.
pub(super) async fn authorize_change(
    s: &Services,
    ctx: &RequestContext,
    file: NodeId,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::require_permission_for(s, ctx, Permission::PinIpfs, Some(operation)).await?;
    access::authorize_node_for(s, ctx, file, Access::Write, Some(operation)).await?;
    Ok(())
}

/// The file `id`, its current version and that version's blob; 400 for a node without
/// content (a folder, a shortcut, a file still being uploaded).
pub(super) async fn current_content(
    tx: &mut dyn Tx,
    tenant: TenantId,
    id: NodeId,
) -> Result<(Node, Version, Blob), AppError> {
    let node = tx
        .tree()
        .get(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let (NodeKind::File, Some(current)) = (node.kind, node.current_version) else {
        return Err(AppError::invalid(
            "only a file with content is stored on IPFS",
        ));
    };
    let version = tx
        .version_history()
        .get(tenant, current)
        .await?
        .ok_or_else(|| AppError::internal("a file's current version is missing"))?;
    let blob = tx
        .blobs()
        .get(tenant, version.blob)
        .await?
        .ok_or_else(|| AppError::internal("a version's blob is missing"))?;
    Ok((node, version, blob))
}

/// The pin events' common fields: the file (its drive when the node still exists, so the feed
/// shows the event to its readers), the pin and the version; never content. `actor` is `None`
/// for the orphan sweep.
pub(super) fn pin_event(
    kind: EventKind,
    pin: &IpfsPin,
    node: Option<&Node>,
    actor: Option<SubjectId>,
) -> NewEvent {
    let event = NewEvent::new(pin.tenant, kind, actor);
    let event = match node {
        Some(node) => event.node(node),
        None => event.node_id(pin.node),
    };
    event
        .field("pinId", pin.id.to_string())
        .field("versionId", pin.version.to_string())
}

/// The `ipfs.pin` job of `pin`; `remote_poll` names a remote status poll instead.
fn pin_job(id: JobId, pin: &IpfsPin, run_at: Timestamp, remote_poll: Option<u32>) -> NewJob {
    let (payload, dedup) = match remote_poll {
        None => (
            json!({ "pin": pin.id.to_string() }),
            format!("{KIND}:{}", pin.id),
        ),
        Some(n) => (
            json!({ "pin": pin.id.to_string(), "remotePoll": n }),
            format!("{KIND}:{}:remote:{n}", pin.id),
        ),
    };
    NewJob {
        id,
        tenant: pin.tenant,
        kind: KIND.to_owned(),
        payload,
        run_at,
        // The kind's limit (`jobs.max_attempts`) alone bounds the attempts.
        max_attempts: u32::MAX,
        dedup_key: Some(dedup),
    }
}

/// What the IPFS jobs and the orphan sweep need.
#[derive(Clone)]
pub struct IpfsJobPorts {
    pub uow: Arc<dyn UnitOfWork>,
    pub blobs: Arc<dyn BlobStore>,
    /// Opens the sealed remote pinning token.
    pub keys: ContentKeys,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    /// The IPFS port and the remote pinning client; `None` when `ipfs.mode` is `off`.
    pub publishing: Publishing,
}

impl fmt::Debug for IpfsJobPorts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IpfsJobPorts")
            .field("publishing", &self.publishing)
            .finish_non_exhaustive()
    }
}

impl IpfsJobPorts {
    /// The IPFS port; a job on a node with `ipfs.mode = off` is retried until one runs it.
    pub(super) fn ipfs(&self) -> Result<&Arc<dyn IpfsPort>, JobError> {
        self.publishing
            .ipfs()
            .map_err(|_| JobError::retry("IPFS is not enabled on this worker"))
    }

    /// The pin row and its file node (when it still exists).
    pub(super) async fn load(
        &self,
        tenant: TenantId,
        id: PinId,
    ) -> Result<Option<IpfsPin>, AppError> {
        let mut tx = self.uow.begin().await?;
        let pin = tx.ipfs_pins().get(tenant, id).await?;
        tx.rollback().await?;
        Ok(pin)
    }

    /// Writes `apply`'s change to the row locked, if it is still `expected`; returns the
    /// changed row and its node, or `None` when the row moved on.
    pub(super) async fn transition<F>(
        &self,
        pin: &IpfsPin,
        expected: PinState,
        apply: F,
    ) -> Result<Option<(IpfsPin, Option<Node>)>, AppError>
    where
        F: FnOnce(&mut IpfsPin, Option<&Node>) -> Option<NewEvent> + Send,
    {
        let mut tx = self.uow.begin().await?;
        let Some(mut row) = tx.ipfs_pins().get_for_update(pin.tenant, pin.id).await? else {
            return Ok(None);
        };
        if row.state != expected {
            tx.rollback().await?;
            return Ok(None);
        }
        let node = tx.tree().get(row.tenant, row.node).await?;
        let event = apply(&mut row, node.as_ref());
        row.updated_at = self.clock.now();
        tx.ipfs_pins().update(&row).await?;
        if let Some(event) = event {
            tx.events().append(&event).await?;
        }
        tx.commit().await?;
        Ok(Some((row, node)))
    }

    /// Releases the node's pin of `cid` unless another `pinning` or `pinned` row of the tenant
    /// names it. Rows being unpinned do not hold the CID: each releases for itself, so two
    /// unpins of one CID running at once never both keep it (unpinning a missing pin
    /// succeeds). A row that takes the CID between the count and the release is caught by the
    /// recount, and the CID is pinned again (a pin job records the CID before it pins, C2).
    pub(super) async fn release(&self, pin: &IpfsPin, cid: &Cid) -> Result<(), JobError> {
        let ipfs = self.ipfs()?;
        if self.others_with(pin, cid).await? > 0 {
            return Ok(());
        }
        ipfs.unpin(cid).await?;
        if self.others_with(pin, cid).await? > 0 {
            ipfs.pin(cid).await?;
        }
        Ok(())
    }

    async fn others_with(&self, pin: &IpfsPin, cid: &Cid) -> Result<u64, AppError> {
        let mut tx = self.uow.begin().await?;
        let count = tx
            .ipfs_pins()
            .count_live_with_cid(pin.tenant, cid, pin.id)
            .await?;
        tx.rollback().await?;
        Ok(count)
    }
}

/// Runs `ipfs.pin` jobs.
#[derive(Debug, Clone)]
pub struct PinJob {
    ports: IpfsJobPorts,
}

/// How the added content compared with the local CID.
enum Added {
    Verified(Cid),
    Mismatch,
}

impl PinJob {
    pub fn new(ports: IpfsJobPorts) -> Self {
        Self { ports }
    }

    async fn pin(&self, pin: IpfsPin) -> Result<(), JobError> {
        let ipfs = self.ports.ipfs()?;
        let Some(blob) = self.stored_blob(&pin).await? else {
            return Ok(());
        };
        let cid = match self.add_and_verify(ipfs.as_ref(), &pin, &blob).await? {
            Added::Verified(cid) => cid,
            Added::Mismatch => return self.fail(&pin, "cid_mismatch").await,
        };
        // Recorded before pinning: an unpin of another row naming the CID now keeps it.
        let recorded = self
            .ports
            .transition(&pin, PinState::Pinning, |row, _| {
                row.cid = Some(cid.clone());
                None
            })
            .await?;
        if recorded.is_none() {
            return Ok(());
        }
        ipfs.pin(&cid).await?;
        self.mark_pinned(&pin, &cid).await
    }

    /// The pin's blob, or `None` after recording why it cannot be pinned.
    async fn stored_blob(&self, pin: &IpfsPin) -> Result<Option<Blob>, JobError> {
        let mut tx = self.ports.uow.begin().await?;
        let blob = tx.blobs().get(pin.tenant, pin.blob).await?;
        let shredded = match &blob {
            Some(blob) => status::is_shredded(tx.as_mut(), blob).await?,
            None => false,
        };
        tx.rollback().await?;
        match blob {
            None => self.fail(pin, "blob_missing").await.map(|()| None),
            Some(_) if shredded => self.fail(pin, "content_destroyed").await.map(|()| None),
            Some(blob) => Ok(Some(blob)),
        }
    }

    /// Computes the CID of the stored ciphertext locally, adds the same bytes to the node
    /// without pinning, and compares.
    async fn add_and_verify(
        &self,
        ipfs: &dyn IpfsPort,
        pin: &IpfsPin,
        blob: &Blob,
    ) -> Result<Added, JobError> {
        let blobs = self.ports.blobs.as_ref();
        let len = blobs
            .head(&blob.object_key)
            .await
            .map_err(AppError::from)?
            .size;
        let local = local_cid(CiphertextStream::open(blobs, &blob.object_key, len).await?).await?;
        let stream = CiphertextStream::open(blobs, &blob.object_key, len).await?;
        let options = AddOptions {
            label: Some(pin.id.to_string()),
        };
        let added = ipfs.add(stream, options).await?;
        Ok(if added == local {
            Added::Verified(local)
        } else {
            Added::Mismatch
        })
    }

    /// Marks the row `failed` with `reason` and writes `ipfs.pin_failed`; nothing is pinned.
    async fn fail(&self, pin: &IpfsPin, reason: &'static str) -> Result<(), JobError> {
        self.ports
            .transition(pin, PinState::Pinning, |row, node| {
                row.state = PinState::Failed;
                row.reason = Some(reason.to_owned());
                let actor = Some(row.requested_by.clone());
                let event = pin_event(EventKind::IpfsPinFailed, row, node, actor);
                Some(event.field("reason", reason))
            })
            .await?;
        Ok(())
    }

    /// Marks the row `pinned` and writes `ipfs.pinned`, then submits it to the remote service.
    /// A row unpinned while the node pinned releases the pin again.
    async fn mark_pinned(&self, pin: &IpfsPin, cid: &Cid) -> Result<(), JobError> {
        let pinned = self
            .ports
            .transition(pin, PinState::Pinning, |row, node| {
                row.state = PinState::Pinned;
                let actor = Some(row.requested_by.clone());
                let event = pin_event(EventKind::IpfsPinned, row, node, actor);
                Some(event.field("cid", cid.as_str()))
            })
            .await?;
        match pinned {
            Some((row, _)) => remote::submit(&self.ports, &row).await,
            None => self.ports.release(pin, cid).await,
        }
    }

    /// One remote status poll; the next is enqueued while the service is still working.
    async fn poll_remote(&self, pin: &IpfsPin, poll: u32) -> Result<(), JobError> {
        let pending = remote::refresh(&self.ports, pin).await?;
        if pending && poll < REMOTE_POLLS {
            let at = self.ports.clock.now() + REMOTE_POLL_INTERVAL;
            let job = pin_job(
                JobId::from_uuid(self.ports.ids.next()),
                pin,
                at,
                Some(poll + 1),
            );
            let mut tx = self.ports.uow.begin().await?;
            tx.jobs().enqueue(&job).await?;
            tx.commit().await?;
        }
        Ok(())
    }
}

/// Starts the first remote status poll of `pin` (after a submission the service is still
/// working on).
pub(super) async fn schedule_remote_poll(
    ports: &IpfsJobPorts,
    pin: &IpfsPin,
) -> Result<(), AppError> {
    let at = ports.clock.now() + REMOTE_POLL_INTERVAL;
    let job = pin_job(JobId::from_uuid(ports.ids.next()), pin, at, Some(1));
    let mut tx = ports.uow.begin().await?;
    tx.jobs().enqueue(&job).await?;
    tx.commit().await
}

/// The CID `ipfs add --cid-version=1 --raw-leaves` gives the stream's bytes.
async fn local_cid(stream: CiphertextStream) -> Result<Cid, AppError> {
    let mut builder = UnixFsBuilder::new(Chunker::default());
    let mut bytes = stream.into_stream();
    while let Some(chunk) = bytes.try_next().await.map_err(AppError::from)? {
        builder.push(&chunk);
    }
    builder.finish()
}

/// The pin a job names, and the remote poll number when it is one.
pub(super) fn job_target(job: &Job) -> Result<(PinId, Option<u32>), JobError> {
    let pin = job.payload["pin"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok())
        .map(PinId::from_uuid)
        .ok_or_else(|| JobError::permanent("the payload names no pin"))?;
    let poll = job.payload["remotePoll"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok());
    Ok((pin, poll))
}

#[async_trait]
impl JobHandler for PinJob {
    fn kind(&self) -> &str {
        KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let (id, poll) = job_target(job)?;
        let Some(pin) = self.ports.load(job.tenant, id).await? else {
            return Ok(());
        };
        match (poll, pin.state) {
            (Some(poll), PinState::Pinned) => self.poll_remote(&pin, poll).await,
            (None, PinState::Pinning) => self.pin(pin).await,
            // Done, failed or unpinned meanwhile: a rerun does nothing.
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[path = "tests/mod.rs"]
mod tests;
