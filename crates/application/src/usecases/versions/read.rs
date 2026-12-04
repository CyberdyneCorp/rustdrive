//! List and get versions.

use rustdrive_domain::{Access, NodeId, Scope};

use super::{VersionRef, VersionView, load_file, load_version};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// One page of `file`'s versions, newest first.
///
/// Fails with `not_found` if the caller cannot read the file or it is not a file.
pub async fn list_versions(
    s: &Services,
    ctx: &RequestContext,
    file: NodeId,
    page: &PageRequest,
) -> Result<Page<VersionView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, file, Access::Read).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_file(tx.as_mut(), ctx.tenant, file, false).await?;
    let versions = tx.version_history().list(ctx.tenant, file, page).await?;
    Ok(versions.map(|v| VersionView::of(&node, v)))
}

/// One version of a file.
///
/// Fails with `not_found` if the caller cannot read the file or the version belongs to
/// another file.
pub async fn get_version(
    s: &Services,
    ctx: &RequestContext,
    target: VersionRef,
) -> Result<VersionView, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, target.file, Access::Read).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_file(tx.as_mut(), ctx.tenant, target.file, false).await?;
    let version = load_version(tx.as_mut(), &node, target.version).await?;
    Ok(VersionView::of(&node, version))
}
