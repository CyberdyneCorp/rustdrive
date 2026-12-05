//! Delete an annotation: its author while a commenter, or a manager.

use rustdrive_domain::{Access, EventKind, Scope};

use super::{AnnotationRef, ensure_live, event, load_annotation, load_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// Deletes the annotation and writes `annotation.deleted` (always audited).
///
/// Fails with `not_found` if the caller cannot read the file or the annotation belongs to
/// another file, `forbidden` unless the caller is the author with `comment` access or has
/// `manage` access, and `conflict` while the file is in the trash.
pub async fn delete_annotation(
    s: &Services,
    ctx: &RequestContext,
    target: AnnotationRef,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    let mut tx = s.uow.begin().await?;
    let found = tx
        .annotations()
        .get(ctx.tenant, target.file, target.annotation)
        .await?;
    tx.rollback().await?;
    // An unknown annotation answers 404 to readers, who can list the file's annotations anyway.
    let needed = match found {
        None => Access::Read,
        Some(a) if a.author == ctx.subject => Access::Comment,
        Some(_) => Access::Manage,
    };
    access::authorize_node(s, ctx, target.file, needed).await?;

    let mut tx = s.uow.begin().await?;
    let file = load_file(tx.as_mut(), ctx.tenant, target.file, true).await?;
    ensure_live(&file)?;
    let annotation = load_annotation(tx.as_mut(), ctx.tenant, target).await?;
    tx.annotations()
        .delete(ctx.tenant, file.id, annotation.id)
        .await?;
    let deleted = event(ctx, EventKind::AnnotationDeleted, &file, &annotation);
    tx.events().append(&deleted).await?;
    tx.commit().await
}
