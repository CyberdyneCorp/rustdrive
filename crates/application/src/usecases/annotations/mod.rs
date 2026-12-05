//! Annotations on files: create, list, get, edit, resolve, reopen and delete (annotations
//! spec, design D-3.5, decisions C6, C7 and C16e).
//!
//! - Readers list and read a file's annotations; creating one needs `comment`. A caller who
//!   cannot read the file gets 404, one who reads it without the needed access 403 (A15).
//! - Only the author edits the body; any commenter resolves or reopens; the author (while a
//!   commenter) or a manager deletes.
//! - An annotation records the file's current version when it is made and is never moved or
//!   deleted by later versions; `on_current_version` is computed on read.
//! - Annotations attach to files only: a folder or a shortcut is 400 `invalid_request`. A
//!   trashed file's annotations are read-only (409 `conflict`) until it is restored.
//! - Every change writes `annotation.created|updated|resolved|reopened|deleted` in its
//!   transaction, with the annotation's ID, version and anchor type, never the body.

mod create;
mod delete;
mod read;
mod update;

#[cfg(test)]
mod tests;

pub use create::{CreateAnnotation, create_annotation};
pub use delete::delete_annotation;
pub use read::{get_annotation, list_annotations};
pub use update::{UpdateAnnotation, update_annotation};

use rustdrive_domain::{
    Annotation, AnnotationId, DomainError, EventKind, NewEvent, Node, NodeId, TenantId,
    ensure_annotatable,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;

/// One annotation of one file, as addressed by `/v1/files/{fileId}/annotations/{id}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnotationRef {
    pub file: NodeId,
    pub annotation: AnnotationId,
}

/// An annotation and whether it was made on its file's current version.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationView {
    pub annotation: Annotation,
    pub on_current_version: bool,
}

impl AnnotationView {
    fn of(file: &Node, annotation: Annotation) -> Self {
        Self {
            on_current_version: annotation.on_current_version(file),
            annotation,
        }
    }
}

/// The file `id`: `not_found` when it does not exist (or is quarantined), `invalid_request`
/// for a folder or shortcut. With `lock`, the row stays locked until the transaction ends, so
/// the changes to one file's annotations are serialized.
async fn load_file(
    tx: &mut dyn Tx,
    tenant: TenantId,
    id: NodeId,
    lock: bool,
) -> Result<Node, AppError> {
    let node = if lock {
        tx.tree().get_for_update(tenant, id).await?
    } else {
        tx.tree().get(tenant, id).await?
    };
    let node = node.ok_or_else(AppError::not_found)?;
    ensure_annotatable(&node)?;
    Ok(node)
}

/// Annotation `target` of the file; `not_found` if it belongs to another file.
async fn load_annotation(
    tx: &mut dyn Tx,
    tenant: TenantId,
    target: AnnotationRef,
) -> Result<Annotation, AppError> {
    tx.annotations()
        .get(tenant, target.file, target.annotation)
        .await?
        .ok_or_else(AppError::not_found)
}

/// A trashed file's annotations are read-only until it is restored.
fn ensure_live(file: &Node) -> Result<(), AppError> {
    if file.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    Ok(())
}

/// The `annotation.*` event of `kind`: IDs and the anchor type, never the body.
fn event(ctx: &RequestContext, kind: EventKind, file: &Node, a: &Annotation) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .node(file)
        .field("annotation_id", a.id.to_string())
        .field("version_id", a.version.to_string())
        .field("anchor_type", a.anchor.kind())
}
