//! `CreateMultipartUpload`.

use std::time::Duration;

use rustdrive_domain::{MultipartId, Node, Scope};

use super::metadata::ObjectMetadata;
use super::target::authorize_key;
use crate::content::WriteKeys;
use crate::credentials::Principal;
use crate::error::AppError;
use crate::ports::MultipartUpload;
use crate::usecases::Services;

/// A multipart upload to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMultipart {
    /// The bucket's root folder.
    pub root: Node,
    pub key: String,
    pub mime_type: Option<String>,
    /// Applied to the object at completion.
    pub metadata: ObjectMetadata,
    /// How long the upload may stay incomplete (`s3.multipart_expiry_hours`).
    pub expiry: Duration,
}

/// Starts an upload of `key`: draws its random DEK, wraps it under the tenant's active KEK and
/// records it. Nothing is created in the tree before completion.
///
/// Needs write access where the key leads (the file, or the deepest existing folder): 404 or
/// 403 otherwise, `name_conflict` for a key naming a folder, `invalid_request` for a malformed
/// key.
pub async fn create_multipart(
    s: &Services,
    principal: &Principal,
    cmd: NewMultipart,
) -> Result<MultipartUpload, AppError> {
    let ctx = &principal.ctx;
    // The credential scope first, so its denials are recorded (a read-only credential is 403,
    // a key outside its folder 404); the token scope then stays a backstop.
    authorize_key(
        s,
        principal,
        &cmd.root,
        &cmd.key,
        "s3.create_multipart_upload",
    )
    .await?;
    ctx.require_scope(Scope::Write)?;
    let mut tx = s.uow.begin().await?;
    let write = s.keys.for_writing(tx.tenants(), ctx.tenant).await?;
    let now = s.clock.now();
    let upload = MultipartUpload {
        tenant: ctx.tenant,
        id: MultipartId::from_uuid(s.ids.next()),
        root: cmd.root.id,
        key: cmd.key,
        dek_wrapped: write.wrap_dek(&WriteKeys::random_dek()?)?,
        kek_version: write.kek_version().0,
        cipher: write.cipher(),
        mime_type: cmd.mime_type,
        metadata: cmd.metadata.to_map(),
        created_by: ctx.subject.clone(),
        created_at: now,
        expires_at: now + cmd.expiry,
    };
    tx.s3_multipart().create(&upload).await?;
    tx.commit().await?;
    Ok(upload)
}
