//! Annotate the current version of a file.

use rustdrive_domain::{
    Access, Anchor, Annotation, AnnotationBody, AnnotationId, EventKind, NodeId, Scope,
};
use serde_json::Value;

use super::{AnnotationView, ensure_live, event, load_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// A new annotation on `file`, as the client sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateAnnotation {
    pub file: NodeId,
    /// The anchor's JSON form (see [`Anchor::parse`]).
    pub anchor: Value,
    /// A JSON object of at most 32 KiB serialized.
    pub body: Value,
}

/// Annotates the file's current version and writes `annotation.created`.
///
/// Fails with `invalid_anchor` (422) for an anchor that does not fit its type,
/// `invalid_request` for a body that is not a JSON object or for a folder or shortcut,
/// `payload_too_large` for a body over 32 KiB, `not_found` if the caller cannot read the file,
/// `forbidden` without `comment` access, and `conflict` while the file is in the trash or has
/// no content yet.
pub async fn create_annotation(
    s: &Services,
    ctx: &RequestContext,
    cmd: CreateAnnotation,
) -> Result<AnnotationView, AppError> {
    ctx.require_scope(Scope::Write)?;
    let anchor = Anchor::parse(&cmd.anchor).map_err(rustdrive_domain::DomainError::from)?;
    let body = AnnotationBody::parse(cmd.body)?;
    access::authorize_node(s, ctx, cmd.file, Access::Comment).await?;

    let mut tx = s.uow.begin().await?;
    let file = load_file(tx.as_mut(), ctx.tenant, cmd.file, false).await?;
    ensure_live(&file)?;
    let version = file
        .current_version
        .ok_or_else(|| AppError::conflict("the file has no content to annotate yet"))?;
    let annotation = Annotation {
        id: AnnotationId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        node: file.id,
        version,
        anchor,
        body,
        author: ctx.subject.clone(),
        created_at: s.clock.now(),
        edited_at: None,
        resolution: None,
    };
    tx.annotations().insert(&annotation).await?;
    let created = event(ctx, EventKind::AnnotationCreated, &file, &annotation);
    tx.events().append(&created).await?;
    tx.commit().await?;
    Ok(AnnotationView::of(&file, annotation))
}
