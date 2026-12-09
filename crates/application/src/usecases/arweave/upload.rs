//! The `arweave.upload` job (task 3.3; decisions C10, C11 and C27): signs and submits one
//! confirmed archive.
//!
//! A job names an archive. It runs in three steps, and no transaction stays open across a
//! network call:
//!
//! 1. **Load**: the archive, if it is still `pending` (a job that runs again after recording
//!    does nothing), and its blob. A blob whose DEK or KEK was destroyed since the
//!    confirmation fails the archive (`content_destroyed`) and refunds it.
//! 2. **Build and submit**: a full archive is one item of the stored ciphertext
//!    ([`CiphertextSource`], opened only from `BlobStore::get`), tagged
//!    `Content-Type: application/octet-stream`, `App-Name: Rustdrive`, `Encrypted: true`,
//!    `Cipher`, `Key-Version` and `Segment-Size`; an anchor-only archive is the proof of
//!    [`super::anchor_file`] and holds no file bytes. The port signs with the installation
//!    wallet and submits.
//! 3. **Record**: the archive becomes `submitted` with its item and bundle IDs, and the first
//!    `arweave.poll` job is queued `arweave.poll_interval_seconds` later.
//!
//! A gateway or bundler error retries the job with the queue's backoff. When the handler
//! fails on the kind's last attempt the archive fails (`upload_failed`) and its credits are
//! refunded. A job that dies without its handler finishing (a worker crash on the last
//! attempt, which the queue dead-letters when the lease expires) leaves the archive `pending`
//! with no job: the `arweave.reconcile` singleton ([`super::reconcile`]) fails and refunds it.
//! A job that dies after the submission but before recording submits again on its next run:
//! the upload is at least once.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::{
    ArchiveId, ArchiveMode, ArchiveState, ArweaveArchive, Blob, JobId, TenantId, Timestamp,
};
use serde_json::json;
use uuid::Uuid;

use super::anchor_file::{self, AnchorProof};
use super::archive::is_shredded;
use super::poll;
use crate::content::ContentKeys;
use crate::error::AppError;
use crate::jobs::{JobError, JobHandler};
use crate::ports::arweave::{DataItem, ItemData, Submission, Tag};
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{ArweavePort, BlobStore, Clock, IdGen};
use crate::publishing::{ArweaveSettings, CiphertextSource};
use crate::uow::UnitOfWork;
use crate::usecases::Services;

/// The job kind that signs and submits one archive.
pub const KIND: &str = "arweave.upload";

/// What the archive jobs need.
#[derive(Debug, Clone)]
pub struct ArchiveJobPorts {
    pub uow: Arc<dyn UnitOfWork>,
    pub blobs: Arc<dyn BlobStore>,
    pub keys: ContentKeys,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    pub arweave: Arc<dyn ArweavePort>,
    pub settings: ArweaveSettings,
}

impl ArchiveJobPorts {
    /// The ports of `s` with `arweave` and `settings`.
    pub fn new(s: &Services, arweave: Arc<dyn ArweavePort>, settings: ArweaveSettings) -> Self {
        Self {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            arweave,
            settings,
        }
    }
}

/// The upload job of a just-confirmed `archive`.
pub fn job(id: JobId, archive: &ArweaveArchive) -> NewJob {
    NewJob {
        id,
        tenant: archive.tenant,
        kind: KIND.to_owned(),
        payload: json!({ "archive": archive.id.to_string() }),
        run_at: archive.created_at,
        max_attempts: u32::MAX,
        dedup_key: Some(archive.id.to_string()),
    }
}

/// The `arweave.upload` handler.
#[derive(Debug)]
pub struct UploadJob {
    ports: ArchiveJobPorts,
}

impl UploadJob {
    pub fn new(ports: ArchiveJobPorts) -> Self {
        Self { ports }
    }

    async fn upload(&self, tenant: TenantId, id: ArchiveId) -> Result<(), AppError> {
        let Some(item) = self.prepare(tenant, id).await? else {
            return Ok(());
        };
        let submission = self.ports.arweave.submit(vec![item]).await?;
        self.record(tenant, id, submission).await
    }

    /// The item of a `pending` archive; `None` when there is nothing (left) to upload.
    async fn prepare(&self, tenant: TenantId, id: ArchiveId) -> Result<Option<DataItem>, AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let archive = tx.arweave_archives().get(tenant, id).await?;
        let Some(archive) = archive.filter(|a| a.state == ArchiveState::Pending) else {
            return Ok(None);
        };
        let blob = tx.blobs().get(tenant, archive.blob).await?;
        let readable = match &blob {
            Some(blob) => !is_shredded(&mut *tx, blob).await?,
            None => false,
        };
        let (Some(blob), true) = (blob, readable) else {
            let now = self.ports.clock.now();
            poll::fail_archive(&mut *tx, archive, "content_destroyed", now).await?;
            tx.commit().await?;
            return Ok(None);
        };
        let mime_type = match archive.mode {
            ArchiveMode::Full => None,
            ArchiveMode::Anchor => {
                let version = tx.version_history().get(tenant, archive.version).await?;
                Some(version.map_or_else(default_mime, |v| v.mime_type))
            }
        };
        drop(tx);
        let item = match mime_type {
            None => self.full_item(blob).await?,
            Some(mime_type) => self.anchor_item(&blob, mime_type).await?,
        };
        Ok(Some(item))
    }

    async fn full_item(&self, blob: Blob) -> Result<DataItem, AppError> {
        let stored = self.ports.blobs.head(&blob.object_key).await?.size;
        let source = CiphertextSource::new(self.ports.blobs.clone(), &blob.object_key, stored);
        Ok(DataItem {
            tags: ciphertext_tags(&blob),
            data: ItemData::Ciphertext(source),
        })
    }

    async fn anchor_item(&self, blob: &Blob, mime_type: String) -> Result<DataItem, AppError> {
        let p = &self.ports;
        let sha256 = anchor_file::plaintext_sha256(&*p.blobs, &p.keys, &*p.uow, blob).await?;
        let proof = AnchorProof {
            sha256,
            size: blob.size,
            mime_type,
            at: p.clock.now(),
        };
        Ok(DataItem {
            tags: AnchorProof::tags(),
            data: ItemData::Bytes(proof.to_bytes()?),
        })
    }

    /// Marks the archive `submitted` and queues its first poll.
    async fn record(
        &self,
        tenant: TenantId,
        id: ArchiveId,
        submission: Submission,
    ) -> Result<(), AppError> {
        let now = self.ports.clock.now();
        let item = submission
            .item_ids
            .first()
            .cloned()
            .ok_or_else(|| AppError::internal("the submission returned no item ID"))?;
        let mut tx = self.ports.uow.begin().await?;
        let archive = tx.arweave_archives().get_for_update(tenant, id).await?;
        let Some(mut archive) = archive.filter(|a| a.state == ArchiveState::Pending) else {
            return Ok(());
        };
        archive.state = ArchiveState::Submitted;
        archive.item_id = Some(item);
        archive.bundle_tx = submission.bundle_tx;
        archive.submitted_at = Some(now);
        archive.updated_at = now;
        tx.arweave_archives().update(&archive).await?;
        let run_at = after(now, self.ports.settings.poll_interval)?;
        let poll = poll::job(JobId::from_uuid(self.ports.ids.next()), &archive, run_at);
        tx.jobs().enqueue(&poll).await?;
        tx.commit().await
    }

    /// The last attempt failed: the archive fails and its credits are refunded.
    async fn give_up(&self, tenant: TenantId, id: ArchiveId) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let archive = tx.arweave_archives().get_for_update(tenant, id).await?;
        if let Some(archive) = archive.filter(|a| a.state == ArchiveState::Pending) {
            let now = self.ports.clock.now();
            poll::fail_archive(&mut *tx, archive, "upload_failed", now).await?;
        }
        tx.commit().await
    }
}

#[async_trait]
impl JobHandler for UploadJob {
    fn kind(&self) -> &str {
        KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let id = job.payload["archive"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(ArchiveId::from_uuid)
            .ok_or_else(|| JobError::permanent("the payload names no archive"))?;
        match self.upload(job.tenant, id).await {
            Ok(()) => Ok(()),
            Err(err) if job.attempts >= job.max_attempts => {
                self.give_up(job.tenant, id).await?;
                Err(JobError::permanent(format!(
                    "archive {id} failed after {} tries: {}: {}",
                    job.attempts,
                    err.code().as_str(),
                    err.detail()
                )))
            }
            Err(err) => Err(err.into()),
        }
    }
}

/// The tags of a full archive: what a reader needs to know the bytes are Rustdrive
/// ciphertext, and nothing about the content.
pub fn ciphertext_tags(blob: &Blob) -> Vec<Tag> {
    vec![
        Tag::new("Content-Type", "application/octet-stream"),
        Tag::new("App-Name", "Rustdrive"),
        Tag::new("Encrypted", "true"),
        Tag::new("Cipher", blob.cipher.as_str()),
        Tag::new("Key-Version", blob.kek_version.0.to_string()),
        Tag::new("Segment-Size", blob.segment_size.to_string()),
    ]
}

fn default_mime() -> String {
    "application/octet-stream".to_owned()
}

/// `at` plus `delay`.
pub(super) fn after(at: Timestamp, delay: std::time::Duration) -> Result<Timestamp, AppError> {
    let delay = time::Duration::try_from(delay).map_err(AppError::internal)?;
    Ok(at + delay)
}
