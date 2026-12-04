//! Resumable uploads (tus 1.0 core, creation and termination): durable state, so any node
//! takes the next chunk.

use futures::StreamExt;
use rustdrive_crypto::Kek;
use rustdrive_domain::{
    Blob, BlobId, Locator, NodeId, Scope, Timestamp, Upload, UploadId, UploadPart, UploadState,
    UploadTarget,
};

use super::commit::{NewContent, discard_staging, insert_staged, record_version};
use super::state::{self, Saved};
use super::target;
use crate::content::{
    Dek, Header, StagedBlob, StagingCheckpoint, StagingWriter, WriteKeys, cipher_kind, crypto_err,
};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::BlobStore;
use crate::ports::blob_store::{BlobError, ByteStream, CompletedPart, UploadId as MultipartId};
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

/// Starts an upload of `length` bytes. A zero-length upload commits at once.
///
/// Fails with `payload_too_large` above the resumable limit, and like a simple upload when
/// the target cannot take the file.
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
    target::locate(tx.tree(), ctx.tenant, &cmd.target).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let upload = new_upload(s, ctx, &write, cmd)?;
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
    if upload.state == UploadState::Committing {
        return complete(s, ctx, &upload).await;
    }
    Ok(progress(&upload))
}

/// Appends a chunk at the stored offset. The final chunk commits the file.
///
/// Fails with `not_found` for an upload of another user, `offset_mismatch` (409) when
/// `offset` is not the stored offset, `invalid_request` when a chunk that does not end the
/// upload is not a multiple of 5 MiB, `payload_too_large` past `Upload-Length`. A refused
/// chunk leaves the stored offset as it was.
pub async fn append_chunk(
    s: &Services,
    ctx: &RequestContext,
    chunk: Chunk,
) -> Result<Progress, AppError> {
    ctx.require_scope(Scope::Write)?;
    let upload = owned(s, ctx, chunk.upload).await?;
    check_chunk(&upload, chunk.offset, chunk.len)?;
    if upload.state == UploadState::Committing {
        return complete(s, ctx, &upload).await;
    }
    target::authorize(s, ctx, &upload.target).await?;
    let mut tx = s.uow.begin().await?;
    let upload = locked(tx.as_mut(), ctx, chunk.upload).await?;
    check_chunk(&upload, chunk.offset, chunk.len)?;
    if upload.state != UploadState::Active {
        drop(tx);
        return settled(s, ctx, &upload).await;
    }
    let stored = store_chunk(s, tx.as_mut(), &upload, chunk).await?;
    if let Err(err) = save(tx, &stored).await {
        release_new_staging(&*s.blobs, &upload, &stored).await;
        return Err(err);
    }
    if stored.state == UploadState::Committing {
        return complete(s, ctx, &stored).await;
    }
    Ok(progress(&stored))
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
    release_staging(&*s.blobs, &upload).await?;
    tx.uploads().delete(ctx.tenant, id).await?;
    tx.commit().await
}

/// The caller's own upload; any other (another user's, another tenant's) is `not_found`.
async fn owned(s: &Services, ctx: &RequestContext, id: UploadId) -> Result<Upload, AppError> {
    let mut tx = s.uow.begin().await?;
    let upload = tx.uploads().get(ctx.tenant, id).await?;
    drop(tx);
    upload
        .filter(|u| u.created_by == ctx.subject && u.state != UploadState::Aborted)
        .ok_or_else(AppError::not_found)
}

/// Like [`owned`], locked until the transaction ends.
async fn locked(tx: &mut dyn Tx, ctx: &RequestContext, id: UploadId) -> Result<Upload, AppError> {
    tx.uploads()
        .get_for_update(ctx.tenant, id)
        .await?
        .filter(|u| u.created_by == ctx.subject && u.state != UploadState::Aborted)
        .ok_or_else(AppError::not_found)
}

/// The answer for an upload that takes no more bytes: commit it if that is pending.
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

/// Encrypts the chunk into the upload's staging object and returns the upload's new state:
/// a later offset with a new checkpoint, or, for the final chunk, `committing` with the
/// staging object complete.
async fn store_chunk(
    s: &Services,
    tx: &mut dyn Tx,
    upload: &Upload,
    chunk: Chunk,
) -> Result<Upload, AppError> {
    let dek = s
        .keys
        .unwrap_dek(
            tx.tenants(),
            upload.tenant,
            upload.kek_version,
            &upload.wrapped_dek,
        )
        .await?;
    let kek = state::sealing_kek(s, tx.tenants(), upload).await?;
    let mut writer = writer(s, &kek, upload, &dek).await?;
    copy_body(&mut writer, chunk.body, chunk.len).await?;
    let mut next = upload.clone();
    next.updated_at = s.clock.now();
    let saved = if upload.offset + chunk.len == upload.length {
        let staged = writer.finish().await?;
        next.offset = staged.plaintext_len;
        next.state = UploadState::Committing;
        next.multipart_id = None;
        next.parts = Vec::new();
        Saved::Staged {
            hash: staged.hash,
            ciphertext_len: staged.ciphertext_len,
            segment_size: staged.segment_size,
        }
    } else {
        let checkpoint = writer.checkpoint().await?;
        next.offset = checkpoint.plaintext_len;
        next.multipart_id = Some(checkpoint.multipart.0);
        next.parts = checkpoint
            .parts
            .into_iter()
            .map(|p| UploadPart {
                number: p.number,
                etag: p.etag,
            })
            .collect();
        Saved::Progress {
            encryptor: checkpoint.encryptor,
            hash: checkpoint.hash,
        }
    };
    next.sealed_state = state::seal(&kek, &next, &saved)?;
    Ok(next)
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
        parts: upload
            .parts
            .iter()
            .map(|p| CompletedPart {
                number: p.number,
                etag: p.etag.clone(),
            })
            .collect(),
        encryptor,
        hash,
        plaintext_len: upload.offset,
    };
    StagingWriter::resume(s.blobs.clone(), key, checkpoint, dek)
}

/// Writes exactly `len` bytes of `body`.
async fn copy_body(
    writer: &mut StagingWriter,
    mut body: ByteStream,
    len: u64,
) -> Result<(), AppError> {
    let mut written = 0u64;
    while let Some(piece) = body.next().await {
        let piece = piece?;
        written += piece.len() as u64;
        if written > len {
            return Err(AppError::invalid("the body is longer than Content-Length"));
        }
        writer.write(&piece).await?;
    }
    if written < len {
        return Err(AppError::invalid("the body is shorter than Content-Length"));
    }
    Ok(())
}

async fn save(mut tx: Box<dyn Tx>, upload: &Upload) -> Result<(), AppError> {
    tx.uploads().update(upload).await?;
    tx.commit().await
}

/// After a failed save, releases what only the unsaved state knew of: a multipart upload the
/// first chunk started, and the staging object a single-chunk upload completed. The next try
/// starts the blob afresh, with a new header.
async fn release_new_staging(store: &dyn BlobStore, before: &Upload, after: &Upload) {
    if before.multipart_id.is_some() {
        return;
    }
    // Best effort: the original error is what the client needs to see.
    let _ = release_staging(store, after).await;
}

/// Aborts the upload's multipart upload and deletes its staging object; either may already
/// be gone.
pub(super) async fn release_staging(
    store: &dyn BlobStore,
    upload: &Upload,
) -> Result<(), AppError> {
    if let Some(id) = &upload.multipart_id {
        let aborted = store
            .abort_multipart(&upload.staging_key, &MultipartId(id.clone()))
            .await;
        match aborted {
            Ok(()) | Err(BlobError::UploadNotFound) => {}
            Err(err) => return Err(err.into()),
        }
    }
    match store.delete(&upload.staging_key).await {
        Ok(()) | Err(BlobError::NotFound) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Commits an upload whose bytes are all staged: blob, version, node and event in one
/// transaction; the upload is then `completed` and names the file. Safe to retry.
async fn complete(
    s: &Services,
    ctx: &RequestContext,
    upload: &Upload,
) -> Result<Progress, AppError> {
    target::authorize(s, ctx, &upload.target).await?;
    let mut tx = s.uow.begin().await?;
    let mut upload = locked(tx.as_mut(), ctx, upload.id).await?;
    if upload.state != UploadState::Committing {
        return Ok(progress(&upload));
    }
    let kek = state::sealing_kek(s, tx.tenants(), &upload).await?;
    let Saved::Staged {
        hash,
        ciphertext_len,
        segment_size,
    } = state::open(&kek, &upload)?
    else {
        return Err(AppError::internal(
            "a committing upload has no staged content",
        ));
    };
    let staged = StagedBlob {
        key: upload.staging_key.clone(),
        hash,
        plaintext_len: upload.length,
        ciphertext_len,
        segment_size,
    };
    let node = commit_staged(s, ctx, tx.as_mut(), &upload, &staged).await?;
    upload.state = UploadState::Completed;
    upload.target = UploadTarget::NewVersion { file: node };
    upload.updated_at = s.clock.now();
    tx.uploads().update(&upload).await?;
    tx.commit().await?;
    discard_staging(&*s.blobs, &staged.key).await;
    Ok(progress(&upload))
}

/// The commit transaction's work; returns the file.
async fn commit_staged(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    upload: &Upload,
    staged: &StagedBlob,
) -> Result<NodeId, AppError> {
    let placement = target::locate(tx.tree(), ctx.tenant, &upload.target).await?;
    let confidential = target::in_confidential_folder(tx.tree(), ctx.tenant, &placement).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let locator = (!confidential).then(|| write.locator(&staged.hash));
    let existing = match &locator {
        Some(locator) => tx.blobs().find_by_locator(ctx.tenant, locator).await?,
        None => None,
    };
    let blob = if let Some(blob) = existing {
        blob
    } else {
        let row = new_blob(s, tx, &write, upload, staged, locator).await?;
        insert_staged(tx, &*s.blobs, &row, staged).await?
    };
    let content = NewContent {
        placement,
        blob: &blob,
        mime_type: &upload.mime_type,
    };
    let (node, _) = record_version(s, ctx, tx, content).await?;
    Ok(node.id)
}

/// The blob row for the upload's staged content, its DEK re-wrapped under the active KEK.
/// A random DEK only ever sits under a random object key: a keyed one could be overwritten by
/// another upload of the same content under another DEK.
async fn new_blob(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    upload: &Upload,
    staged: &StagedBlob,
    locator: Option<Locator>,
) -> Result<Blob, AppError> {
    let dek = s
        .keys
        .unwrap_dek(
            tx.tenants(),
            upload.tenant,
            upload.kek_version,
            &upload.wrapped_dek,
        )
        .await?;
    let mut row = write.blob(
        BlobId::from_uuid(s.ids.next()),
        staged,
        write.random_object_key()?,
        write.wrap_dek(&dek)?,
        locator,
        s.clock.now(),
    );
    // The staged header names the upload's cipher, whatever the tenant uses now.
    row.cipher = upload.cipher;
    Ok(row)
}

fn progress(upload: &Upload) -> Progress {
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
