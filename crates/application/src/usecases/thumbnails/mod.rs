//! Thumbnails (change `thumbnails-previews`, decisions TH5 to TH8 and TH12): asking for one, the
//! `thumbnail` job that makes it, and the operator's purge.
//!
//! A request has two steps, like a download, so an interface can answer a conditional request
//! before it touches blob storage:
//!
//! 1. [`request_thumbnail`] checks read access through the download's `locate` (404 and an
//!    audited denial without it, 410 `content_destroyed` after a shred) and looks up the record
//!    of the current version's content. A picture answers [`ThumbnailAnswer::Ready`]. No record,
//!    or one that may be tried again ([`rustdrive_domain::Thumbnail::needs_attempt`]), queues
//!    one `thumbnail` job per content and size ([`thumbnail_job`], deduplicated) and answers
//!    [`ThumbnailAnswer::Pending`]. A file that does not qualify, a refusal, a failure within
//!    its hour and thumbnails turned off answer 404 `no_thumbnail`.
//! 2. [`read_thumbnail`] decrypts the picture, at most 256 KiB.
//!
//! A quarantined file is missing from every lookup, so it cannot be asked for: it is first
//! decoded once its scan passes.

use std::fmt;

use bytes::Bytes;
use rustdrive_domain::{
    Blob, BlobId, JobId, Node, NodeId, TenantId, Thumbnail, ThumbnailOutcome, ThumbnailSize,
    Timestamp, VersionId,
};
use serde_json::json;

use crate::content::read_whole;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::MAX_THUMBNAIL_BYTES;
use crate::ports::job_queue::NewJob;
use crate::thumbnails::metrics::{RequestResult, record_request};
use crate::usecases::Services;
use crate::usecases::download::{self, FileContent};

mod job;
mod purge;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;
#[cfg(test)]
mod tests;

pub use job::ThumbnailJob;
pub use purge::{PURGE_BATCH, PurgeReport, purge_thumbnails};

/// The job kind.
pub const THUMBNAIL_KIND: &str = "thumbnail";
/// Attempts of one `thumbnail` job; the last only records the failure (TH5).
pub const MAX_ATTEMPTS: u32 = 3;
/// Decodes at once across the shard's workers (`jobs.kinds.thumbnail.max_running`, TH5).
pub const MAX_RUNNING: u32 = 2;

/// The job that makes the thumbnail of `source` at `size`. One per content and size is queued
/// at a time.
pub fn thumbnail_job(
    id: JobId,
    tenant: TenantId,
    source: BlobId,
    size: ThumbnailSize,
    now: Timestamp,
) -> NewJob {
    NewJob {
        id,
        tenant,
        kind: THUMBNAIL_KIND.to_owned(),
        payload: json!({ "source": source.to_string(), "size": size.get() }),
        run_at: now,
        max_attempts: MAX_ATTEMPTS,
        dedup_key: Some(format!("{source}:{size}")),
    }
}

/// A readable file's picture, ready to be read.
pub struct ThumbnailContent {
    /// The file, as the caller may read it.
    pub node: Node,
    /// The version it shows: the file's current one.
    pub version: VersionId,
    pub size: ThumbnailSize,
    pub width: u16,
    pub height: u16,
    picture: Blob,
}

impl ThumbnailContent {
    /// The picture's length in bytes.
    pub fn len(&self) -> u64 {
        self.picture.size
    }

    pub fn is_empty(&self) -> bool {
        self.picture.size == 0
    }
}

impl fmt::Debug for ThumbnailContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailContent")
            .field("node", &self.node.id)
            .field("version", &self.version)
            .field("size", &self.size)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// The answer to a request for a readable file.
#[derive(Debug)]
pub enum ThumbnailAnswer {
    Ready(Box<ThumbnailContent>),
    /// A job makes it: ask again (202 with `Retry-After`).
    Pending,
}

/// The thumbnail of `node`'s current version, for a caller who may read it (TH6, TH9).
///
/// Fails like a download's `locate` (`not_found`, audited, without access; `content_destroyed`
/// after a shred), and with `no_thumbnail` when there is none and none will be made.
pub async fn request_thumbnail(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
) -> Result<ThumbnailAnswer, AppError> {
    let content = download::locate(s, ctx, node, None).await?;
    answer(s, &content).await
}

/// The answer for `content`, whose access was decided by the caller; counted in
/// `rustdrive_thumbnail_requests_total`.
pub(crate) async fn answer(
    s: &Services,
    content: &FileContent,
) -> Result<ThumbnailAnswer, AppError> {
    let answered = look_up(s, content).await;
    let result = match &answered {
        Ok(ThumbnailAnswer::Ready(_)) => Some(RequestResult::Hit),
        Ok(ThumbnailAnswer::Pending) => Some(RequestResult::Pending),
        Err(err) if err.is(ErrorCode::NoThumbnail) => Some(RequestResult::None),
        Err(_) => None,
    };
    if let Some(result) = result {
        record_request(result);
    }
    answered
}

async fn look_up(s: &Services, content: &FileContent) -> Result<ThumbnailAnswer, AppError> {
    let settings = &s.settings.thumbnails;
    let decoder = settings
        .active_decoder()
        .filter(|_| settings.offers(&content.node))
        .ok_or_else(AppError::no_thumbnail)?;
    let (tenant, source, size) = (
        content.node.tenant,
        content.blob().id,
        ThumbnailSize::DEFAULT,
    );
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    match tx.thumbnails().find(tenant, source, size).await? {
        Some(Thumbnail {
            outcome:
                ThumbnailOutcome::Ready {
                    blob,
                    width,
                    height,
                },
            ..
        }) => {
            let picture = tx.blobs().get(tenant, blob).await?;
            let picture =
                picture.ok_or_else(|| AppError::internal("a thumbnail's picture is missing"))?;
            return Ok(ThumbnailAnswer::Ready(Box::new(ThumbnailContent {
                node: content.node.clone(),
                version: content.version.id,
                size,
                width,
                height,
                picture,
            })));
        }
        Some(record) if !record.needs_attempt(decoder, now) => {
            return Err(AppError::no_thumbnail());
        }
        _ => {}
    }
    let id = JobId::from_uuid(s.ids.next());
    tx.jobs()
        .enqueue(&thumbnail_job(id, tenant, source, size, now))
        .await?;
    tx.commit().await?;
    Ok(ThumbnailAnswer::Pending)
}

/// The picture's bytes, a JPEG, verified. `content_destroyed` if its key is gone.
pub async fn read_thumbnail(s: &Services, content: &ThumbnailContent) -> Result<Bytes, AppError> {
    let dek = {
        let mut tx = s.uow.begin().await?;
        s.keys.dek_for_blob(tx.tenants(), &content.picture).await?
    };
    let max = MAX_THUMBNAIL_BYTES as u64;
    read_whole(&*s.blobs, &content.picture, &dek, max).await
}
