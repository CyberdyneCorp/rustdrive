//! Simple upload: the whole file in one request, at most `simple_upload_max_bytes`.

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use rustdrive_domain::{Blob, BlobId, Locator, Node, Scope, UploadTarget, Version};

use super::commit::{NewContent, discard_staging, insert_staged, record_version};
use super::target::{self, Placement};
use crate::content::{ContentHash, Dek, WriteKeys, encrypt_to_staging};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::blob_store::ByteStream;
use crate::uow::Tx;
use crate::usecases::Services;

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
/// `name_conflict` if the folder holds a live file of that name.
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
    let mut staging = None;
    let outcome = commit(s, ctx, (&target, &mime_type), data, &mut staging).await;
    // Committed content was copied to its blob key; the staged copy is never needed again.
    if let Some(key) = staging {
        discard_staging(&*s.blobs, &key).await;
    }
    outcome
}

async fn commit(
    s: &Services,
    ctx: &RequestContext,
    (target, mime_type): (&UploadTarget, &str),
    data: Bytes,
    staging: &mut Option<String>,
) -> Result<Uploaded, AppError> {
    let mut tx = s.uow.begin().await?;
    let placement = target::locate(tx.tree(), ctx.tenant, target).await?;
    let confidential = target::in_confidential_folder(tx.tree(), ctx.tenant, &placement).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let blob = store(s, tx.as_mut(), &write, data, confidential, staging).await?;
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
    };
    let (node, version) = record_version(s, ctx, tx.as_mut(), content).await?;
    tx.commit().await?;
    Ok(Uploaded {
        node,
        version,
        starred,
    })
}

/// The blob holding `data`: the tenant's existing blob with the same content, or a new one.
/// Confidential content gets a random DEK and object key and no locator, so it never dedups.
async fn store(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    data: Bytes,
    confidential: bool,
    staging: &mut Option<String>,
) -> Result<Blob, AppError> {
    let hash = ContentHash::of(&data);
    if confidential {
        let keys = BlobKeys {
            dek: WriteKeys::random_dek()?,
            object_key: write.random_object_key()?,
            locator: None,
        };
        return stage(s, tx, write, data, keys, staging).await;
    }
    let locator = write.locator(&hash);
    if let Some(existing) = tx.blobs().find_by_locator(write.tenant(), &locator).await? {
        return Ok(existing);
    }
    let keys = BlobKeys {
        dek: write.convergent_dek(&hash),
        object_key: write.object_key(&hash),
        locator: Some(locator),
    };
    stage(s, tx, write, data, keys, staging).await
}

struct BlobKeys {
    dek: Dek,
    object_key: String,
    locator: Option<Locator>,
}

/// Encrypts `data` to a new staging object (recorded in `staging` for the caller to discard)
/// and inserts its blob.
async fn stage(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    data: Bytes,
    keys: BlobKeys,
    staging: &mut Option<String>,
) -> Result<Blob, AppError> {
    let key = write.random_staging_key()?;
    *staging = Some(key.clone());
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
    insert_staged(tx, &*s.blobs, &row, &staged).await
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
