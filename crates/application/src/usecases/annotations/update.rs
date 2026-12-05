//! Edit an annotation's body (its author), resolve or reopen it (any commenter).

use rustdrive_domain::{
    Access, Annotation, AnnotationBody, EventKind, NewEvent, Node, Resolution, Scope, Timestamp,
};
use serde_json::Value;

use super::{AnnotationRef, AnnotationView, ensure_live, event, load_annotation, load_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// What to change; `None` leaves a property as it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UpdateAnnotation {
    /// The new body (author only): a JSON object of at most 32 KiB serialized.
    pub body: Option<Value>,
    /// `true` resolves, `false` reopens.
    pub resolved: Option<bool>,
}

/// Applies `change` and writes `annotation.updated` for a new body and `annotation.resolved`
/// or `annotation.reopened` for a new state. A change that changes nothing writes nothing.
///
/// Fails with `not_found` if the caller cannot read the file or the annotation belongs to
/// another file, `forbidden` without `comment` access or when someone other than the author
/// sends a body, `invalid_request` or `payload_too_large` for a bad body, and `conflict` while
/// the file is in the trash.
pub async fn update_annotation(
    s: &Services,
    ctx: &RequestContext,
    target: AnnotationRef,
    change: UpdateAnnotation,
) -> Result<AnnotationView, AppError> {
    ctx.require_scope(Scope::Write)?;
    let body = change.body.map(AnnotationBody::parse).transpose()?;
    access::authorize_node(s, ctx, target.file, Access::Comment).await?;

    let mut tx = s.uow.begin().await?;
    let file = load_file(tx.as_mut(), ctx.tenant, target.file, true).await?;
    ensure_live(&file)?;
    let old = load_annotation(tx.as_mut(), ctx.tenant, target).await?;
    if body.is_some() && old.author != ctx.subject {
        tx.rollback().await?;
        return Err(deny_body_edit(s, ctx, &file).await);
    }
    let new = changed(&old, body, change.resolved, ctx, s.clock.now());
    if new == old {
        tx.rollback().await?;
        return Ok(AnnotationView::of(&file, new));
    }
    tx.annotations().update(&new).await?;
    for event in events(ctx, &file, &old, &new) {
        tx.events().append(&event).await?;
    }
    tx.commit().await?;
    Ok(AnnotationView::of(&file, new))
}

/// A body edit by someone other than the author: 403, audited like every denial.
async fn deny_body_edit(s: &Services, ctx: &RequestContext, file: &Node) -> AppError {
    access::deny_node_operation(
        s,
        ctx,
        file.id,
        Access::Comment,
        "annotation.edit_body",
        "only its author edits an annotation's body",
    )
    .await
}

/// `old` with the new body (stamping `edited_at` when it differs) and the new state applied.
fn changed(
    old: &Annotation,
    body: Option<AnnotationBody>,
    resolved: Option<bool>,
    ctx: &RequestContext,
    now: Timestamp,
) -> Annotation {
    let mut new = old.clone();
    if let Some(body) = body.filter(|b| *b != old.body) {
        new.body = body;
        new.edited_at = Some(now);
    }
    match resolved {
        Some(true) if old.resolution.is_none() => {
            new.resolution = Some(Resolution {
                by: ctx.subject.clone(),
                at: now,
            });
        }
        Some(false) => new.resolution = None,
        _ => {}
    }
    new
}

/// `annotation.updated` for a new body, then `annotation.resolved` or `annotation.reopened`
/// for a new state.
fn events(ctx: &RequestContext, file: &Node, old: &Annotation, new: &Annotation) -> Vec<NewEvent> {
    let mut out = Vec::new();
    if old.body != new.body {
        out.push(event(ctx, EventKind::AnnotationUpdated, file, new));
    }
    match (old.resolution.is_some(), new.resolution.is_some()) {
        (false, true) => out.push(event(ctx, EventKind::AnnotationResolved, file, new)),
        (true, false) => out.push(event(ctx, EventKind::AnnotationReopened, file, new)),
        _ => {}
    }
    out
}
