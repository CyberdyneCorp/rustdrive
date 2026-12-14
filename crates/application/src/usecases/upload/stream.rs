//! Uploads from a protocol request body (decision C8 of D-4a.6): S3 `PutObject`, S3 multipart
//! completion and WebDAV `PUT`.
//!
//! A body of at most `simple_upload_max_bytes` is a simple upload (convergent DEK, dedup). A
//! larger one drives an internal resumable session: the whole body is its one, final chunk,
//! which the staging writer encrypts part by part with bounded memory, renewing the session's
//! lease as it goes. So nothing new stores content: commit, versions, events, audit and the
//! pre-commit hook are the uploads' own.

use rustdrive_domain::{Scope, UploadTarget};

use super::resumable::{Chunk, CreateUpload, Progress, append_chunk, create_upload};
use super::simple::{SimpleUpload, Uploaded, simple_upload_declared};
use super::terminate_upload;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::blob_store::ByteStream;
use crate::usecases::Services;

/// A body of known length and where it goes.
pub struct StreamUpload {
    pub target: UploadTarget,
    pub mime_type: String,
    /// The body's length (`Content-Length`, checked by the protocol layer). It picks the upload
    /// path; the resumable session also refuses a body of another length.
    pub len: u64,
    pub body: ByteStream,
}

impl std::fmt::Debug for StreamUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamUpload")
            .field("target", &self.target)
            .field("mime_type", &self.mime_type)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Stores the body as a new file or a new version, like [`super::simple_upload`] or a resumable
/// upload of the same bytes would. Fails like them; a failed resumable session is ended, so
/// it leaves nothing staged.
pub async fn stream_upload(
    s: &Services,
    ctx: &RequestContext,
    cmd: StreamUpload,
) -> Result<Uploaded, AppError> {
    ctx.require_scope(Scope::Write)?;
    let StreamUpload {
        target,
        mime_type,
        len,
        body,
    } = cmd;
    if len <= s.settings.simple_upload_max_bytes {
        let simple = SimpleUpload {
            target,
            mime_type,
            body,
        };
        return simple_upload_declared(s, ctx, simple, Some(len)).await;
    }
    let create = CreateUpload {
        target,
        length: len,
        mime_type,
    };
    let created = create_upload(s, ctx, create).await?;
    let chunk = Chunk {
        upload: created.id,
        offset: 0,
        len,
        body,
    };
    match append_chunk(s, ctx, chunk).await {
        Ok(progress) => uploaded(s, ctx, &progress).await,
        Err(err) => {
            // The chunk's error is what the caller needs; the expiry job retries the cleanup.
            let _ = terminate_upload(s, ctx, created.id).await;
            Err(err)
        }
    }
}

/// The file and version a completed session committed.
async fn uploaded(
    s: &Services,
    ctx: &RequestContext,
    progress: &Progress,
) -> Result<Uploaded, AppError> {
    let missing = || AppError::internal("a completed upload names no file");
    let file = progress.file.ok_or_else(missing)?;
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(ctx.tenant, file).await?.ok_or_else(missing)?;
    let current = node.current_version.ok_or_else(missing)?;
    let version = tx
        .version_history()
        .get(ctx.tenant, current)
        .await?
        .ok_or_else(missing)?;
    let ids = [node.id];
    let starred = tx.stars().starred_among(ctx.tenant, &ctx.subject, &ids);
    let starred = !starred.await?.is_empty();
    Ok(Uploaded {
        node,
        version,
        starred,
    })
}
