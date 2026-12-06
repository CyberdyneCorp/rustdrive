//! `AbortMultipartUpload`, `ListParts` and `ListMultipartUploads`.

use rustdrive_domain::{MultipartId, Node, Scope};

use super::{UploadRef, forget_upload, key_reached, owned};
use crate::credentials::Principal;
use crate::error::AppError;
use crate::ports::page::PageRequest;
use crate::ports::{MultipartPart, MultipartUpload};
use crate::usecases::Services;

/// Deletes the caller's upload and its staged parts. Nothing was created in the tree. Once the
/// upload's record is gone, a staged object whose deletion fails is the expiry sweep's (its
/// part is recorded as orphaned), so the abort still succeeds; an upload deleted meanwhile is
/// `not_found`.
pub async fn abort_multipart(
    s: &Services,
    principal: &Principal,
    upload: &UploadRef,
) -> Result<(), AppError> {
    let upload = owned(
        s,
        principal,
        upload,
        (Scope::Write, "s3.abort_multipart_upload"),
    )
    .await?;
    if forget_upload(&*s.uow, &*s.blobs, &upload).await? {
        Ok(())
    } else {
        Err(AppError::not_found())
    }
}

/// One page of an upload's parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartList {
    pub upload: MultipartUpload,
    pub parts: Vec<MultipartPart>,
    /// The marker of the next page, when there is one.
    pub next_marker: Option<u16>,
}

/// The caller's upload's parts numbered above `marker`, at most `max`, by number.
pub async fn list_parts(
    s: &Services,
    principal: &Principal,
    upload: &UploadRef,
    marker: u16,
    max: usize,
) -> Result<PartList, AppError> {
    let upload = owned(s, principal, upload, (Scope::Read, "s3.list_parts")).await?;
    let mut tx = s.uow.begin().await?;
    let all = tx.s3_multipart().parts(upload.tenant, upload.id).await?;
    drop(tx);
    let (parts, more) = page(all.into_iter().filter(|p| p.number > marker), max);
    let next_marker = more.then(|| parts.last().map(|p| p.number)).flatten();
    Ok(PartList {
        upload,
        parts,
        next_marker,
    })
}

/// Which uploads to list: below a prefix, after the markers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadListing {
    pub prefix: String,
    /// Uploads of keys after this one, or of this key with an ID after `id_marker`.
    pub key_marker: Option<String>,
    pub id_marker: Option<MultipartId>,
    pub max: usize,
}

impl UploadListing {
    /// S3's markers: a key marker alone lists later keys; with an ID marker, later uploads
    /// of the same key too.
    fn is_after_markers(&self, upload: &MultipartUpload) -> bool {
        match (&self.key_marker, self.id_marker) {
            (None, _) => true,
            (Some(key), None) => upload.key > *key,
            (Some(key), Some(id)) => (upload.key.as_str(), upload.id) > (key.as_str(), id),
        }
    }
}

/// One page of uploads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadList {
    pub uploads: Vec<MultipartUpload>,
    /// Whether more follow the last one listed.
    pub truncated: bool,
}

/// The caller's uploads in progress in the bucket rooted at `root`, by key then ID. Other
/// users' uploads are never listed, nor those of keys the credential's folder root does not
/// reach.
pub async fn list_uploads(
    s: &Services,
    principal: &Principal,
    root: &Node,
    listing: &UploadListing,
) -> Result<UploadList, AppError> {
    let ctx = &principal.ctx;
    ctx.require_scope(Scope::Read)?;
    let mut mine = Vec::new();
    let mut request = PageRequest::first(PageRequest::MAX_LIMIT);
    loop {
        let mut tx = s.uow.begin().await?;
        let page = tx
            .s3_multipart()
            .list(ctx.tenant, root.id, &request)
            .await?;
        drop(tx);
        for upload in page.items {
            if listed(s, principal, root, listing, &upload).await? {
                mine.push(upload);
            }
        }
        if mine.len() > listing.max {
            break;
        }
        match page.next {
            Some(next) => request = PageRequest::after(next, request.limit),
            None => break,
        }
    }
    let (uploads, truncated) = page(mine.into_iter(), listing.max);
    Ok(UploadList { uploads, truncated })
}

/// Whether `upload` belongs in the caller's listing.
async fn listed(
    s: &Services,
    principal: &Principal,
    root: &Node,
    listing: &UploadListing,
    upload: &MultipartUpload,
) -> Result<bool, AppError> {
    let matches = upload.created_by == principal.ctx.subject
        && upload.key.starts_with(&listing.prefix)
        && listing.is_after_markers(upload);
    Ok(matches && key_reached(s, principal, root, &upload.key).await?)
}

/// The first `max` items and whether more follow.
fn page<T>(items: impl Iterator<Item = T>, max: usize) -> (Vec<T>, bool) {
    let mut items: Vec<T> = items.take(max.saturating_add(1)).collect();
    let more = items.len() > max;
    items.truncate(max);
    (items, more)
}
