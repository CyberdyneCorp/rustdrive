//! Streamed, decrypted downloads with segment-aligned ranges (task 7.5).
//!
//! A download has two steps, so an interface can answer conditional requests before it touches
//! blob storage:
//!
//! 1. [`locate`] checks read access (404 and an `authz.denied` event otherwise, decision A15),
//!    picks the current or the named version, and unwraps the blob's DEK. A destroyed blob or
//!    KEK fails here with 410 `content_destroyed`.
//! 2. [`open`] resolves the requested range against the content's size (416 when nothing is
//!    selected) and returns a stream that fetches and authenticates only the segments covering
//!    it. The stream holds at most one segment plus one storage read, whatever the file size;
//!    a segment that fails authentication ends it with an `integrity` error, so nothing
//!    unverified is ever released.

use std::fmt;
use std::ops::Range;

use rustdrive_domain::{Access, Blob, Node, NodeId, NodeKind, Scope, TenantId, Version, VersionId};

use crate::content::{Dek, PlainStream, RangeSpec, read_range};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

#[cfg(any(test, feature = "fakes"))]
pub mod testing;

#[cfg(test)]
mod tests;

/// A readable version of a file, ready to be streamed.
pub struct FileContent {
    pub node: Node,
    pub version: Version,
    blob: Blob,
    dek: Dek,
}

impl FileContent {
    /// Plaintext size in bytes.
    pub fn size(&self) -> u64 {
        self.blob.size
    }

    /// The stored content (its blob), which thumbnails are kept by.
    pub(crate) fn blob(&self) -> &Blob {
        &self.blob
    }
}

impl fmt::Debug for FileContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileContent")
            .field("node", &self.node.id)
            .field("version", &self.version.id)
            .field("blob", &self.blob)
            .finish_non_exhaustive()
    }
}

/// The bytes a request selects from a file, resolved before anything is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The selected bytes: `0..size` for the whole content.
    pub range: Range<u64>,
    /// Whether a range was asked for (206 rather than 200).
    pub partial: bool,
    /// The whole content's size.
    pub size: u64,
}

/// The selected plaintext of a file, as a verified stream.
pub struct Opened {
    pub selection: Selection,
    pub body: PlainStream,
}

impl fmt::Debug for Opened {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Opened")
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

/// The content of `node`'s current version, or of `version` when given.
///
/// Fails with `not_found` when the caller cannot read the node, the node has no content yet,
/// or `version` belongs to another node; `invalid_request` for folders and shortcuts;
/// `content_destroyed` when the content's key was shredded.
pub async fn locate(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    version: Option<VersionId>,
) -> Result<FileContent, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node_for(s, ctx, node, Access::Read, Some("file.download")).await?;
    load(s, ctx.tenant, node, version).await
}

/// Like [`locate`] for a caller whose access was decided elsewhere (a share link, which
/// grants by subtree rather than through `AuthzPort`).
pub(crate) async fn load(
    s: &Services,
    tenant: TenantId,
    node: NodeId,
    version: Option<VersionId>,
) -> Result<FileContent, AppError> {
    let mut tx = s.uow.begin().await?;
    let node = tx
        .tree()
        .get(tenant, node)
        .await?
        .ok_or_else(AppError::not_found)?;
    let wanted = version_to_read(&node, version)?;
    let version = tx
        .version_history()
        .get(tenant, wanted)
        .await?
        .filter(|v| v.node == node.id)
        .ok_or_else(AppError::not_found)?;
    let blob = tx.blobs().get(tenant, version.blob).await?.ok_or_else(|| {
        AppError::internal(format!("blob {} of a version is missing", version.blob))
    })?;
    let dek = s.keys.dek_for_blob(tx.tenants(), &blob).await?;
    Ok(FileContent {
        node,
        version,
        blob,
        dek,
    })
}

fn version_to_read(node: &Node, requested: Option<VersionId>) -> Result<VersionId, AppError> {
    if node.kind != NodeKind::File {
        return Err(AppError::invalid("only files have content"));
    }
    requested
        .or(node.current_version)
        .ok_or_else(AppError::not_found)
}

/// Resolves `range` against `content` (all of it when `None`) without reading blob storage,
/// so a `HEAD` can be answered from metadata alone.
///
/// Fails with `range_not_satisfiable` when the range selects nothing.
pub fn select(content: &FileContent, range: Option<RangeSpec>) -> Result<Selection, AppError> {
    let size = content.size();
    let selected = match range {
        Some(spec) => spec.resolve(size)?,
        None => 0..size,
    };
    Ok(Selection {
        range: selected,
        partial: range.is_some(),
        size,
    })
}

/// Opens `range` of `content` (all of it when `None`).
///
/// Fails like [`select`], and with `integrity` when the stored header does not match the
/// blob; later integrity failures end the stream.
pub async fn open(
    s: &Services,
    content: &FileContent,
    range: Option<RangeSpec>,
) -> Result<Opened, AppError> {
    let selection = select(content, range)?;
    let body = read_range(
        &*s.blobs,
        &content.blob,
        &content.dek,
        selection.range.clone(),
    )
    .await?;
    Ok(Opened { selection, body })
}
