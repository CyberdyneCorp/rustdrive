//! Editing a comment's body (its author) and resolving or reopening a thread (any commenter).

use rustdrive_domain::{
    Access, Comment, CommentBody, CommentId, EventKind, NodeId, Resolution, Scope, SubjectId,
    Timestamp,
};

use super::mentions::checked_mentions;
use super::{event, load_live_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// What `PATCH` changes; absent members stay as they are, and at least one must be set.
#[derive(Debug, Clone, Default)]
pub struct CommentChange {
    /// A new body (the author only), with its mentions checked like a new comment's.
    pub body: Option<String>,
    /// Resolve (`true`) or reopen (`false`) the thread; only on its root.
    pub resolved: Option<bool>,
}

/// Applies `change` to comment `id` of `node` and writes `comment.updated` for a new body and
/// `comment.resolved` or `comment.reopened` for a changed resolution (nothing for a resolution
/// already as asked).
///
/// Needs `comment` on the file (404 without `read`, 403 with it). Fails with `forbidden` when
/// someone else's body is edited; `conflict` for a deleted comment's body or a trashed file;
/// `invalid_request` for an empty change, a bad body or a resolution on a reply;
/// `invalid_mention` like [`super::create_comment`]; `not_found` for an unknown comment.
pub async fn update_comment(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    id: CommentId,
    change: CommentChange,
) -> Result<Comment, AppError> {
    ctx.require_scope(Scope::Write)?;
    if change.body.is_none() && change.resolved.is_none() {
        return Err(AppError::invalid("set body or resolved"));
    }
    access::authorize_node(s, ctx, node, Access::Comment).await?;
    let edit = match change.body {
        Some(body) => Some(checked_edit(s, ctx, node, id, CommentBody::parse(body)?).await?),
        None => None,
    };

    let mut tx = s.uow.begin().await?;
    let file = load_live_file(tx.as_mut(), ctx.tenant, node).await?;
    let mut comment = tx
        .comments()
        .get_for_update(ctx.tenant, node, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let now = s.clock.now();
    let mut kinds = Vec::new();
    if let Some((body, mentions)) = edit {
        ensure_editable(&ctx.subject, &comment)?;
        comment.body = Some(body);
        comment.mentions = mentions;
        comment.edited_at = Some(now);
        kinds.push(EventKind::CommentUpdated);
    }
    if let Some(resolved) = change.resolved {
        kinds.extend(resolve(&mut comment, resolved, &ctx.subject, now)?);
    }
    if !kinds.is_empty() {
        tx.comments().update(&comment).await?;
        for kind in kinds {
            tx.events()
                .append(&event(ctx, kind, &file, &comment))
                .await?;
        }
    }
    tx.commit().await?;
    Ok(comment)
}

/// The new body and its checked mentions. The author rule is checked first, on the stored
/// comment, so someone else's edit is 403 whatever it mentions; the write re-checks it under
/// the row lock.
async fn checked_edit(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    id: CommentId,
    body: CommentBody,
) -> Result<(CommentBody, Vec<SubjectId>), AppError> {
    let mut tx = s.uow.begin().await?;
    let stored = tx.comments().get(ctx.tenant, node, id).await?;
    tx.rollback().await?;
    ensure_editable(&ctx.subject, &stored.ok_or_else(AppError::not_found)?)?;
    let mentions = checked_mentions(s, ctx, node, &body).await?;
    Ok((body, mentions))
}

/// Only the author edits a comment, and a deleted one has no body to edit.
fn ensure_editable(caller: &SubjectId, comment: &Comment) -> Result<(), AppError> {
    if comment.author != *caller {
        return Err(AppError::forbidden("only the author edits a comment"));
    }
    if comment.deleted_at.is_some() {
        return Err(AppError::conflict("the comment was deleted"));
    }
    Ok(())
}

/// Resolves or reopens `comment`'s thread; the event kind when that changed anything.
fn resolve(
    comment: &mut Comment,
    resolved: bool,
    by: &SubjectId,
    at: Timestamp,
) -> Result<Option<EventKind>, AppError> {
    if !comment.is_root() {
        return Err(AppError::invalid(
            "a thread is resolved or reopened through its root comment",
        ));
    }
    Ok(match (resolved, comment.resolution.is_some()) {
        (true, false) => {
            comment.resolution = Some(Resolution { by: by.clone(), at });
            Some(EventKind::CommentResolved)
        }
        (false, true) => {
            comment.resolution = None;
            Some(EventKind::CommentReopened)
        }
        _ => None,
    })
}
