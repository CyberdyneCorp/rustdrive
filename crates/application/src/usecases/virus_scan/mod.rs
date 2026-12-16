//! The `virus_scan` job: releases a quarantined upload or deletes it (design D-2.7, decisions
//! B9 and B10, task 6.5).
//!
//! A file-request upload commits its node quarantined (`TreeRepo::quarantine`) and enqueues
//! [`scan_job`] in the same transaction. The job:
//!
//! 1. reads the node while it is still quarantined (nothing to do once it was released or
//!    deleted, so a rerun is harmless) and unwraps its content key;
//! 2. streams the decrypted content through the content pipeline into the
//!    [`VirusScanPort`], holding at most one segment plus one storage read in memory;
//! 3. on clean, clears the quarantine and writes `file.created`, and for a file-request upload
//!    `file_request.upload_received`, in one transaction, which also enqueues the version's
//!    `hook.post_commit` job when the tenant has a post-commit binding;
//! 4. on infected, deletes the node with its versions and releases its blob reference, and
//!    writes an audited `file.infected` (never in the change feed) in one transaction.
//!
//! An unavailable or slow scanner fails the attempt, which is retried with backoff; the node
//! stays quarantined meanwhile. Content the scanner cannot scan whole (over its size or scan
//! limits) dead-letters the job at once and the node stays quarantined: nothing unscanned is
//! ever released. A node still quarantined after `virus_scan.quarantine_max_age_hours` (its job
//! dead-lettered and not requeued) is deleted by the [`QuarantineSweep`].

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use rustdrive_domain::{
    Blob, EventKind, JobId, NewEvent, Node, NodeId, NodeKind, RelationshipOp, RequestUpload,
    TenantId, Timestamp, Version,
};
use serde_json::json;
use uuid::Uuid;

use crate::content::{ContentKeys, Dek, read_range};
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler};
use crate::outbox::enqueue;
use crate::outbox::tuples::parent_of;
use crate::ports::blob_store::BlobError;
use crate::ports::blob_store::ByteStream;
use crate::ports::id_gen::UuidV7Ids;
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{BlobStore, IdGen, ScanVerdict, VirusScanPort};
use crate::quota::Meter;
use crate::retention::{DeletionLock, lock_deletions};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::hooks::post_commit;
use crate::usecases::tree::delete_subtree_rows;

mod sweep;
#[cfg(test)]
mod tests;

pub use sweep::QuarantineSweep;

/// The job kind.
pub const VIRUS_SCAN_KIND: &str = "virus_scan";

/// The job that scans quarantined `node`. Enqueue it in the transaction that quarantines the
/// node; one job per node is queued at a time.
pub fn scan_job(id: JobId, node: &Node, now: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant: node.tenant,
        kind: VIRUS_SCAN_KIND.to_owned(),
        payload: json!({ "node": node.id.to_string() }),
        run_at: now,
        // The kind's limit (`jobs.max_attempts`) alone bounds the attempts.
        max_attempts: u32::MAX,
        dedup_key: Some(format!("{VIRUS_SCAN_KIND}:{}", node.id)),
    }
}

/// Runs `virus_scan` jobs.
#[derive(Clone)]
pub struct VirusScanJob {
    uow: Arc<dyn UnitOfWork>,
    blobs: Arc<dyn BlobStore>,
    keys: ContentKeys,
    scanner: Arc<dyn VirusScanPort>,
}

impl fmt::Debug for VirusScanJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirusScanJob")
            .field("scanner", &self.scanner)
            .finish_non_exhaustive()
    }
}

/// A quarantined file's current content, ready to stream.
struct Quarantined {
    node: Node,
    version: Version,
    blob: Blob,
    dek: Dek,
}

impl VirusScanJob {
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        blobs: Arc<dyn BlobStore>,
        keys: ContentKeys,
        scanner: Arc<dyn VirusScanPort>,
    ) -> Self {
        Self {
            uow,
            blobs,
            keys,
            scanner,
        }
    }

    /// The node and its content while it is quarantined; `None` once it is not.
    async fn load(&self, tenant: TenantId, id: NodeId) -> Result<Option<Quarantined>, JobError> {
        let mut tx = self.uow.begin().await?;
        let Some(node) = tx.tree().get_quarantined_for_update(tenant, id).await? else {
            return Ok(None);
        };
        let (NodeKind::File, Some(version_id)) = (node.kind, node.current_version) else {
            return Err(JobError::permanent(
                "only a file with content can be scanned",
            ));
        };
        let version = tx
            .version_history()
            .get(tenant, version_id)
            .await?
            .ok_or_else(|| JobError::permanent("the quarantined file's version is missing"))?;
        let blob = tx
            .blobs()
            .get(tenant, version.blob)
            .await?
            .ok_or_else(|| JobError::permanent("the quarantined file's blob is missing"))?;
        let dek = self.keys.dek_for_blob(tx.tenants(), &blob).await?;
        tx.rollback().await?;
        Ok(Some(Quarantined {
            node,
            version,
            blob,
            dek,
        }))
    }

    /// Streams the decrypted content to the scanner.
    async fn scan(&self, file: &Quarantined) -> Result<ScanVerdict, JobError> {
        let plain = read_range(
            self.blobs.as_ref(),
            &file.blob,
            &file.dek,
            0..file.blob.size,
        )
        .await?
        .map(|chunk| chunk.map_err(|e| BlobError::Transport(e.to_string())));
        let content: ByteStream = Box::pin(plain);
        self.scanner.scan(content).await.map_err(|err| {
            if err.code() == ErrorCode::PayloadTooLarge {
                JobError::permanent(format!("{}; the file stays quarantined", err.detail()))
            } else {
                err.into()
            }
        })
    }

    /// Releases or deletes the node, if it is still quarantined with the scanned version.
    async fn settle(&self, file: &Quarantined, verdict: ScanVerdict) -> Result<(), JobError> {
        let (tenant, id) = (file.node.tenant, file.node.id);
        let mut tx = self.uow.begin().await?;
        let lock = lock_deletions(tx.as_mut(), tenant).await?;
        let Some(node) = tx.tree().get_quarantined_for_update(tenant, id).await? else {
            return Ok(());
        };
        if node.current_version != Some(file.version.id) {
            return Err(JobError::retry("the file changed during its scan"));
        }
        match verdict {
            ScanVerdict::Clean => release(tx.as_mut(), &node, &file.version).await?,
            ScanVerdict::Infected(signature) => {
                delete(tx.as_mut(), &lock, &node, &file.version, &signature).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn release(tx: &mut dyn Tx, node: &Node, version: &Version) -> Result<(), AppError> {
    tx.tree().release_quarantine(node.tenant, node.id).await?;
    let event = file_event(EventKind::FileCreated, node, version)
        .field("kind", node.kind.as_str())
        .field("mime_type", version.mime_type.as_str());
    tx.events().append(&event).await?;
    let upload = tx
        .file_requests()
        .upload_for_node(node.tenant, node.id)
        .await?;
    if let Some(upload) = upload {
        tx.events().append(&upload_received(node, &upload)).await?;
    }
    // Due since the commit: post-commit hooks see the file once it is released, never before.
    let job = (&UuidV7Ids as &dyn IdGen, version.created_at);
    post_commit::enqueue_job(tx, job, node, version).await
}

/// The request owner's notice of a released upload (file-requests spec). The uploader's name
/// is shown as given; `uploader_verified` is false for anonymous uploads.
fn upload_received(node: &Node, upload: &RequestUpload) -> NewEvent {
    NewEvent::new(node.tenant, EventKind::FileRequestUploadReceived, None)
        .node(node)
        .field("request", upload.request.to_string())
        .field("node", node.id.to_string())
        .field("name", node.name.as_str())
        .field("size", upload.size)
        .field("uploader_name", upload.uploader_name.as_str())
        .field("uploader_verified", upload.uploader.is_some())
}

async fn delete(
    tx: &mut dyn Tx,
    lock: &DeletionLock,
    node: &Node,
    version: &Version,
    signature: &str,
) -> Result<(), AppError> {
    remove_quarantined(tx, lock, node).await?;
    let event = file_event(EventKind::FileInfected, node, version).field("signature", signature);
    tx.events().append(&event).await?;
    Ok(())
}

/// Deletes quarantined `node` with its versions, releases its blob reference and deletes its
/// `parent` relationship through the outbox. Returns how many nodes were deleted.
///
/// A file-request upload stops counting toward its request's file and size limits, so
/// rejected uploads never fill a request.
///
/// The tree hides a quarantined node from the subtree walk of `delete_subtree_rows`, so its
/// relationship is named here.
///
/// It asks no gate: an upload that has not passed its scan is not covered by a hold (retention
/// R7, P11 and P12), and the node is locked while it is quarantined.
pub(crate) async fn remove_quarantined(
    tx: &mut dyn Tx,
    lock: &DeletionLock,
    node: &Node,
) -> Result<usize, AppError> {
    let upload = tx
        .file_requests()
        .upload_for_node(node.tenant, node.id)
        .await?;
    if let Some(upload) = upload {
        tx.file_requests().remove_upload(&upload).await?;
    }
    // A quarantined file nobody saw: its bytes go, its creator's level waits for their next
    // change.
    let meter = Meter::counters_only(node.updated_at);
    let below = delete_subtree_rows(tx, lock, meter, node.tenant, node.id).await?;
    enqueue(tx, vec![RelationshipOp::Delete(parent_of(node)?)]).await?;
    Ok(below.len() + 1)
}

/// An event about `node` by its uploader.
fn file_event(kind: EventKind, node: &Node, version: &Version) -> NewEvent {
    let parent = node.parent.map(|p| p.to_string());
    NewEvent::new(node.tenant, kind, Some(node.created_by.clone()))
        .node(node)
        .field("name", node.name.as_str())
        .field("parent", parent)
        .field("version", version.id.to_string())
        .field("size", version.size)
}

fn node_of(job: &Job) -> Result<NodeId, JobError> {
    job.payload["node"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok())
        .map(NodeId::from_uuid)
        .ok_or_else(|| JobError::permanent("the payload names no node"))
}

#[async_trait]
impl JobHandler for VirusScanJob {
    fn kind(&self) -> &str {
        VIRUS_SCAN_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let id = node_of(job)?;
        let Some(file) = self.load(job.tenant, id).await? else {
            return Ok(());
        };
        let verdict = self.scan(&file).await?;
        self.settle(&file, verdict).await
    }
}
