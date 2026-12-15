//! `UploadPart`: one part encrypted on arrival into its own staging object.

use rustdrive_crypto::DEFAULT_SEGMENT_SIZE;
use rustdrive_domain::{Blob, BlobId, BlobState, KekVersion, Scope};

use super::etag::part_etag;
use super::target::authorize_key;
use super::{UploadRef, delete_staged, live_root, owned};
use crate::content::{Dek, Header, cipher_kind, crypto_err, encrypt_to_staging};
use crate::credentials::Principal;
use crate::error::AppError;
use crate::ports::blob_store::ByteStream;
use crate::ports::{MultipartPart, MultipartUpload};
use crate::quota;
use crate::usecases::Services;

/// The largest part S3 accepts: 5 GiB.
pub const MAX_PART_BYTES: u64 = 5 << 30;
/// Parts are numbered 1 to 10 000.
pub const MAX_PART_NUMBER: u16 = 10_000;

/// A part's bytes and the upload they belong to.
pub struct NewPart {
    pub upload: UploadRef,
    pub number: u16,
    pub body: ByteStream,
}

impl std::fmt::Debug for NewPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewPart")
            .field("upload", &self.upload)
            .field("number", &self.number)
            .finish_non_exhaustive()
    }
}

/// Stages part `number` of the caller's upload and records it. A resent part replaces the
/// earlier one, whose staged object is deleted.
///
/// Fails with `invalid_request` for a part number outside 1 to 10 000, `not_found` for an
/// upload that is not the caller's (or whose bucket is gone), 404 or 403 when the caller may no
/// longer write where the key leads, `payload_too_large` above 5 GiB.
pub async fn upload_part(
    s: &Services,
    principal: &Principal,
    cmd: NewPart,
) -> Result<MultipartPart, AppError> {
    upload_part_declared(s, principal, cmd, None).await
}

/// [`upload_part`] of a part whose length the request declared: when that length plus the
/// upload's other staged parts does not fit the tenant's limit or the caller's cap, the part is
/// refused with `quota_exceeded` before any byte of it is read (quotas Q11). Advisory: the
/// completion's commit decides.
pub async fn upload_part_declared(
    s: &Services,
    principal: &Principal,
    cmd: NewPart,
    declared: Option<u64>,
) -> Result<MultipartPart, AppError> {
    if !(1..=MAX_PART_NUMBER).contains(&cmd.number) {
        return Err(AppError::invalid("part numbers run from 1 to 10000"));
    }
    let upload = owned(s, principal, &cmd.upload, (Scope::Write, "s3.upload_part")).await?;
    let root = live_root(s, &upload).await?;
    authorize_key(s, principal, &root, &upload.key, "s3.upload_part").await?;
    if let Some(len) = declared {
        precheck_part(s, principal, &upload, cmd.number, len).await?;
    }
    let (dek, staging_key) = part_keys(s, &upload).await?;
    let header =
        Header::generate(cipher_kind(upload.cipher), upload.kek_version).map_err(crypto_err)?;
    let staged = encrypt_to_staging(
        s.blobs.clone(),
        staging_key,
        &dek,
        header,
        cmd.body,
        MAX_PART_BYTES,
    )
    .await?;
    let part = MultipartPart {
        tenant: upload.tenant,
        upload: upload.id,
        number: cmd.number,
        size: staged.plaintext_len,
        etag: part_etag(&staged.key),
        staging_key: staged.key,
        created_at: s.clock.now(),
    };
    match record(s, &part).await {
        Ok(replaced) => {
            if let Some(old) = replaced {
                // Best effort: the part is recorded; a leftover holds only ciphertext.
                let _ = delete_staged(&*s.blobs, &old.staging_key).await;
            }
            Ok(part)
        }
        Err(err) => {
            // The record failed, so nothing names the new object.
            let _ = delete_staged(&*s.blobs, &part.staging_key).await;
            Err(err)
        }
    }
}

/// The fast check of part `number` of `len` bytes: with the upload's other staged parts (a
/// resent part replaces its earlier self), it must fit the caller's limits.
async fn precheck_part(
    s: &Services,
    principal: &Principal,
    upload: &MultipartUpload,
    number: u16,
    len: u64,
) -> Result<(), AppError> {
    let ctx = &principal.ctx;
    let mut tx = s.uow.begin().await?;
    let checked = async {
        let parts = tx.s3_multipart().parts(upload.tenant, upload.id).await?;
        let staged = parts
            .iter()
            .filter(|p| p.number != number)
            .fold(len, |total, p| total.saturating_add(p.size));
        quota::precheck(tx.as_mut(), ctx.tenant, &ctx.subject, staged).await
    }
    .await;
    tx.rollback().await?;
    checked
}

/// The upload's DEK and a new random staging key for the part.
async fn part_keys(s: &Services, upload: &MultipartUpload) -> Result<(Dek, String), AppError> {
    let mut tx = s.uow.begin().await?;
    let version = KekVersion(upload.kek_version);
    let dek = s
        .keys
        .unwrap_dek(tx.tenants(), upload.tenant, version, &upload.dek_wrapped)
        .await?;
    let write = s.keys.for_writing(tx.tenants(), upload.tenant).await?;
    Ok((dek, write.random_staging_key()?))
}

/// Records the part; an upload aborted meanwhile is `not_found`.
async fn record(s: &Services, part: &MultipartPart) -> Result<Option<MultipartPart>, AppError> {
    let mut tx = s.uow.begin().await?;
    let replaced = tx.s3_multipart().put_part(part).await?;
    tx.commit().await?;
    Ok(replaced)
}

/// The staged part as a blob row, so `content::read_range` can decrypt it: never stored.
pub(super) fn part_blob(upload: &MultipartUpload, part: &MultipartPart) -> Blob {
    Blob {
        id: BlobId::from_uuid(uuid::Uuid::nil()),
        tenant: upload.tenant,
        locator: None,
        object_key: part.staging_key.clone(),
        size: part.size,
        refcount: 0,
        wrapped_dek: None,
        kek_version: KekVersion(upload.kek_version),
        cipher: upload.cipher,
        segment_size: DEFAULT_SEGMENT_SIZE,
        confidential: false,
        state: BlobState::Active,
        created_at: part.created_at,
    }
}
