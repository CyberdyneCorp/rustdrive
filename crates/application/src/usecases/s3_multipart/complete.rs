//! `CompleteMultipartUpload`: the named parts, in order, through an upload.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt};
use rustdrive_domain::{KekVersion, Scope, UploadTarget};

use super::metadata::{ObjectMetadata, apply_metadata};
use super::part::part_blob;
use super::target::write_target;
use super::{UploadRef, forget_upload, live_root, owned};
use crate::content::{Dek, MIN_PART_SIZE, read_range};
use crate::credentials::Principal;
use crate::error::{AppError, ErrorCode};
use crate::ports::blob_store::{BlobError, ByteStream};
use crate::ports::{BlobStore, MultipartPart, MultipartUpload};
use crate::usecases::Services;
use crate::usecases::upload::{StreamUpload, Uploaded, stream_upload};

/// The MIME type of an upload created without one.
const DEFAULT_MIME_TYPE: &str = "application/octet-stream";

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
/// Fails with the part list's [`PartsError`], and like the upload otherwise. A failure keeps
/// the upload and its parts, so the client can retry or abort.
pub async fn complete_multipart(
    s: &Services,
    principal: &Principal,
    cmd: CompleteMultipart,
) -> Result<Uploaded, CompleteError> {
    let completion = prepare_completion(s, principal, cmd).await?;
    Ok(finish_completion(s, principal, completion).await?)
}

/// A completion whose part list and target were checked, ready to stream.
pub struct Completion {
    upload: MultipartUpload,
    parts: Vec<MultipartPart>,
    dek: Dek,
    target: UploadTarget,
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
    let upload = owned(s, principal, &cmd.upload, Scope::Write).await?;
    let (stored, dek) = parts_and_key(s, &upload).await?;
    let parts = select_parts(&cmd.parts, &stored).map_err(CompleteError::Parts)?;
    let root = live_root(s, &upload).await?;
    let operation = "s3.complete_multipart_upload";
    let target = write_target(s, principal, &root, &upload.key, operation).await?;
    Ok(Completion {
        upload,
        parts,
        dek,
        target,
    })
}

/// Streams a prepared completion into the file; see [`complete_multipart`].
pub async fn finish_completion(
    s: &Services,
    principal: &Principal,
    completion: Completion,
) -> Result<Uploaded, AppError> {
    let Completion {
        upload,
        parts,
        dek,
        target,
    } = completion;
    let len = parts.iter().map(|p| p.size).sum();
    let mime_type = upload
        .mime_type
        .clone()
        .unwrap_or_else(|| DEFAULT_MIME_TYPE.into());
    let body = parts_body(s.blobs.clone(), &upload, dek, &parts);
    let cmd = StreamUpload {
        target,
        mime_type,
        len,
        body,
    };
    let uploaded = stream_upload(s, &principal.ctx, cmd).await?;
    let metadata = ObjectMetadata::from_map(&upload.metadata);
    let replaced = uploaded.version.number > 1;
    apply_metadata(s, principal, uploaded.node.id, replaced, &metadata).await?;
    discard(s, &upload).await;
    Ok(uploaded)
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

/// The parts' plaintext, one after the other, each decrypted and verified as it streams.
fn parts_body(
    store: Arc<dyn BlobStore>,
    upload: &MultipartUpload,
    dek: Dek,
    parts: &[MultipartPart],
) -> ByteStream {
    let dek = Arc::new(dek);
    let blobs: Vec<_> = parts.iter().map(|p| part_blob(upload, p)).collect();
    let stream = futures::stream::iter(blobs)
        .then(move |blob| {
            let (store, dek) = (store.clone(), dek.clone());
            async move { read_range(&*store, &blob, &dek, 0..blob.size).await }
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
