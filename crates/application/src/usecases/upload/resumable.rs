//! Resumable uploads (tus 1.0 core, creation and termination): durable state, so any node
//! takes the next chunk.

use std::sync::Arc;

use futures::StreamExt;
use rustdrive_crypto::Kek;
use rustdrive_domain::UploadTarget;
use rustdrive_domain::{NodeId, Scope, Timestamp, Upload, UploadId, UploadPart, UploadState};

use super::finish::complete;
use super::lease::Lease;
use super::state::{self, Saved};
use super::target;
use crate::content::{
    Dek, Header, StagingCheckpoint, StagingWriter, WriteKeys, cipher_kind, crypto_err,
};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::BlobStore;
use crate::ports::blob_store::{BlobError, ByteStream, CompletedPart, UploadId as MultipartId};
use crate::quota::{self, Meter};
use crate::uow::Tx;
use crate::usecases::Services;

/// `POST /v1/uploads`: what to upload and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateUpload {
    pub target: UploadTarget,
    /// Total size in bytes (`Upload-Length`).
    pub length: u64,
    pub mime_type: String,
}

/// Where an upload stands (`Upload-Offset`, `Upload-Length`, `Upload-Expires`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub id: UploadId,
    pub offset: u64,
    pub length: u64,
    pub expires_at: Timestamp,
    /// The file the upload created or added a version to, once committed.
    pub file: Option<NodeId>,
}

/// `PATCH /v1/uploads/{id}`: `len` bytes of `body` at `offset`.
pub struct Chunk {
    pub upload: UploadId,
    pub offset: u64,
    /// The chunk's size (`Content-Length`), checked before anything is stored.
    pub len: u64,
    pub body: ByteStream,
}

impl std::fmt::Debug for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chunk")
            .field("upload", &self.upload)
            .field("offset", &self.offset)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Starts an upload of `length` bytes, reserving them in the tenant's and the caller's usage
/// until the upload commits, is terminated or expires. A zero-length upload commits at once.
///
/// Fails with `payload_too_large` above the resumable limit, `quota_exceeded` when `length`
/// does not fit the tenant's limit or the caller's cap (nothing is created), and like a simple
/// upload when the target cannot take the file.
pub async fn create_upload(
    s: &Services,
    ctx: &RequestContext,
    cmd: CreateUpload,
) -> Result<Progress, AppError> {
    ctx.require_scope(Scope::Write)?;
    if cmd.length > s.settings.upload_max_bytes {
        return Err(AppError::new(
            ErrorCode::PayloadTooLarge,
            format!("uploads take at most {} bytes", s.settings.upload_max_bytes),
        ));
    }
    target::authorize(s, ctx, &cmd.target).await?;
    let mut tx = s.uow.begin().await?;
    target::locate(tx.tree(), ctx.tenant, &cmd.target, s.settings.max_depth).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let upload = new_upload(s, ctx, &write, cmd)?;
    // The session reserves its declared length until it commits, ends or expires (Q10).
    let meter = Meter::new(
        &s.settings.quotas.levels,
        Some(&ctx.subject),
        upload.created_at,
    );
    quota::reserve(tx.as_mut(), meter, ctx.tenant, &ctx.subject, upload.length).await?;
    tx.uploads().insert(&upload).await?;
    tx.commit().await?;
    if upload.length == 0 {
        let empty: ByteStream = Box::pin(futures::stream::empty());
        let chunk = Chunk {
            upload: upload.id,
            offset: 0,
            len: 0,
            body: empty,
        };
        return append_chunk(s, ctx, chunk).await;
    }
    Ok(progress(&upload))
}

fn new_upload(
    s: &Services,
    ctx: &RequestContext,
    write: &WriteKeys,
    cmd: CreateUpload,
) -> Result<Upload, AppError> {
    let id = UploadId::from_uuid(s.ids.next());
    let now = s.clock.now();
    Ok(Upload {
        id,
        tenant: ctx.tenant,
        created_by: ctx.subject.clone(),
        target: cmd.target,
        mime_type: cmd.mime_type,
        length: cmd.length,
        offset: 0,
        staging_key: write.staging_key(&id.as_uuid().simple().to_string()),
        multipart_id: None,
        parts: Vec::new(),
        // A random DEK: chunks may arrive on any node, before the content hash is known (A7).
        wrapped_dek: write.wrap_dek(&WriteKeys::random_dek()?)?,
        kek_version: write.kek_version(),
        cipher: write.cipher(),
        sealed_state: Vec::new(),
        state: UploadState::Active,
        created_at: now,
        updated_at: now,
        expires_at: now + s.settings.upload_expiry,
    })
}

/// The upload's progress (`HEAD`). An upload whose bytes are all stored but whose commit
/// failed is committed now, so a client that retries after a 5xx finishes it.
pub async fn upload_progress(
    s: &Services,
    ctx: &RequestContext,
    id: UploadId,
) -> Result<Progress, AppError> {
    ctx.require_scope(Scope::Write)?;
    let upload = owned(s, ctx, id).await?;
    settled(s, ctx, &upload).await
}

/// Appends a chunk at the stored offset. The final chunk commits the file.
///
/// Fails with `not_found` for an upload of another user, `offset_mismatch` (409) when
/// `offset` is not the stored offset, `conflict` (409) while another request appends to the
/// upload, `invalid_request` when a chunk that does not end the upload is not a multiple of
/// 5 MiB, `payload_too_large` past `Upload-Length`. A refused or failed chunk leaves the
/// stored offset as it was.
pub async fn append_chunk(
    s: &Services,
    ctx: &RequestContext,
    chunk: Chunk,
) -> Result<Progress, AppError> {
    ctx.require_scope(Scope::Write)?;
    let upload = owned(s, ctx, chunk.upload).await?;
    check_chunk(&upload, chunk.offset, chunk.len)?;
    if upload.state != UploadState::Active {
        return settled(s, ctx, &upload).await;
    }
    target::authorize(s, ctx, &upload.target).await?;
    let mut started = match start_chunk(s, ctx, (chunk.upload, chunk.offset, chunk.len)).await? {
        Ok(started) => started,
        Err(upload) => return settled(s, ctx, &upload).await,
    };
    let upload = started.upload.clone();
    let stored = match store_chunk(s, &mut started, chunk).await {
        Ok(stored) => stored,
        Err(err) => {
            started.lease.release(s).await;
            return Err(err);
        }
    };
    if let Err(err) = started.lease.save(s, &upload, &stored).await {
        release_new_multipart(&*s.blobs, &upload, &stored).await;
        started.lease.release(s).await;
        return Err(err);
    }
    settled(s, ctx, &stored).await
}

/// Ends an upload and releases what it staged. A committed file stays.
pub async fn terminate_upload(
    s: &Services,
    ctx: &RequestContext,
    id: UploadId,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    owned(s, ctx, id).await?;
    let mut tx = s.uow.begin().await?;
    let upload = locked(tx.as_mut(), ctx, id).await?;
    release_upload(&*s.blobs, &upload).await?;
    tx.uploads().delete(ctx.tenant, id).await?;
    let meter = Meter::new(&s.settings.quotas.levels, Some(&ctx.subject), s.clock.now());
    end_reservation(tx.as_mut(), meter, &upload).await?;
    tx.commit().await
}

/// Frees the reservation of a session deleted before it committed (Q10): an `active` or
/// `committing` session holds its declared length; a completed one holds nothing.
pub(super) async fn end_reservation(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    upload: &Upload,
) -> Result<(), AppError> {
    if !reserves(upload.state) {
        return Ok(());
    }
    quota::unreserve(tx, meter, upload.tenant, &upload.created_by, upload.length).await
}

/// Whether a session in `state` holds a reservation: the reconcile sums the same states.
pub(crate) fn reserves(state: UploadState) -> bool {
    matches!(state, UploadState::Active | UploadState::Committing)
}

/// The caller's own upload; any other (another user's, another tenant's) is `not_found`.
async fn owned(s: &Services, ctx: &RequestContext, id: UploadId) -> Result<Upload, AppError> {
    let mut tx = s.uow.begin().await?;
    let upload = tx.uploads().get(ctx.tenant, id).await?;
    drop(tx);
    mine(ctx, upload)
}

/// Like [`owned`], locked until the transaction ends.
pub(super) async fn locked(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: UploadId,
) -> Result<Upload, AppError> {
    let upload = tx.uploads().get_for_update(ctx.tenant, id).await?;
    mine(ctx, upload)
}

/// Like [`owned`], in `tx`.
pub(super) async fn current(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: UploadId,
) -> Result<Upload, AppError> {
    let upload = tx.uploads().get(ctx.tenant, id).await?;
    mine(ctx, upload)
}

fn mine(ctx: &RequestContext, upload: Option<Upload>) -> Result<Upload, AppError> {
    upload
        .filter(|u| u.created_by == ctx.subject && u.state != UploadState::Aborted)
        .ok_or_else(AppError::not_found)
}

/// The answer for an upload that takes no more bytes now: commit it if that is pending.
async fn settled(
    s: &Services,
    ctx: &RequestContext,
    upload: &Upload,
) -> Result<Progress, AppError> {
    match upload.state {
        UploadState::Committing => complete(s, ctx, upload).await,
        _ => Ok(progress(upload)),
    }
}

/// tus rules for a chunk, checked before any byte is read.
fn check_chunk(upload: &Upload, offset: u64, len: u64) -> Result<(), AppError> {
    if offset != upload.offset {
        return Err(AppError::new(
            ErrorCode::OffsetMismatch,
            format!("the upload continues at offset {}", upload.offset),
        ));
    }
    if upload.offset.saturating_add(len) > upload.length {
        return Err(AppError::new(
            ErrorCode::PayloadTooLarge,
            "the chunk runs past Upload-Length",
        ));
    }
    if !upload.chunk_size_allowed(len) {
        return Err(AppError::invalid(
            "every chunk but the last must be a multiple of 5 MiB (Rustdrive-Chunk-Multiple)",
        ));
    }
    Ok(())
}

/// A chunk that holds the upload's lease, with the keys it encrypts and seals under.
struct Started {
    upload: Upload,
    lease: Lease,
    dek: Dek,
    kek: Arc<Kek>,
}

/// Takes the lease and reads what the chunk needs, in one short transaction. `Err` with the
/// upload if it takes no more bytes (another request stored the final chunk meanwhile).
async fn start_chunk(
    s: &Services,
    ctx: &RequestContext,
    (id, offset, len): (UploadId, u64, u64),
) -> Result<Result<Started, Upload>, AppError> {
    let mut tx = s.uow.begin().await?;
    let lease = Lease::take(s, tx.as_mut(), ctx.tenant, id).await?;
    // Read under the lease: only its holder moves the offset.
    let upload = current(tx.as_mut(), ctx, id).await?;
    check_chunk(&upload, offset, len)?;
    if upload.state != UploadState::Active {
        return Ok(Err(upload));
    }
    let dek = s
        .keys
        .unwrap_dek(
            tx.tenants(),
            upload.tenant,
            upload.kek_version,
            &upload.wrapped_dek,
        )
        .await?;
    let kek = state::sealing_kek(s, tx.tenants(), &upload).await?;
    tx.commit().await?;
    Ok(Ok(Started {
        upload,
        lease,
        dek,
        kek,
    }))
}

/// Encrypts the chunk into the upload's staging multipart upload, with no transaction open,
/// and returns the upload's new state: a later offset with a new checkpoint, or, for the
/// final chunk, `committing` with every part uploaded. The multipart upload is completed only
/// by the commit, after that state is saved, so a failed save leaves the previous checkpoint
/// usable and the client resends the chunk.
async fn store_chunk(
    s: &Services,
    started: &mut Started,
    chunk: Chunk,
) -> Result<Upload, AppError> {
    let upload = &started.upload;
    let mut writer = writer(s, &started.kek, upload, &started.dek).await?;
    copy_body(s, &mut writer, chunk, &mut started.lease).await?;
    let mut next = upload.clone();
    next.updated_at = s.clock.now();
    let saved = if writer.plaintext_len() == upload.length {
        let staged = writer.finish_parts().await?;
        next.offset = staged.blob.plaintext_len;
        next.state = UploadState::Committing;
        set_parts(&mut next, staged.multipart, staged.parts);
        Saved::Staged {
            hash: staged.blob.hash,
            ciphertext_len: staged.blob.ciphertext_len,
            segment_size: staged.blob.segment_size,
        }
    } else {
        let checkpoint = writer.checkpoint().await?;
        next.offset = checkpoint.plaintext_len;
        set_parts(&mut next, checkpoint.multipart, checkpoint.parts);
        Saved::Progress {
            encryptor: checkpoint.encryptor,
            hash: checkpoint.hash,
        }
    };
    next.sealed_state = state::seal(&started.kek, &next, &saved)?;
    Ok(next)
}

fn set_parts(upload: &mut Upload, multipart: MultipartId, parts: Vec<CompletedPart>) {
    upload.multipart_id = Some(multipart.0);
    upload.parts = parts
        .into_iter()
        .map(|p| UploadPart {
            number: p.number,
            etag: p.etag,
        })
        .collect();
}

/// The upload's stored parts, as the blob store takes them.
pub(super) fn completed_parts(upload: &Upload) -> Vec<CompletedPart> {
    upload
        .parts
        .iter()
        .map(|p| CompletedPart {
            number: p.number,
            etag: p.etag.clone(),
        })
        .collect()
}

/// The writer that continues `upload`: a new blob with a fresh header (random nonce prefix)
/// for the first chunk, else the sealed checkpoint resumed.
async fn writer(
    s: &Services,
    kek: &Kek,
    upload: &Upload,
    dek: &Dek,
) -> Result<StagingWriter, AppError> {
    let key = upload.staging_key.clone();
    let (encryptor, hash, multipart) = match (state::open(kek, upload)?, &upload.multipart_id) {
        (Saved::Fresh, None) if upload.offset == 0 => {
            let header = Header::generate(cipher_kind(upload.cipher), upload.kek_version.0)
                .map_err(crypto_err)?;
            return StagingWriter::start(s.blobs.clone(), key, dek, header).await;
        }
        (Saved::Progress { encryptor, hash }, Some(multipart)) => (encryptor, hash, multipart),
        _ => {
            return Err(AppError::internal(
                "an upload's stored state is inconsistent",
            ));
        }
    };
    let checkpoint = StagingCheckpoint {
        multipart: MultipartId(multipart.clone()),
        parts: completed_parts(upload),
        encryptor,
        hash,
        plaintext_len: upload.offset,
    };
    StagingWriter::resume(s.blobs.clone(), key, checkpoint, dek)
}

/// Writes exactly `chunk.len` bytes of the chunk's body, renewing the lease as it goes.
async fn copy_body(
    s: &Services,
    writer: &mut StagingWriter,
    chunk: Chunk,
    lease: &mut Lease,
) -> Result<(), AppError> {
    let Chunk { mut body, len, .. } = chunk;
    let mut written = 0u64;
    while let Some(piece) = body.next().await {
        let piece = piece?;
        written += piece.len() as u64;
        if written > len {
            return Err(AppError::invalid("the body is longer than Content-Length"));
        }
        // Before any ciphertext of this piece can reach the store.
        lease.keep(s).await?;
        writer.write(&piece).await?;
    }
    if written < len {
        return Err(AppError::invalid("the body is shorter than Content-Length"));
    }
    Ok(())
}

/// After a failed save, aborts the multipart upload the first chunk started: only the unsaved
/// state knew of it. The next try starts the blob afresh, with a new header. A later chunk's
/// parts stay: the saved checkpoint names its multipart upload, and the resent chunk
/// overwrites them.
async fn release_new_multipart(store: &dyn BlobStore, before: &Upload, after: &Upload) {
    if before.multipart_id.is_some() {
        return;
    }
    if let Some(id) = &after.multipart_id {
        // Best effort: the original error is what the client needs to see.
        let _ = store
            .abort_multipart(&after.staging_key, &MultipartId(id.clone()))
            .await;
    }
}

/// Aborts the upload's multipart upload and deletes its staging object and, unless the upload
/// completed, the blob object a failed commit may have left; any of them may already be gone.
pub(super) async fn release_upload(store: &dyn BlobStore, upload: &Upload) -> Result<(), AppError> {
    if let Some(id) = &upload.multipart_id {
        let aborted = store
            .abort_multipart(&upload.staging_key, &MultipartId(id.clone()))
            .await;
        match aborted {
            Ok(()) | Err(BlobError::UploadNotFound) => {}
            Err(err) => return Err(err.into()),
        }
    }
    delete(store, &upload.staging_key).await?;
    match super::finish::upload_object_key(upload) {
        Ok(key) if upload.state != UploadState::Completed => delete(store, &key).await,
        _ => Ok(()),
    }
}

async fn delete(store: &dyn BlobStore, key: &str) -> Result<(), AppError> {
    match store.delete(key).await {
        Ok(()) | Err(BlobError::NotFound) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

pub(super) fn progress(upload: &Upload) -> Progress {
    let file = match (&upload.state, &upload.target) {
        (UploadState::Completed, UploadTarget::NewVersion { file }) => Some(*file),
        _ => None,
    };
    Progress {
        id: upload.id,
        offset: upload.offset,
        length: upload.length,
        expires_at: upload.expires_at,
        file,
    }
}
