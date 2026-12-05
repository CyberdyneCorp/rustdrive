//! Deleting a comment: the author (with `comment`) or a manager.

use rustdrive_domain::{Access, Comment, CommentId, EventKind, NodeId, Scope, Timestamp};

use super::{event, load_live_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// Deletes comment `id` of `node` and writes the audited `comment.deleted` (with the mentions
/// the comment had).
///
/// A root that has replies stays for them as a tombstone: no body, no mentions, `deleted_at`
/// set. Deleting the last reply of a tombstone removes the tombstone too. A comment already
/// deleted is `not_found`; a trashed file is `conflict`. The author needs `comment` on the
/// file, anyone else `manage` (403 with `read`, 404 without).
pub async fn delete_comment(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    id: CommentId,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    let level = access::authorize_node(s, ctx, node, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let stored = tx.comments().get(ctx.tenant, node, id).await?;
    tx.rollback().await?;
    let stored = stored.ok_or_else(AppError::not_found)?;
    let needed = if stored.author == ctx.subject {
        Access::Comment
    } else {
        Access::Manage
    };
    if !level.allows(needed) {
        return Err(access::deny_node(s, ctx, node, true, needed).await);
    }

    let mut tx = s.uow.begin().await?;
    let file = load_live_file(tx.as_mut(), ctx.tenant, node).await?;
    let comment = tx
        .comments()
        .get_for_update(ctx.tenant, node, id)
        .await?
        .filter(|c| c.deleted_at.is_none())
        .ok_or_else(AppError::not_found)?;
    if comment.is_root() {
        remove_root(tx.as_mut(), &comment, s.clock.now()).await?;
    } else {
        remove_reply(tx.as_mut(), &comment).await?;
    }
    tx.events()
        .append(&event(ctx, EventKind::CommentDeleted, &file, &comment))
        .await?;
    tx.commit().await
}

/// Removes a locked root, or keeps it as a tombstone when it has replies. Counting the
/// replies locks the root, so a reply racing this either is counted or fails.
async fn remove_root(tx: &mut dyn Tx, root: &Comment, at: Timestamp) -> Result<(), AppError> {
    let comments = tx.comments();
    if comments
        .reply_count(root.tenant, root.node, root.id)
        .await?
        == 0
    {
        comments.delete(root.tenant, root.node, root.id).await?;
        return Ok(());
    }
    let tombstone = Comment {
        body: None,
        mentions: Vec::new(),
        deleted_at: Some(at),
        ..root.clone()
    };
    comments.update(&tombstone).await?;
    Ok(())
}

/// Removes a locked reply, and its root when that is a tombstone left without replies. The
/// root is locked before the reply goes, as deleting the root does.
async fn remove_reply(tx: &mut dyn Tx, reply: &Comment) -> Result<(), AppError> {
    let comments = tx.comments();
    let root = comments
        .get_for_update(reply.tenant, reply.node, reply.thread)
        .await?;
    comments.delete(reply.tenant, reply.node, reply.id).await?;
    let Some(root) = root.filter(|r| r.deleted_at.is_some()) else {
        return Ok(());
    };
    if comments
        .reply_count(root.tenant, root.node, root.id)
        .await?
        == 0
    {
        comments.delete(root.tenant, root.node, root.id).await?;
    }
    Ok(())
}
