//! Threaded comments on files and their mentions (comments spec, design D-3.5, decisions C6,
//! C7 and C16).
//!
//! - Readers list a file's threads and read one comment; starting a thread or replying needs
//!   `comment`. A reply to a reply joins the root's thread, so threads stay one level deep.
//! - The author edits their comment's body; any commenter resolves or reopens a thread through
//!   its root. The author deletes their comment (with `comment`), a manager any comment.
//! - Deleting a root that has replies keeps it as a tombstone (no body, `deleted_at` set) for
//!   them; the tombstone goes once its last reply is deleted. The root's row is locked while
//!   its replies are counted, so a reply racing the deletion either is counted or fails.
//! - Mentions (`@user`, at most 20) must name tenant members who can read the file: one check
//!   per user through [`crate::ports::AuthzPort::readers_among`], before anything is written.
//!   Any other mention is 422 `invalid_mention` naming the users, and no row is written.
//! - Every change writes a `comment.*` event naming the file, thread, comment and mentioned
//!   users, never the body. Comments attach to files only, and a trashed file's comments are
//!   read-only (409 `conflict`).

mod create;
mod delete;
mod mentions;
mod read;
mod update;

#[cfg(test)]
mod tests;

use rustdrive_domain::{
    Comment, DomainError, EventKind, NewEvent, Node, NodeId, SubjectId, TenantId,
    ensure_annotatable,
};

pub use create::{NewComment, create_comment};
pub use delete::delete_comment;
pub use read::{get_comment, list_comments};
pub use update::{CommentChange, update_comment};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;

/// The file `id` (404 if it does not exist or is quarantined, 400 for a folder or shortcut).
async fn load_file(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    let node = tx
        .tree()
        .get(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    ensure_annotatable(&node)?;
    Ok(node)
}

/// Like [`load_file`], refusing a trashed file: its comments are read-only (409).
async fn load_live_file(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    let node = load_file(tx, tenant, id).await?;
    if node.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    Ok(node)
}

/// The `comment.*` event of `kind` on `comment`: file, thread, comment and mentioned users,
/// never the body.
fn event(ctx: &RequestContext, kind: EventKind, node: &Node, comment: &Comment) -> NewEvent {
    let mentions: Vec<&str> = comment.mentions.iter().map(SubjectId::as_str).collect();
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .node(node)
        .field("thread_id", comment.thread.to_string())
        .field("comment_id", comment.id.to_string())
        .field("mentions", mentions)
}
