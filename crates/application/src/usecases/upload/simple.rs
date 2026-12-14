//! Simple upload: the whole file in one request, at most `simple_upload_max_bytes`.

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use rustdrive_domain::{Blob, BlobId, Cipher, Locator, Node, Scope, UploadTarget, Version};

use super::commit::{NewContent, discard, record_version};
use super::target::{self, Placement};
use crate::content::Charge;
use crate::content::gc::keep_new_object;
use crate::content::naming::upload_blob_key;
use crate::content::{ContentHash, Dek, StagedBlob, WriteKeys, copy_staged, encrypt_to_staging};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::outbox::undo::RemoveCreated;
use crate::ports::blob_store::ByteStream;
use crate::quota;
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

/// Stores the body as a new file or a new version of a file. The version, node and event are
/// committed in one transaction; the blob-store work runs before it, with no transaction open.
///
/// Fails with `payload_too_large` above the simple-upload limit (use a resumable upload),
/// `not_found` if the caller cannot read the target, `forbidden` without write access,
/// `name_conflict` if the folder holds a live file of that name, `depth_limit` if a new file
/// would sit too deep, `quota_exceeded` when the content does not fit the tenant's limit or the
/// caller's cap.
pub async fn simple_upload(
    s: &Services,
    ctx: &RequestContext,
    cmd: SimpleUpload,
) -> Result<Uploaded, AppError> {
    simple_upload_declared(s, ctx, cmd, None).await
}

/// [`simple_upload`] of a body whose length the request declared (`Content-Length`): a length
/// that does not fit the tenant's limit or the caller's cap is refused with `quota_exceeded`
/// before any byte of the body is read (Q11). Advisory: the commit checks again.
pub async fn simple_upload_declared(
    s: &Services,
    ctx: &RequestContext,
    cmd: SimpleUpload,
    declared: Option<u64>,
) -> Result<Uploaded, AppError> {
    ctx.require_scope(Scope::Write)?;
    let SimpleUpload {
        target,
        mime_type,
        body,
    } = cmd;
    target::authorize(s, ctx, &target).await?;
    if let Some(len) = declared {
        let mut tx = s.uow.begin().await?;
        quota::precheck(tx.as_mut(), ctx.tenant, &ctx.subject, len).await?;
    }
    let data = read_limited(body, s.settings.simple_upload_max_bytes).await?;
    let input = PreCommitInput {
        target: &target,
        mime_type: &mime_type,
        content: HookContent::Memory(data.clone()),
    };
    let accepted = pre_commit(s, ctx, input).await?;
    let upload = (&target, mime_type.as_str(), &accepted);
    let mut written = Written::default();
    let outcome = upload_content(s, ctx, upload, data, &mut written).await;
    clean_up(s, ctx, &written, outcome.as_ref().ok()).await;
    outcome.map(|(uploaded, _)| uploaded)
}

/// What an upload wrote to the blob store, for the cleanup after it.
#[derive(Default)]
struct Written {
    /// The staging objects, never needed once the upload is over.
    staging: Vec<String>,
    /// The copies of staged content at this upload's own blob keys, with the blob each was
    /// meant for.
    copies: Vec<(BlobId, String)>,
}

/// Content this upload encrypted, staged and copied to its own blob key, all with no
/// transaction open, for the commit to insert as a new blob.
struct NewObject {
    id: BlobId,
    staged: StagedBlob,
    object_key: String,
    dek: Dek,
    cipher: Cipher,
    confidential: bool,
}

/// What the commit transaction found.
enum Committed {
    Done(Box<(Uploaded, Blob)>),
    /// No blob holds the content and nothing staged fits where it lands (a known blob was
    /// collected, or the folder's confidentiality changed): stage it with these keys and retry.
    NeedsContent {
        write: WriteKeys,
        confidential: bool,
    },
}

/// The upload in short transactions around the blob-store work, which runs with none open so
/// the tenant's gate is never held across it (L16: a held gate starves an online move's
/// fence). A first transaction checks the target and looks the content up; unless a blob
/// holds it, the content is then encrypted, staged and copied to this upload's own blob key;
/// the commit transaction checks the target again and records the version.
async fn upload_content(
    s: &Services,
    ctx: &RequestContext,
    upload: (&UploadTarget, &str, &Accepted),
    data: Bytes,
    written: &mut Written,
) -> Result<(Uploaded, Blob), AppError> {
    let hash = ContentHash::of(&data);
    let (write, confidential, known) = prepare(s, ctx, upload.0, &hash).await?;
    let mut object = None;
    if !known {
        object = Some(store(s, &write, data.clone(), confidential, written).await?);
    }
    let (write, confidential) = match commit(s, ctx, upload, &hash, object.as_ref()).await? {
        Committed::Done(done) => return Ok(*done),
        Committed::NeedsContent {
            write,
            confidential,
        } => (write, confidential),
    };
    let object = store(s, &write, data, confidential, written).await?;
    match commit(s, ctx, upload, &hash, Some(&object)).await? {
        Committed::Done(done) => Ok(*done),
        Committed::NeedsContent { .. } => Err(AppError::unavailable(
            "the folder changed during the upload; retry",
        )),
    }
}

/// The short first transaction: checks where the file goes (so a refused upload stores
/// nothing) and whether a blob of the tenant already holds the content. Returns the tenant's
/// write keys, whether the content is confidential there, and whether it is known.
async fn prepare(
    s: &Services,
    ctx: &RequestContext,
    target: &UploadTarget,
    hash: &ContentHash,
) -> Result<(WriteKeys, bool, bool), AppError> {
    let mut tx = s.uow.begin().await?;
    let limit = s.settings.max_depth;
    let placement = target::locate(tx.tree(), ctx.tenant, target, limit).await?;
    let confidential = target::in_confidential_folder(tx.tree(), ctx.tenant, &placement).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let known = !confidential
        && tx
            .blobs()
            .find_by_locator(ctx.tenant, &write.locator(hash))
            .await?
            .is_some();
    tx.rollback().await?;
    Ok((write, confidential, known))
}

/// Encrypts `data` to a new staging object and copies it to this upload's own blob key
/// ([`upload_blob_key`]), both recorded in `written` for the cleanup. Content that is not
/// confidential gets the convergent DEK, confidential content a random one.
async fn store(
    s: &Services,
    write: &WriteKeys,
    data: Bytes,
    confidential: bool,
    written: &mut Written,
) -> Result<NewObject, AppError> {
    let dek = if confidential {
        WriteKeys::random_dek()?
    } else {
        write.convergent_dek(&ContentHash::of(&data))
    };
    let key = write.random_staging_key()?;
    let object_key =
        upload_blob_key(&key).ok_or_else(|| AppError::internal("a staging key is malformed"))?;
    written.staging.push(key.clone());
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(data)]));
    let staged =
        encrypt_to_staging(s.blobs.clone(), key, &dek, write.header()?, body, u64::MAX).await?;
    let id = BlobId::from_uuid(s.ids.next());
    written.copies.push((id, object_key.clone()));
    copy_staged(&*s.blobs, &staged, &object_key).await?;
    Ok(NewObject {
        id,
        staged,
        object_key,
        dek,
        cipher: write.cipher(),
        confidential,
    })
}

/// The commit transaction: checks the target again, takes the blob of the content and records
/// the version.
async fn commit(
    s: &Services,
    ctx: &RequestContext,
    (target, mime_type, accepted): (&UploadTarget, &str, &Accepted),
    hash: &ContentHash,
    object: Option<&NewObject>,
) -> Result<Committed, AppError> {
    let mut tx = s.uow.begin().await?;
    let limit = s.settings.max_depth;
    let placement = target::locate(tx.tree(), ctx.tenant, target, limit).await?;
    let confidential = target::in_confidential_folder(tx.tree(), ctx.tenant, &placement).await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let found = blob_for(s, tx.as_mut(), &write, (hash, confidential), object).await?;
    let Some(blob) = found else {
        tx.rollback().await?;
        return Ok(Committed::NeedsContent {
            write,
            confidential,
        });
    };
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
        charge: Charge::Checked,
    };
    let (node, version, pending) = record_version(s, ctx, tx.as_mut(), content).await?;
    tx.commit().await?;
    let undo = RemoveCreated::new(ctx, vec![node.clone()], None);
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    let uploaded = Uploaded {
        node,
        version,
        starred,
    };
    Ok(Committed::Done(Box::new((uploaded, blob))))
}

/// The blob holding the content: the tenant's blob of the same content, or `object` inserted
/// as a new blob (or the blob a concurrent upload of the same content inserted first). A new
/// blob's object is checked under the object-key lock and copied again if a sweep deleted it.
/// `None` if neither fits: no blob holds the content and `object` is missing or was staged for
/// the other confidentiality. Confidential content gets no locator, so it never dedups.
async fn blob_for(
    s: &Services,
    tx: &mut dyn Tx,
    write: &WriteKeys,
    (hash, confidential): (&ContentHash, bool),
    object: Option<&NewObject>,
) -> Result<Option<Blob>, AppError> {
    let locator = (!confidential).then(|| write.locator(hash));
    if let Some(locator) = &locator
        && let Some(existing) = tx.blobs().find_by_locator(write.tenant(), locator).await?
    {
        return Ok(Some(existing));
    }
    let Some(object) = object.filter(|o| o.confidential == confidential) else {
        return Ok(None);
    };
    let row = new_blob(s, write, object, locator)?;
    let stored = tx.blobs().insert_or_get(&row).await?;
    if stored.id == row.id {
        keep_new_object(tx, &*s.blobs, &stored, &object.staged).await?;
    }
    Ok(Some(stored))
}

/// The blob row of `object`, its DEK wrapped under the active KEK.
fn new_blob(
    s: &Services,
    write: &WriteKeys,
    object: &NewObject,
    locator: Option<Locator>,
) -> Result<Blob, AppError> {
    let mut row = write.blob(
        object.id,
        &object.staged,
        object.object_key.clone(),
        write.wrap_dek(&object.dek)?,
        locator,
        s.clock.now(),
    );
    // The staged header names the cipher the tenant used when it was written.
    row.cipher = object.cipher;
    Ok(row)
}

/// Deletes the staging objects, and every copy the upload does not reference: all but the
/// committed blob's after a commit, and after a failure each one whose blob row is not there
/// (the commit may have taken effect despite its error). Best effort: blob reconcile deletes
/// an object left behind once it stayed an orphan for the grace period.
async fn clean_up(
    s: &Services,
    ctx: &RequestContext,
    written: &Written,
    done: Option<&(Uploaded, Blob)>,
) {
    for key in &written.staging {
        discard(&*s.blobs, key).await;
    }
    for (id, key) in &written.copies {
        let used = match done {
            Some((_, blob)) => blob.object_key == *key,
            None => committed(s, ctx, *id).await,
        };
        if !used {
            discard(&*s.blobs, key).await;
        }
    }
}

/// Whether blob `id` was committed; `true` when that cannot be read, so its object stays.
async fn committed(s: &Services, ctx: &RequestContext, id: BlobId) -> bool {
    let Ok(mut tx) = s.uow.begin().await else {
        return true;
    };
    let found = tx.blobs().get(ctx.tenant, id).await;
    drop(tx);
    !matches!(found, Ok(None))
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
