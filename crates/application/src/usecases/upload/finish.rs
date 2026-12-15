//! The commit of a resumable upload whose bytes are all stored. Safe to retry: the client's
//! `HEAD` or empty `PATCH` runs it again from the durable state.
//!
//! The slow blob-store work runs with no transaction open: completing the staging multipart
//! upload, and the server-side copy of the staged object to the upload's own blob key
//! ([`upload_blob_key`]), which a retry overwrites instead of adding a copy. The checks the
//! tree makes run first, so a commit refused by them copies nothing. Only then does a short
//! transaction insert the blob, version, node and event; if it fails, the copy is deleted
//! under the upload's row lock, unless a concurrent retry committed it.

use rustdrive_domain::{Blob, BlobId, Locator, UploadState, UploadTarget};

use super::commit::{NewContent, discard, record_version};
use super::resumable::{Progress, completed_parts, current, locked, progress, terminate_upload};
use super::state::{self, Saved};
use super::target::{self, Placement};
use crate::content::Charge;
use crate::content::gc::keep_new_object;
use crate::content::naming::upload_blob_key;
use crate::content::{
    ContentHash, StagedBlob, StagedParts, WriteKeys, complete_parts, copy_staged,
};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::outbox::undo::RemoveCreated;
use crate::ports::OutboxId;
use crate::ports::blob_store::UploadId as MultipartId;
use crate::uow::Tx;
use crate::usecases::Services;
use crate::usecases::hooks::content::HookContent;
use crate::usecases::hooks::pre_commit::{Accepted, PreCommitInput, pre_commit};
use rustdrive_domain::Upload;

/// A committing upload, read and checked before the blob store work.
struct Ready {
    upload: Upload,
    staged: StagedBlob,
    /// Where this upload's content goes unless a blob already holds it.
    object_key: String,
    /// Whether a blob already holds the content, so nothing needs copying.
    known: bool,
}

/// Commits an upload whose bytes are all staged; the upload is then `completed` and names
/// the file.
pub(super) async fn complete(
    s: &Services,
    ctx: &RequestContext,
    upload: &Upload,
) -> Result<Progress, AppError> {
    target::authorize(s, ctx, &upload.target).await?;
    let ready = match prepare(s, ctx, upload).await? {
        Ok(ready) => ready,
        Err(progress) => return Ok(progress),
    };
    finish_staging(s, &ready).await?;
    let accepted = run_hooks(s, ctx, &ready).await?;
    let copied = !ready.known;
    if copied {
        copy_staged(&*s.blobs, &ready.staged, &ready.object_key).await?;
    }
    match commit(s, ctx, (&ready, &accepted)).await {
        Ok((progress, copy_used, delivery)) => {
            if let Some((pending, undo)) = delivery {
                // On failure the upload is committing again and keeps what it staged, so the
                // client's retry commits it anew.
                s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
            }
            clean_up(s, &ready, copied && !copy_used).await;
            Ok(progress)
        }
        Err(err) => {
            if copied {
                forget_copy(s, ctx, &ready).await;
            }
            Err(err)
        }
    }
}

/// Discards the staged content after a commit, and the copy when a blob of the same content
/// won (the copy is then this upload's alone).
async fn clean_up(s: &Services, ready: &Ready, unused_copy: bool) {
    discard(&*s.blobs, &ready.staged.key).await;
    if unused_copy {
        discard(&*s.blobs, &ready.object_key).await;
    }
}

/// The pre-commit hooks over the staged content, with no transaction open. A rejected upload
/// is ended through the terminate path, which deletes what it staged (C17); any other failure
/// leaves it committing with its staged content, so a retry runs the hooks again.
async fn run_hooks(
    s: &Services,
    ctx: &RequestContext,
    ready: &Ready,
) -> Result<Accepted, AppError> {
    let upload = &ready.upload;
    let input = PreCommitInput {
        target: &upload.target,
        mime_type: &upload.mime_type,
        content: HookContent::Staged {
            staged: ready.staged.clone(),
            wrapped_dek: upload.wrapped_dek.clone(),
            kek_version: upload.kek_version,
        },
    };
    let accepted = pre_commit(s, ctx, input).await;
    if let Err(err) = &accepted
        && err.code() == ErrorCode::HookRejected
    {
        // Best effort: the rejection is what the client needs to see, and the expiry job
        // releases an upload left behind.
        let _ = terminate_upload(s, ctx, upload.id).await;
    }
    accepted
}

/// Reads the upload and checks its target in a short transaction. `Err` with its progress if
/// it is not committing any more (a concurrent retry committed it).
async fn prepare(
    s: &Services,
    ctx: &RequestContext,
    upload: &Upload,
) -> Result<Result<Ready, Progress>, AppError> {
    let mut tx = s.uow.begin().await?;
    let upload = current(tx.as_mut(), ctx, upload.id).await?;
    if upload.state != UploadState::Committing {
        return Ok(Err(progress(&upload)));
    }
    let staged = staged_content(s, tx.as_mut(), &upload).await?;
    let limit = s.settings.max_depth;
    let placement = target::locate(tx.tree(), ctx.tenant, &upload.target, limit).await?;
    let known = dedup(s, ctx, tx.as_mut(), &placement, &staged.hash)
        .await?
        .existing
        .is_some();
    drop(tx);
    Ok(Ok(Ready {
        object_key: upload_object_key(&upload)?,
        upload,
        staged,
        known,
    }))
}

/// The content the upload's sealed state describes.
async fn staged_content(
    s: &Services,
    tx: &mut dyn Tx,
    upload: &Upload,
) -> Result<StagedBlob, AppError> {
    let kek = state::sealing_kek(s, tx.tenants(), upload).await?;
    let Saved::Staged {
        hash,
        ciphertext_len,
        segment_size,
    } = state::open(&kek, upload)?
    else {
        return Err(AppError::internal(
            "a committing upload has no staged content",
        ));
    };
    Ok(StagedBlob {
        key: upload.staging_key.clone(),
        hash,
        plaintext_len: upload.length,
        ciphertext_len,
        segment_size,
    })
}

/// The blob key of `upload`'s own content.
pub(super) fn upload_object_key(upload: &Upload) -> Result<String, AppError> {
    upload_blob_key(&upload.staging_key)
        .ok_or_else(|| AppError::internal("an upload's staging key is malformed"))
}

/// Completes the staging multipart upload the final chunk left open (idempotent).
async fn finish_staging(s: &Services, ready: &Ready) -> Result<(), AppError> {
    let Some(id) = &ready.upload.multipart_id else {
        return Ok(());
    };
    let parts = StagedParts {
        blob: ready.staged.clone(),
        multipart: MultipartId(id.clone()),
        parts: completed_parts(&ready.upload),
    };
    complete_parts(&*s.blobs, &parts).await
}

/// The relationship entries of a commit and how to undo it.
type Delivery = (Vec<OutboxId>, RemoveCreated);

/// The commit transaction. Returns the progress, whether the committed blob is this upload's
/// copy, and the new file's relationships to deliver.
async fn commit(
    s: &Services,
    ctx: &RequestContext,
    (ready, accepted): (&Ready, &Accepted),
) -> Result<(Progress, bool, Option<Delivery>), AppError> {
    let mut tx = s.uow.begin().await?;
    let mut upload = locked(tx.as_mut(), ctx, ready.upload.id).await?;
    if upload.state != UploadState::Committing {
        // A concurrent retry committed, possibly with the copy: leave it.
        return Ok((progress(&upload), true, None));
    }
    let before = upload.clone();
    let limit = s.settings.max_depth;
    let placement = target::locate(tx.tree(), ctx.tenant, &upload.target, limit).await?;
    let blob = blob_for(s, ctx, tx.as_mut(), ready, &placement).await?;
    let content = NewContent {
        placement,
        blob: &blob,
        mime_type: &upload.mime_type,
        accepted,
        charge: Charge::Settled {
            reserver: &before.created_by,
            length: before.length,
        },
    };
    let (node, _, pending) = record_version(s, ctx, tx.as_mut(), content).await?;
    upload.state = UploadState::Completed;
    upload.target = UploadTarget::NewVersion { file: node.id };
    upload.multipart_id = None;
    upload.parts = Vec::new();
    upload.updated_at = s.clock.now();
    tx.uploads().update(&upload).await?;
    tx.commit().await?;
    let undo = RemoveCreated::new(ctx, vec![node], Some(before));
    let delivery = (!pending.is_empty()).then_some((pending, undo));
    Ok((
        progress(&upload),
        blob.object_key == ready.object_key,
        delivery,
    ))
}

/// Whether the content dedups where it lands, and the blob that already holds it.
struct Dedup {
    write: WriteKeys,
    locator: Option<Locator>,
    existing: Option<Blob>,
}

async fn dedup(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    placement: &Placement,
    hash: &ContentHash,
) -> Result<Dedup, AppError> {
    let confidential = target::in_confidential_folder(tx.tree(), ctx.tenant, placement).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let locator = (!confidential).then(|| write.locator(hash));
    let existing = match &locator {
        Some(locator) => tx.blobs().find_by_locator(ctx.tenant, locator).await?,
        None => None,
    };
    Ok(Dedup {
        write,
        locator,
        existing,
    })
}

/// The blob for the upload's content: the tenant's blob of the same content, or a new one at
/// the upload's blob key. A new blob's object is checked under the object-key lock and copied
/// now if it is missing: the copy before the transaction was skipped, removed by a failed
/// concurrent retry (the upload's row lock orders the two), or deleted by blob GC.
async fn blob_for(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    ready: &Ready,
    placement: &Placement,
) -> Result<Blob, AppError> {
    let Dedup {
        write,
        locator,
        existing,
    } = dedup(s, ctx, tx, placement, &ready.staged.hash).await?;
    if let Some(blob) = existing {
        return Ok(blob);
    }
    let row = new_blob(s, tx, &write, ready, locator).await?;
    let blob = tx.blobs().insert_or_get(&row).await?;
    if blob.id == row.id {
        keep_new_object(tx, &*s.blobs, &blob, &ready.staged).await?;
    }
    Ok(blob)
}

/// The blob row for the upload's staged content, its DEK re-wrapped under the active KEK.
async fn new_blob(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    ready: &Ready,
    locator: Option<Locator>,
) -> Result<Blob, AppError> {
    let upload = &ready.upload;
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
        &ready.staged,
        ready.object_key.clone(),
        write.wrap_dek(&dek)?,
        locator,
        s.clock.now(),
    );
    // The staged header names the upload's cipher, whatever the tenant uses now.
    row.cipher = upload.cipher;
    Ok(row)
}

/// After a failed commit, deletes the upload's copy unless the upload completed meanwhile
/// (a concurrent retry, or a commit that took effect despite its error). Under the row lock,
/// so a concurrent retry's commit either sees the copy gone and copies again, or completes
/// first. Best effort: the expiry job deletes a copy left behind.
async fn forget_copy(s: &Services, ctx: &RequestContext, ready: &Ready) {
    let Ok(mut tx) = s.uow.begin().await else {
        return;
    };
    let upload = tx
        .uploads()
        .get_for_update(ctx.tenant, ready.upload.id)
        .await;
    if let Ok(upload) = upload
        && upload.is_none_or(|u| u.state != UploadState::Completed)
    {
        discard(&*s.blobs, &ready.object_key).await;
    }
    drop(tx);
}
