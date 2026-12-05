//! List and get annotations.

use rustdrive_domain::{Access, NodeId, Scope};

use super::{AnnotationRef, AnnotationView, load_annotation, load_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::AnnotationFilter;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// One page of `file`'s annotations, oldest first, of every version unless `filter` says.
///
/// Fails with `not_found` if the caller cannot read the file, `invalid_request` for a folder
/// or shortcut.
pub async fn list_annotations(
    s: &Services,
    ctx: &RequestContext,
    file: NodeId,
    filter: AnnotationFilter,
    page: &PageRequest,
) -> Result<Page<AnnotationView>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, file, Access::Read).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_file(tx.as_mut(), ctx.tenant, file, false).await?;
    let found = tx
        .annotations()
        .list(ctx.tenant, file, filter, page)
        .await?;
    tx.rollback().await?;
    Ok(found.map(|a| AnnotationView::of(&node, a)))
}

/// One annotation of a file.
///
/// Fails with `not_found` if the caller cannot read the file or the annotation belongs to
/// another file.
pub async fn get_annotation(
    s: &Services,
    ctx: &RequestContext,
    target: AnnotationRef,
) -> Result<AnnotationView, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, target.file, Access::Read).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_file(tx.as_mut(), ctx.tenant, target.file, false).await?;
    let annotation = load_annotation(tx.as_mut(), ctx.tenant, target).await?;
    tx.rollback().await?;
    Ok(AnnotationView::of(&node, annotation))
}
