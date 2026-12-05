//! Starting a thread and replying to one.

use rustdrive_domain::{
    Access, Anchor, Comment, CommentBody, CommentId, DomainError, EventKind, NodeId, Scope,
    thread_of,
};
use serde_json::Value;

use super::mentions::checked_mentions;
use super::{event, load_live_file};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// A new comment on `node`.
#[derive(Debug, Clone)]
pub struct NewComment {
    pub node: NodeId,
    /// Markdown, 1 to 10,000 characters, at most 20 distinct `@user` mentions.
    pub body: String,
    /// The anchor's JSON form ([`Anchor::parse`]).
    pub anchor: Option<Value>,
    /// Reply to this comment's thread; a reply to a reply joins the root's thread.
    pub parent: Option<CommentId>,
}

/// Creates a comment and writes `comment.created`.
///
/// Needs `comment` on the file (404 without `read`, 403 with it). Fails with
/// `invalid_request` for a bad body, more than 20 mentions, a folder or shortcut, or a
/// `parent` that is no comment of the file; `invalid_anchor` for a bad anchor;
/// `invalid_mention` for a mention of a non-member or a user who cannot read the file;
/// `conflict` for a trashed file or a thread deleted meanwhile. Nothing is written on failure.
pub async fn create_comment(
    s: &Services,
    ctx: &RequestContext,
    cmd: NewComment,
) -> Result<Comment, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, cmd.node, Access::Comment).await?;
    let body = CommentBody::parse(cmd.body)?;
    let anchor = cmd
        .anchor
        .as_ref()
        .map(Anchor::parse)
        .transpose()
        .map_err(DomainError::from)?;
    let mentions = checked_mentions(s, ctx, cmd.node, &body).await?;

    let mut tx = s.uow.begin().await?;
    let node = load_live_file(tx.as_mut(), ctx.tenant, cmd.node).await?;
    let id = CommentId::from_uuid(s.ids.next());
    let thread = match cmd.parent {
        Some(parent) => tx
            .comments()
            .get(ctx.tenant, node.id, parent)
            .await?
            .map(|p| thread_of(&p))
            .ok_or_else(|| AppError::invalid("parentId names no comment of this file"))?,
        None => id,
    };
    let comment = Comment {
        id,
        tenant: ctx.tenant,
        node: node.id,
        thread,
        parent: (thread != id).then_some(thread),
        author: ctx.subject.clone(),
        body: Some(body),
        anchor,
        mentions,
        created_at: s.clock.now(),
        edited_at: None,
        deleted_at: None,
        resolution: None,
    };
    tx.comments().insert(&comment).await?;
    tx.events()
        .append(&event(ctx, EventKind::CommentCreated, &node, &comment))
        .await?;
    tx.commit().await?;
    Ok(comment)
}
