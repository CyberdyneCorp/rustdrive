//! S3 writes (tasks 2.4 to 2.6, design D-4a.2, decisions C8 to C11 of D-4a.6): object keys as
//! upload targets, the S3 metadata namespaces, and multipart uploads.
//!
//! # Keys as targets ([`write_target`], [`ensure_folder`], [`delete_key`])
//!
//! A key below a bucket root names a file: an existing one gets a new version, a missing one
//! is created together with its missing folders (`tree::ensure_path`). The credential scope
//! and the user's access are checked on the existing file, or on the deepest existing folder
//! of the key (`object_paths::authorize`, which records denials). A key ending in `/` is an S3
//! folder marker and names a folder.
//!
//! [`delete_key`] puts the file a key names in the trash (or the empty folder of a folder
//! marker); a missing key is no error.
//!
//! # Metadata ([`ObjectMetadata`], [`apply_metadata`])
//!
//! `x-amz-meta-*` headers are the `s3.meta` document and tags the `s3.tags` document, both
//! written as `MetadataWriter::Protocol(S3)` (C11). An S3 write replaces the object, so a new
//! version without them deletes the old documents. They are written after the content
//! commits ([`apply_metadata_after_commit`]); a failure there does not fail the write.
//!
//! # Multipart uploads
//!
//! Parts arrive in any order, on any node, and can be resent (C9):
//!
//! - [`create_multipart`] draws the upload's random DEK, wraps it under the tenant KEK and
//!   records the upload (`MultipartRepo`), with the metadata to apply at completion and an
//!   expiry of `s3.multipart_expiry_hours`.
//! - [`upload_part`] encrypts the part on arrival under that DEK into its own staging object
//!   and records it; a resent part replaces the record and its object is deleted (and recorded
//!   as orphaned, so the sweep deletes it if that fails).
//! - [`complete_multipart`] checks the client's part list, then streams the parts' plaintext in
//!   order through [`stream_upload`](crate::usecases::upload::stream_upload): an internal
//!   resumable session for anything above the simple-upload limit, so commit, versions,
//!   events and audit are an upload's and nothing is buffered whole. It then deletes the
//!   staged objects and the upload. A completion claims the upload first (renewed as each part
//!   starts), so a retried or concurrent one cannot commit it twice.
//! - [`abort_multipart`] deletes the staged objects, then the upload.
//! - [`MultipartExpiry`] (the `s3.multipart_expiry` singleton) aborts expired uploads. It also
//!   sweeps orphaned parts: the database records the staging key of every deleted part row
//!   (migration 0730), so the objects of uploads dropped with a bucket root deleted for good
//!   (`ON DELETE CASCADE`), or of a part recorded during an abort, are deleted too.
//!
//! An upload belongs to whoever created it: anyone else gets `not_found`, as does a request
//! naming another bucket or key than the upload's, or a credential whose folder root does not
//! reach the upload's key (`ListMultipartUploads` leaves those out too).
//!
//! The `ETag` of an object version is [`object_etag`] (C10).

mod abort;
mod complete;
mod create;
mod delete;
mod etag;
mod expiry;
mod metadata;
mod part;
mod target;

#[cfg(test)]
mod tests;

pub use abort::{PartList, UploadList, UploadListing, abort_multipart, list_parts, list_uploads};
pub use complete::{
    CompleteError, CompleteMultipart, Completed, Completion, PartsError, RequestedPart,
    complete_multipart, finish_completion, prepare_completion,
};
pub use create::{NewMultipart, create_multipart};
pub use delete::{Deleted, delete_key};
pub use etag::{folder_etag, object_etag, part_etag};
pub use expiry::MultipartExpiry;
pub use metadata::{
    META_NAMESPACE, ObjectMetadata, TAGS_NAMESPACE, apply_metadata, apply_metadata_after_commit,
    object_metadata, put_tags,
};
pub use part::{MAX_PART_BYTES, MAX_PART_NUMBER, NewPart, upload_part, upload_part_declared};
pub use target::{ensure_folder, write_target};

use rustdrive_domain::{Access, MultipartId, Node, NodeId, Scope};

use crate::credentials::Principal;
use crate::error::{AppError, ErrorCode};
use crate::ports::blob_store::BlobError;
use crate::ports::{BlobStore, MultipartUpload};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::object_paths::{self, Resolved};
use crate::usecases::{Services, access};

/// Names an upload in a request: its ID, and the bucket root and key the client sent with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadRef {
    pub upload: MultipartId,
    pub root: NodeId,
    pub key: String,
}

/// The caller's upload `upload.upload` at `upload.root` and `upload.key`; any other is
/// `not_found` (S3 `NoSuchUpload`). The credential's scope is checked as
/// `object_paths::authorize` checks it, and its denials are recorded as `operation`: a key the
/// folder root does not reach is `not_found`, and needing `Scope::Write` through a read-only
/// credential is `forbidden`.
async fn owned(
    s: &Services,
    principal: &Principal,
    upload: &UploadRef,
    (scope, operation): (Scope, &'static str),
) -> Result<MultipartUpload, AppError> {
    let ctx = &principal.ctx;
    let mut tx = s.uow.begin().await?;
    let found = tx.s3_multipart().get(ctx.tenant, upload.upload).await?;
    drop(tx);
    let found = found
        .filter(|u| u.created_by == ctx.subject && u.root == upload.root && u.key == upload.key)
        .ok_or_else(AppError::not_found)?;
    check_credential_scope(s, principal, &found, (scope, operation)).await?;
    ctx.require_scope(scope)?;
    Ok(found)
}

/// The credential-scope part of [`owned`]: the folder root first (outside it, the upload is
/// not in the credential's namespace), then the read-only flag.
async fn check_credential_scope(
    s: &Services,
    principal: &Principal,
    upload: &MultipartUpload,
    (scope, operation): (Scope, &'static str),
) -> Result<(), AppError> {
    let read_only = scope == Scope::Write && !principal.scope.allows_write();
    let rooted = principal.scope.root.is_some();
    if !rooted && !read_only {
        return Ok(());
    }
    let ctx = &principal.ctx;
    let needed = if scope == Scope::Write {
        Access::Write
    } else {
        Access::Read
    };
    let node = key_node(s, upload).await?;
    if rooted {
        // A key that names nothing is outside every folder: denied on the bucket root.
        let target = node.unwrap_or(upload.root);
        if node.is_none() || !object_paths::reaches(s, principal, target).await? {
            return Err(access::deny_node_for(s, ctx, target, false, needed, operation).await);
        }
    }
    if read_only {
        // As `object_paths::authorize`: 404 when the user cannot read the node any more.
        let node = node.unwrap_or(upload.root);
        access::authorize_node_for(s, ctx, node, Access::Read, Some(operation)).await?;
        let detail = "this credential is read-only";
        return Err(access::deny_node_operation(s, ctx, node, needed, operation, detail).await);
    }
    Ok(())
}

/// The node the upload's key names, else the deepest existing folder on its path; `None` when
/// the bucket root is gone or the key cannot be resolved (through a file, malformed).
async fn key_node(s: &Services, upload: &MultipartUpload) -> Result<Option<NodeId>, AppError> {
    match live_root(s, upload).await {
        Ok(root) => resolved_node(s, &root, &upload.key).await,
        Err(err) if err.code() == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// The node `key` names below `root`, else the deepest existing folder on its path (where a
/// completion would create it); `None` when the key cannot be resolved (through a file,
/// malformed).
async fn resolved_node(s: &Services, root: &Node, key: &str) -> Result<Option<NodeId>, AppError> {
    match object_paths::resolve_path(s, root, key).await {
        Ok(Resolved::Found(node) | Resolved::Missing { parent: node, .. }) => Ok(Some(node.id)),
        Err(err) if matches!(err.code(), ErrorCode::NotFound | ErrorCode::InvalidRequest) => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Whether the credential's folder root reaches `key` below `root` (see [`resolved_node`]); a
/// key that cannot be resolved is not reached.
async fn key_reached(
    s: &Services,
    principal: &Principal,
    root: &Node,
    key: &str,
) -> Result<bool, AppError> {
    if principal.scope.root.is_none() {
        return Ok(true);
    }
    match resolved_node(s, root, key).await? {
        Some(node) => object_paths::reaches(s, principal, node).await,
        None => Ok(false),
    }
}

/// The upload's bucket root, while it is a live folder.
async fn live_root(s: &Services, upload: &MultipartUpload) -> Result<Node, AppError> {
    let mut tx = s.uow.begin().await?;
    let root = tx.tree().get(upload.tenant, upload.root).await?;
    drop(tx);
    root.filter(|n| n.is_folder() && !n.is_trashed())
        .ok_or_else(AppError::not_found)
}

/// Deletes the upload, then its parts' staged objects; returns whether the upload existed.
///
/// The rows go first: deleting them records every part as orphaned (migration 0730), so an
/// object whose deletion fails here (ignored), or a part recorded meanwhile, is deleted by the
/// expiry sweep; nothing can be left that no record names. Only the deletion of the rows can
/// fail this.
async fn forget_upload(
    uow: &dyn UnitOfWork,
    store: &dyn BlobStore,
    upload: &MultipartUpload,
) -> Result<bool, AppError> {
    forget_in(uow.begin().await?, store, upload).await
}

/// [`forget_upload`] in `tx`, which it commits: the expiry hands it a transaction that passed
/// the tenant gate (phase 8, T5).
async fn forget_in(
    mut tx: Box<dyn Tx>,
    store: &dyn BlobStore,
    upload: &MultipartUpload,
) -> Result<bool, AppError> {
    let parts = tx.s3_multipart().parts(upload.tenant, upload.id).await?;
    let existed = tx.s3_multipart().delete(upload.tenant, upload.id).await?;
    tx.commit().await?;
    for part in &parts {
        // The sweep retries a failure, through the part's orphan record.
        let _ = delete_staged(store, &part.staging_key).await;
    }
    Ok(existed)
}

/// Deletes a staged object; one already gone counts as deleted.
async fn delete_staged(store: &dyn BlobStore, key: &str) -> Result<(), AppError> {
    match store.delete(key).await {
        Ok(()) | Err(BlobError::NotFound) => Ok(()),
        Err(err) => Err(err.into()),
    }
}
