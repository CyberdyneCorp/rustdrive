//! `CompleteMultipartUpload`: the named parts, in order, through an upload.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, TryStreamExt};
use rustdrive_domain::{KekVersion, MultipartId, Node, Scope, TenantId, UploadTarget};
use uuid::Uuid;

use super::metadata::{ObjectMetadata, apply_metadata_after_commit};
use super::part::part_blob;
use super::target::write_target;
use super::{UploadRef, forget_upload, live_root, owned};
use crate::content::{Dek, MIN_PART_SIZE, read_range};
use crate::credentials::Principal;
use crate::error::{AppError, ErrorCode};
use crate::ports::blob_store::{BlobError, ByteStream};
use crate::ports::{BlobStore, Clock, MultipartPart, MultipartUpload};
use crate::uow::UnitOfWork;
use crate::usecases::Services;
use crate::usecases::upload::{StreamUpload, Uploaded, precheck_write, stream_upload};

/// The MIME type of an upload created without one.
const DEFAULT_MIME_TYPE: &str = "application/octet-stream";
/// How long a completion's claim lasts unless renewed; it is renewed as each part starts, so
/// one part (at most 5 GiB) has this long to stream.
const CLAIM: Duration = Duration::from_hours(1);

/// A part as the client names it at completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedPart {
    pub number: u16,
    /// Quoted or not.
    pub etag: String,
}

/// The completion of an upload with the parts the client lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteMultipart {
    pub upload: UploadRef,
    pub parts: Vec<RequestedPart>,
}

/// Why the client's part list cannot complete the upload (S3 has a code for each).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartsError {
    /// No part listed (S3 `MalformedXML`).
    Empty,
    /// A part was never uploaded or its `ETag` differs (`InvalidPart`).
    InvalidPart,
    /// The part numbers do not ascend (`InvalidPartOrder`).
    InvalidPartOrder,
    /// A part other than the last is under 5 MiB (`EntityTooSmall`).
    EntityTooSmall,
}

/// A failed completion: a part list S3 refuses with its own code, or any other failure.
#[derive(Debug)]
pub enum CompleteError {
    Parts(PartsError),
    App(AppError),
}

impl From<AppError> for CompleteError {
    fn from(err: AppError) -> Self {
        Self::App(err)
    }
}

/// Completes the caller's upload: checks the part list, then stores the parts' plaintext in
/// order as a new file at the upload's key (with missing folders) or a new version of the file
/// there, applies the metadata sent at creation, and deletes the staged parts and the upload.
///
/// One completion of an upload runs at a time, on any node: a second one (a client retrying
/// a completion that timed out) is `conflict` (S3 `OperationAborted`) while the first holds
/// its claim, so the upload commits once.
///
/// Fails with the part list's [`PartsError`], and like the upload otherwise. A failure before
/// the commit keeps the upload and its parts, so the client can retry or abort.
pub async fn complete_multipart(
    s: &Services,
    principal: &Principal,
    cmd: CompleteMultipart,
) -> Result<Completed, CompleteError> {
    let completion = prepare_completion(s, principal, cmd).await?;
    Ok(finish_completion(s, principal, completion).await?)
}

/// A completed upload.
#[derive(Debug)]
pub struct Completed {
    pub uploaded: Uploaded,
    /// Why the metadata sent at creation could not be applied, if it could not: the object is
    /// stored and the upload gone all the same, so this is for the protocol layer to log, not
    /// the client's error.
    pub metadata_error: Option<AppError>,
}

/// A completion whose part list and target were checked and whose claim is held, ready to
/// stream. Dropped unfinished, its claim lapses after [`CLAIM`].
pub struct Completion {
    upload: MultipartUpload,
    parts: Vec<MultipartPart>,
    dek: Dek,
    target: UploadTarget,
    token: Uuid,
}

impl std::fmt::Debug for Completion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Completion")
            .field("upload", &self.upload.id)
            .field("parts", &self.parts.len())
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// The checks of [`complete_multipart`], before anything is read. A protocol layer answers
/// their failures with a plain error status, then runs [`finish_completion`] while it keeps
/// the connection alive.
pub async fn prepare_completion(
    s: &Services,
    principal: &Principal,
    cmd: CompleteMultipart,
) -> Result<Completion, CompleteError> {
    let upload = owned(
        s,
        principal,
        &cmd.upload,
        (Scope::Write, "s3.complete_multipart_upload"),
    )
    .await?;
    let (stored, dek) = parts_and_key(s, &upload).await?;
    let parts = select_parts(&cmd.parts, &stored).map_err(CompleteError::Parts)?;
    let root = live_root(s, &upload).await?;
    let claim = Claim::of(s, &upload, s.ids.next());
    if !claim.renew().await? {
        return Err(AppError::conflict("the upload is being completed").into());
    }
    let target = match checked_target(s, principal, (&root, &upload.key), &parts).await {
        Ok(target) => target,
        Err(err) => {
            claim.release().await;
            return Err(err.into());
        }
    };
    Ok(Completion {
        upload,
        parts,
        dek,
        target,
        token: claim.token,
    })
}

/// Where the completed object goes, checked for write access first and then, by the parts'
/// total, against the caller's limits (quotas Q11): a refusal is a plain error answer and
/// keeps the upload and its parts.
async fn checked_target(
    s: &Services,
    principal: &Principal,
    (root, key): (&Node, &str),
    parts: &[MultipartPart],
) -> Result<UploadTarget, AppError> {
    let operation = "s3.complete_multipart_upload";
    let target = write_target(s, principal, root, key, operation).await?;
    let total = parts.iter().fold(0u64, |t, p| t.saturating_add(p.size));
    precheck_write(s, &principal.ctx, total).await?;
    Ok(target)
}

/// Streams a prepared completion into the file; see [`complete_multipart`].
pub async fn finish_completion(
    s: &Services,
    principal: &Principal,
    completion: Completion,
) -> Result<Completed, AppError> {
    let Completion {
        upload,
        parts,
        dek,
        target,
        token,
    } = completion;
    let claim = Claim::of(s, &upload, token);
    let len = parts.iter().map(|p| p.size).sum();
    let mime_type = upload
        .mime_type
        .clone()
        .unwrap_or_else(|| DEFAULT_MIME_TYPE.into());
    let body = parts_body(s.blobs.clone(), &upload, dek, &parts, claim.clone());
    let cmd = StreamUpload {
        target,
        mime_type,
        len,
        body,
    };
    let uploaded = match stream_upload(s, &principal.ctx, cmd).await {
        Ok(uploaded) => uploaded,
        Err(err) => {
            claim.release().await;
            return Err(err);
        }
    };
    // The object is stored: from here on nothing fails the completion, and the upload goes
    // whatever happens to its metadata, so a retry cannot commit it again.
    let metadata = ObjectMetadata::from_map(&upload.metadata);
    let metadata_error = apply_metadata_after_commit(s, principal, &uploaded, &metadata).await;
    discard(s, &upload).await;
    Ok(Completed {
        uploaded,
        metadata_error,
    })
}

/// A completion's claim on its upload (migration 0730).
#[derive(Clone)]
struct Claim {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    tenant: TenantId,
    upload: MultipartId,
    token: Uuid,
}

impl Claim {
    /// The claim `token` on `upload`, taken or not.
    fn of(s: &Services, upload: &MultipartUpload, token: Uuid) -> Self {
        Self {
            uow: s.uow.clone(),
            clock: s.clock.clone(),
            tenant: upload.tenant,
            upload: upload.id,
            token,
        }
    }

    /// Takes or extends the claim for another [`CLAIM`]; false when another completion holds
    /// it (or the upload is gone).
    async fn renew(&self) -> Result<bool, AppError> {
        let now = self.clock.now();
        let mut tx = self.uow.begin().await?;
        let held = tx
            .s3_multipart()
            .claim_completion(self.tenant, self.upload, self.token, now, now + CLAIM)
            .await?;
        tx.commit().await?;
        Ok(held)
    }

    /// [`Self::renew`] as a part starts: a lost claim ends the stream.
    async fn keep(&self) -> Result<(), AppError> {
        if self.renew().await? {
            Ok(())
        } else {
            Err(AppError::conflict(
                "the upload's completion was taken over, or the upload is gone",
            ))
        }
    }

    /// Lets another completion run. Best effort: a claim left behind lapses after [`CLAIM`].
    async fn release(&self) {
        let release = async {
            let mut tx = self.uow.begin().await?;
            tx.s3_multipart()
                .release_completion(self.tenant, self.upload, self.token)
                .await?;
            tx.commit().await
        };
        let _: Result<(), AppError> = release.await;
    }
}

/// The upload's stored parts and its DEK.
async fn parts_and_key(
    s: &Services,
    upload: &MultipartUpload,
) -> Result<(Vec<MultipartPart>, Dek), AppError> {
    let mut tx = s.uow.begin().await?;
    let parts = tx.s3_multipart().parts(upload.tenant, upload.id).await?;
    let version = KekVersion(upload.kek_version);
    let dek = s
        .keys
        .unwrap_dek(tx.tenants(), upload.tenant, version, &upload.dek_wrapped)
        .await?;
    Ok((parts, dek))
}

/// The stored parts the client lists, in its order, checked as S3 does.
pub(super) fn select_parts(
    requested: &[RequestedPart],
    stored: &[MultipartPart],
) -> Result<Vec<MultipartPart>, PartsError> {
    if requested.is_empty() {
        return Err(PartsError::Empty);
    }
    if requested.windows(2).any(|w| w[0].number >= w[1].number) {
        return Err(PartsError::InvalidPartOrder);
    }
    let by_number: BTreeMap<u16, &MultipartPart> = stored.iter().map(|p| (p.number, p)).collect();
    let selected = requested
        .iter()
        .map(|r| {
            by_number
                .get(&r.number)
                .filter(|p| p.etag == r.etag.trim_matches('"'))
                .map(|p| (*p).clone())
                .ok_or(PartsError::InvalidPart)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (_, all_but_last) = selected.split_last().ok_or(PartsError::Empty)?;
    if all_but_last.iter().any(|p| p.size < MIN_PART_SIZE as u64) {
        return Err(PartsError::EntityTooSmall);
    }
    Ok(selected)
}

/// The parts' plaintext, one after the other, each decrypted and verified as it streams; the
/// claim is renewed as each part starts.
fn parts_body(
    store: Arc<dyn BlobStore>,
    upload: &MultipartUpload,
    dek: Dek,
    parts: &[MultipartPart],
    claim: Claim,
) -> ByteStream {
    let dek = Arc::new(dek);
    let blobs: Vec<_> = parts.iter().map(|p| part_blob(upload, p)).collect();
    let stream = futures::stream::iter(blobs)
        .then(move |blob| {
            let (store, dek, claim) = (store.clone(), dek.clone(), claim.clone());
            async move {
                claim.keep().await?;
                read_range(&*store, &blob, &dek, 0..blob.size).await
            }
        })
        .try_flatten()
        .map_err(blob_error);
    Box::pin(stream)
}

/// A failed part read, as the upload's body error: retryable failures stay retryable.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(blob_error)`"
)]
fn blob_error(err: AppError) -> BlobError {
    if err.code() == ErrorCode::Unavailable {
        BlobError::Transport(err.to_string())
    } else {
        BlobError::InvalidRequest(format!("a staged part cannot be read: {err}"))
    }
}

/// Deletes the upload and its staged parts once the object is stored. Best effort: the object
/// is stored whatever happens here, and the expiry sweep deletes what is left (an upload, or
/// the objects of the orphaned parts its deletion recorded).
async fn discard(s: &Services, upload: &MultipartUpload) {
    // The object is stored; a failed cleanup is not the client's error.
    let _ = forget_upload(&*s.uow, &*s.blobs, upload).await;
}
