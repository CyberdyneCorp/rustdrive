//! Simple upload: the whole file in one request, at most `simple_upload_max_bytes`.

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use rustdrive_domain::{Blob, BlobId, Locator, Node, Scope, UploadTarget, Version};

use super::commit::{NewContent, discard, record_version};
use super::target::{self, Placement};
use crate::content::gc::keep_new_object;
use crate::content::{ContentHash, Dek, StagedBlob, WriteKeys, copy_staged, encrypt_to_staging};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::outbox::undo::RemoveCreated;
use crate::ports::blob_store::ByteStream;
use crate::uow::Tx;
use crate::usecases::Services;
use crate::usecases::hooks::content::HookContent;
use crate::usecases::hooks::pre_commit::{Accepted, PreCommitInput, pre_commit};

/// A simple upload: the file's bytes, its MIME type and where it goes.
pub struct SimpleUpload {
    pub target: UploadTarget,
    pub mime_type: String,
    pub body: ByteStream,
}

impl std::fmt::Debug for SimpleUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimpleUpload")
            .field("target", &self.target)
            .field("mime_type", &self.mime_type)
            .finish_non_exhaustive()
    }
}

/// The file an upload created or updated, and the version it added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uploaded {
    pub node: Node,
    pub version: Version,
    /// Whether the caller starred the file (stars are per user).
    pub starred: bool,
}

/// Stores the body as a new file or a new version of a file, in one transaction.
///
/// Fails with `payload_too_large` above the simple-upload limit (use a resumable upload),
/// `not_found` if the caller cannot read the target, `forbidden` without write access,
/// `name_conflict` if the folder holds a live file of that name, `depth_limit` if a new file
/// would sit too deep.
pub async fn simple_upload(
    s: &Services,
    ctx: &RequestContext,
    cmd: SimpleUpload,
) -> Result<Uploaded, AppError> {
    ctx.require_scope(Scope::Write)?;
    let SimpleUpload {
        target,
        mime_type,
        body,
    } = cmd;
    target::authorize(s, ctx, &target).await?;
    let data = read_limited(body, s.settings.simple_upload_max_bytes).await?;
    let input = PreCommitInput {
        target: &target,
        mime_type: &mime_type,
        content: HookContent::Memory(data.clone()),
    };
    let accepted = pre_commit(s, ctx, input).await?;
    let mut written = Written::default();
    let upload = (&target, mime_type.as_str(), &accepted);
    let outcome = commit(s, ctx, upload, data, &mut written).await;
    // Committed content was copied to its blob key; the staged copy is never needed again.
    if let Some(key) = written.staging {
        discard(&*s.blobs, &key).await;
    }
    if outcome.is_err()
        && let Some(blob) = written.copied
    {
        forget_copy(s, &blob).await;
    }
    outcome
}

/// What an upload wrote to the blob store, for the cleanup after it.
#[derive(Default)]
struct Written {
    /// The staging object.
    staging: Option<String>,
    /// A new blob whose object was copied into place before the transaction committed.
    copied: Option<Blob>,
}

async fn commit(
    s: &Services,
    ctx: &RequestContext,
    (target, mime_type, accepted): (&UploadTarget, &str, &Accepted),
    data: Bytes,
    written: &mut Written,
) -> Result<Uploaded, AppError> {
    let mut tx = s.uow.begin().await?;
    let limit = s.settings.max_depth;
    let placement = target::locate(tx.tree(), ctx.tenant, target, limit).await?;
    let confidential = target::in_confidential_folder(tx.tree(), ctx.tenant, &placement).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let (blob, staged) = store(s, tx.as_mut(), &write, data, confidential, written).await?;
    let starred = match &placement {
        Placement::NewFile { .. } => false,
        Placement::NewVersion { file } => {
            let ids = [file.id];
            let starred = tx.stars().starred_among(ctx.tenant, &ctx.subject, &ids);
            !starred.await?.is_empty()
        }
    };
    let content = NewContent {
        placement,
        blob: &blob,
        mime_type,
        accepted,
    };
    let (node, version, pending) = record_version(s, ctx, tx.as_mut(), content).await?;
    // Last before the commit: every check that can refuse the upload has passed. A blob this
    // upload inserted always gets its own ciphertext (an object left at a convergent key may
    // be another blob's); the object-key lock then keeps blob GC from deleting it before the
    // commit, and recopies it if a sweep deleted it in between.
    if let Some(staged) = staged {
        written.copied = Some(blob.clone());
        copy_staged(&*s.blobs, &staged, &blob.object_key).await?;
        keep_new_object(tx.as_mut(), &*s.blobs, &blob, &staged).await?;
    }
    tx.commit().await?;
    let undo = RemoveCreated::new(ctx, vec![node.clone()], None);
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(Uploaded {
        node,
        version,
        starred,
    })
}

/// The blob holding `data`: the tenant's existing blob with the same content, or a new one
/// together with its staged content, which the caller copies to the blob key once the commit
/// can no longer be refused. Confidential content gets a random DEK and object key and no
/// locator, so it never dedups.
async fn store(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    data: Bytes,
    confidential: bool,
    written: &mut Written,
) -> Result<(Blob, Option<StagedBlob>), AppError> {
    let hash = ContentHash::of(&data);
    let keys = if confidential {
        BlobKeys {
            dek: WriteKeys::random_dek()?,
            object_key: write.random_object_key()?,
            locator: None,
        }
    } else {
        let locator = write.locator(&hash);
        if let Some(existing) = tx.blobs().find_by_locator(write.tenant(), &locator).await? {
            return Ok((existing, None));
        }
        BlobKeys {
            dek: write.convergent_dek(&hash),
            object_key: write.object_key(&hash),
            locator: Some(locator),
        }
    };
    stage(s, tx, write, data, keys, written).await
}

struct BlobKeys {
    dek: Dek,
    object_key: String,
    locator: Option<Locator>,
}

/// Encrypts `data` to a new staging object (recorded in `written` for the caller to discard)
/// and inserts its blob, or gets the blob a concurrent upload of the same content inserted
/// first. Only the inserting upload copies its staged object to the blob key, so a blob is
/// never overwritten with ciphertext under another DEK.
async fn stage(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    data: Bytes,
    keys: BlobKeys,
    written: &mut Written,
) -> Result<(Blob, Option<StagedBlob>), AppError> {
    let key = write.random_staging_key()?;
    written.staging = Some(key.clone());
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(data)]));
    let staged = encrypt_to_staging(
        s.blobs.clone(),
        key,
        &keys.dek,
        write.header()?,
        body,
        u64::MAX,
    )
    .await?;
    let row = write.blob(
        BlobId::from_uuid(s.ids.next()),
        &staged,
        keys.object_key,
        write.wrap_dek(&keys.dek)?,
        keys.locator,
        s.clock.now(),
    );
    let stored = tx.blobs().insert_or_get(&row).await?;
    let ours = stored.id == row.id;
    Ok((stored, ours.then_some(staged)))
}

/// After a failed commit, removes the object of a confidential blob this upload copied,
/// unless the commit took effect after all. Best effort.
///
/// A keyed object (shareable content) stays: its key is the content's, so the next upload
/// of the same content overwrites it, and deleting it could race with a concurrent upload of
/// that content that inserts its row and copies to the same key right after this one failed.
async fn forget_copy(s: &Services, blob: &Blob) {
    if blob.locator.is_some() {
        return;
    }
    let Ok(mut tx) = s.uow.begin().await else {
        return;
    };
    let committed = tx.blobs().get(blob.tenant, blob.id).await;
    drop(tx);
    if matches!(committed, Ok(None)) {
        // The failed commit's error is what the client needs to see.
        let _ = s.blobs.delete(&blob.object_key).await;
    }
}

/// Reads all of `body`, failing with `payload_too_large` as soon as it exceeds `max` bytes.
async fn read_limited(mut body: ByteStream, max: u64) -> Result<Bytes, AppError> {
    let mut data = BytesMut::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if (data.len() + chunk.len()) as u64 > max {
            return Err(too_large(max));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data.freeze())
}

/// The answer to a body above the simple-upload limit, pointing to resumable uploads.
pub(crate) fn too_large(max: u64) -> AppError {
    AppError::new(
        ErrorCode::PayloadTooLarge,
        format!(
            "simple uploads take at most {max} bytes; upload larger files with POST /v1/uploads"
        ),
    )
}
