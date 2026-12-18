//! The `thumbnail` job (TH5, TH7, TH8, TH13): makes the thumbnail of one content at one size.
//!
//! 1. Reads the source while it is active and referenced, and its record: nothing to do once
//!    a picture exists, or a refusal or a failure stands for this decoder ([`load`]). A source
//!    whose key was shredded is left alone.
//! 2. Streams the decrypted content into the [`ThumbnailRenderer`], with no transaction open.
//!    A refusal that is the file's fault is the outcome; a timeout or a failure that is not
//!    (storage, the sandbox) fails the attempt, which is retried with backoff.
//! 3. Encrypts the picture in memory with a random key under the tenant's active KEK and stores
//!    it with one `put` at a random key.
//! 4. Commits under the locks of TH8: the source's blob row and the KEKs that wrap its key and
//!    the picture's are locked, and the result is stored only while the source is active and
//!    referenced and neither KEK is destroyed, so a shred or a collection racing the decode
//!    either sees the record and drops it, or is seen here. (After a tenant shred the picture
//!    is wrapped by the fresh KEK; the source's destroyed one refuses it.) The picture becomes a blob with one
//!    reference and the record names it. The same transaction deletes up to 100 of the tenant's
//!    `thumbnail` jobs that succeeded more than a day ago.
//!
//! A picture whose commit does not happen is deleted from the store at once (deletion path
//! P33). The last attempt of a job decodes nothing: it records the failure, `timeout` or
//! `error`, so a file that kills workers is not decoded forever, and a request may try again
//! after an hour.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_domain::{
    Blob, BlobId, BlobState, KekVersion, TenantId, Thumbnail, ThumbnailOutcome, ThumbnailReason,
    ThumbnailSize,
};
use uuid::Uuid;

use super::THUMBNAIL_KIND;
use crate::content::{
    ContentKeys, Dek, WriteKeys, read_range, reference_thumbnail, seal, small_blob,
};
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler};
use crate::ports::blob_store::{BlobError, ByteStream};
use crate::ports::job_queue::Job;
use crate::ports::{BlobStore, Clock, IdGen, RenderedThumbnail, Rendering, ThumbnailRenderer};
use crate::thumbnails::metrics::{record_decode, record_error};
use crate::uow::{Tx, UnitOfWork};

/// Succeeded `thumbnail` jobs older than this are deleted by later commits (TH13).
const KEEP_SUCCEEDED: Duration = Duration::from_hours(24);
/// How many a commit deletes at most.
const PRUNE_BATCH: u16 = 100;

/// Runs `thumbnail` jobs.
#[derive(Clone)]
pub struct ThumbnailJob {
    uow: Arc<dyn UnitOfWork>,
    store: Arc<dyn BlobStore>,
    keys: ContentKeys,
    renderer: Arc<dyn ThumbnailRenderer>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
}

impl fmt::Debug for ThumbnailJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailJob")
            .field("renderer", &self.renderer)
            .finish_non_exhaustive()
    }
}

/// What a job makes: one content's thumbnail at one size.
#[derive(Debug, Clone, Copy)]
struct Target {
    tenant: TenantId,
    source: BlobId,
    size: ThumbnailSize,
}

impl Target {
    fn of(job: &Job) -> Result<Self, JobError> {
        let source = job.payload["source"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            .map(BlobId::from_uuid);
        let size = job.payload["size"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .and_then(ThumbnailSize::new);
        match (source, size) {
            (Some(source), Some(size)) => Ok(Self {
                tenant: job.tenant,
                source,
                size,
            }),
            _ => Err(JobError::permanent("the payload names no source and size")),
        }
    }

    fn record(
        &self,
        outcome: ThumbnailOutcome,
        decoder_version: u32,
        job: &ThumbnailJob,
    ) -> Thumbnail {
        Thumbnail {
            tenant: self.tenant,
            source: self.source,
            size: self.size,
            outcome,
            decoder_version,
            created_at: job.clock.now(),
        }
    }
}

/// The source to decode, with its key.
struct Source {
    blob: Blob,
    dek: Dek,
}

/// A decode that ended with something to record.
enum Decoded {
    Picture(RenderedThumbnail),
    Refused(ThumbnailReason),
}

/// The encrypted picture, stored at its own key and not committed yet.
struct Stored {
    blob: Blob,
    width: u16,
    height: u16,
}

impl ThumbnailJob {
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        store: Arc<dyn BlobStore>,
        keys: ContentKeys,
        renderer: Arc<dyn ThumbnailRenderer>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
    ) -> Self {
        Self {
            uow,
            store,
            keys,
            renderer,
            clock,
            ids,
        }
    }

    /// The source and its key, unless there is nothing to do.
    async fn load(&self, target: &Target) -> Result<Option<Source>, JobError> {
        let mut tx = self.uow.begin().await?;
        let blob = tx.blobs().get(target.tenant, target.source).await?;
        let Some(blob) = blob.filter(|b| b.state == BlobState::Active && b.refcount > 0) else {
            return Ok(None);
        };
        if !self.needs_attempt(tx.as_mut(), target).await? {
            return Ok(None);
        }
        match self.keys.dek_for_blob(tx.tenants(), &blob).await {
            Ok(dek) => Ok(Some(Source { blob, dek })),
            Err(err) if err.is(ErrorCode::ContentDestroyed) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Whether the record, if any, lets this decoder try (TH5): no second decode of a refused
    /// file by the same decoder.
    async fn needs_attempt(&self, tx: &mut dyn Tx, target: &Target) -> Result<bool, AppError> {
        let found = tx
            .thumbnails()
            .find(target.tenant, target.source, target.size)
            .await?;
        let version = self.renderer.decoder_version();
        Ok(found.is_none_or(|t| t.needs_attempt(version, self.clock.now())))
    }

    /// Streams the decrypted source into the renderer.
    async fn decode(&self, target: &Target, source: &Source) -> Result<Decoded, JobError> {
        let plain = read_range(&*self.store, &source.blob, &source.dek, 0..source.blob.size)
            .await?
            .map(|chunk| chunk.map_err(|e| BlobError::Transport(e.to_string())));
        let content: ByteStream = Box::pin(plain);
        let started = Instant::now();
        let rendered = self
            .renderer
            .render(content, source.blob.size, target.size)
            .await;
        let took = started.elapsed();
        match rendered {
            Ok(Rendering::Ready(picture)) => {
                record_decode(None, took);
                Ok(Decoded::Picture(picture))
            }
            Ok(Rendering::Refused(reason)) => {
                record_decode(Some(reason), took);
                refused(reason)
            }
            Err(err) => {
                record_error();
                Err(JobError::retry(format!("error: {}", err.detail())))
            }
        }
    }

    /// Records `decoded`: a refusal, or the picture once stored.
    async fn keep(&self, target: &Target, decoded: Decoded) -> Result<(), JobError> {
        let version = self.renderer.decoder_version();
        match decoded {
            Decoded::Refused(reason) => {
                let outcome = ThumbnailOutcome::without_picture(reason, self.clock.now());
                let record = target.record(outcome, version, self);
                self.record_without_picture(target, &record).await
            }
            Decoded::Picture(picture) => {
                let (stored, kek) = self.put(target, &picture).await?;
                let outcome = ThumbnailOutcome::Ready {
                    blob: stored.blob.id,
                    width: stored.width,
                    height: stored.height,
                };
                let record = target.record(outcome, version, self);
                let committed = self.commit_picture(&stored.blob, kek, &record).await;
                if !matches!(committed, Ok(true)) {
                    self.discard(&stored.blob.object_key).await;
                }
                committed.map(drop).map_err(JobError::from)
            }
        }
    }

    /// Encrypts `picture` and stores it at a random key of the tenant; returns it with the KEK
    /// version that wraps its key.
    async fn put(
        &self,
        target: &Target,
        picture: &RenderedThumbnail,
    ) -> Result<(Stored, KekVersion), AppError> {
        let keys = self.write_keys(target.tenant).await?;
        let dek = WriteKeys::random_dek()?;
        let header = keys.header()?;
        let sealed = Bytes::from(seal(&dek, header.clone(), &picture.jpeg)?);
        let object_key = keys.random_object_key()?;
        let id = BlobId::from_uuid(self.ids.next());
        let len = sealed.len() as u64;
        let body: ByteStream = Box::pin(futures::stream::iter([Ok(sealed)]));
        self.store.put(&object_key, body, len).await?;
        let size = picture.jpeg.len() as u64;
        let at = self.clock.now();
        let blob = small_blob(
            &keys,
            (id, object_key),
            &header,
            keys.wrap_dek(&dek)?,
            size,
            at,
        );
        let stored = Stored {
            blob,
            width: picture.width,
            height: picture.height,
        };
        Ok((stored, keys.kek_version()))
    }

    async fn write_keys(&self, tenant: TenantId) -> Result<WriteKeys, AppError> {
        let mut tx = self.uow.begin().await?;
        self.keys.for_writing(tx.tenants(), tenant).await
    }

    /// Commits the picture under the locks of TH8. `false`, and nothing changes, when the
    /// source may no longer have a thumbnail or another job recorded a picture first.
    async fn commit_picture(
        &self,
        picture: &Blob,
        kek: KekVersion,
        record: &Thumbnail,
    ) -> Result<bool, AppError> {
        let tenant = record.tenant;
        let mut tx = self.uow.begin().await?;
        if !tx
            .thumbnails()
            .lock_source(tenant, record.source, kek)
            .await?
        {
            return Ok(false);
        }
        self.keep_object(tx.as_mut(), picture).await?;
        tx.blobs().insert_or_get(picture).await?;
        reference_thumbnail(tx.as_mut(), tenant, picture.id).await?;
        if !tx.thumbnails().record(record).await? {
            return Ok(false);
        }
        self.prune(tx.as_mut(), tenant).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Takes the picture's object-key lock, as every new blob does (blob GC), and checks that
    /// the object is there.
    async fn keep_object(&self, tx: &mut dyn Tx, picture: &Blob) -> Result<(), AppError> {
        tx.blobs()
            .lock_object_key(picture.tenant, &picture.object_key)
            .await?;
        self.store.head(&picture.object_key).await?;
        Ok(())
    }

    /// Records a decode without a picture, under the same lock as a picture: a record of a
    /// shredded source would outlive the shred's drop.
    async fn record_without_picture(
        &self,
        target: &Target,
        record: &Thumbnail,
    ) -> Result<(), JobError> {
        let mut tx = self.uow.begin().await?;
        let source = tx.blobs().get(target.tenant, target.source).await?;
        let Some(source) = source else {
            return Ok(());
        };
        let thumbnails = tx.thumbnails();
        if !thumbnails
            .lock_source(target.tenant, target.source, source.kek_version)
            .await?
        {
            return Ok(());
        }
        if !self.needs_attempt(tx.as_mut(), target).await? {
            return Ok(());
        }
        tx.thumbnails().record(record).await?;
        self.prune(tx.as_mut(), target.tenant).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deletes up to [`PRUNE_BATCH`] of the tenant's old succeeded `thumbnail` jobs.
    async fn prune(&self, tx: &mut dyn Tx, tenant: TenantId) -> Result<(), AppError> {
        let before = self.clock.now() - KEEP_SUCCEEDED;
        tx.jobs()
            .prune_succeeded(tenant, THUMBNAIL_KIND, before, PRUNE_BATCH)
            .await?;
        Ok(())
    }

    /// Removes a picture that was never committed (P33). A failure leaves an orphan for blob
    /// reconciliation.
    async fn discard(&self, object_key: &str) {
        if let Err(err) = self.store.delete(object_key).await {
            tracing::warn!(error = %err, "an uncommitted thumbnail stays until reconciliation");
        }
    }

    /// The last attempt: records the failure the earlier ones met and decodes nothing.
    async fn give_up(&self, target: &Target, job: &Job) -> Result<(), JobError> {
        let reason = last_reason(job);
        let outcome = ThumbnailOutcome::without_picture(reason, self.clock.now());
        let record = target.record(outcome, self.renderer.decoder_version(), self);
        self.record_without_picture(target, &record).await
    }
}

/// A refusal is recorded when it is the file's fault; a timeout fails the attempt.
fn refused(reason: ThumbnailReason) -> Result<Decoded, JobError> {
    if reason.is_the_files_fault() {
        Ok(Decoded::Refused(reason))
    } else {
        Err(JobError::retry(format!(
            "{reason}: the decode did not finish"
        )))
    }
}

/// Whether this is the last of several attempts, which only records.
fn is_last_attempt(job: &Job) -> bool {
    job.attempts > 1 && job.attempts >= job.max_attempts
}

/// The reason the previous attempt failed: a timeout, or `error` for anything else (a lost
/// worker, storage).
fn last_reason(job: &Job) -> ThumbnailReason {
    let named = job
        .last_error
        .as_deref()
        .and_then(|e| e.split_once(':'))
        .and_then(|(reason, _)| ThumbnailReason::parse(reason));
    match named {
        Some(ThumbnailReason::Timeout) => ThumbnailReason::Timeout,
        _ => ThumbnailReason::Error,
    }
}

#[async_trait]
impl JobHandler for ThumbnailJob {
    fn kind(&self) -> &str {
        THUMBNAIL_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let target = Target::of(job)?;
        if is_last_attempt(job) {
            return self.give_up(&target, job).await;
        }
        let Some(source) = self.load(&target).await? else {
            return Ok(());
        };
        let decoded = self.decode(&target, &source).await?;
        self.keep(&target, decoded).await
    }
}
