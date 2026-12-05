//! Listing a file's threads and reading one comment (`read` on the file).

use rustdrive_domain::{Access, Comment, CommentId, NodeId, Scope};

use super::load_file;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::Thread;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// One page of `node`'s threads, newest root first, each with its replies oldest first; only
/// resolved (`Some(true)`) or open (`Some(false)`) threads when `resolved` is set. A deleted
/// root kept for its replies is listed without a body.
pub async fn list_comments(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    resolved: Option<bool>,
    page: &PageRequest,
) -> Result<Page<Thread>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, node, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    load_file(tx.as_mut(), ctx.tenant, node).await?;
    let threads = tx
        .comments()
        .list_threads(ctx.tenant, node, resolved, page)
        .await?;
    tx.rollback().await?;
    Ok(threads)
}

/// One comment of `node`; 404 if `id` is no comment of that file.
pub async fn get_comment(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    id: CommentId,
) -> Result<Comment, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, node, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    load_file(tx.as_mut(), ctx.tenant, node).await?;
    let comment = tx.comments().get(ctx.tenant, node, id).await?;
    tx.rollback().await?;
    comment.ok_or_else(AppError::not_found)
}
