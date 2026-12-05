//! `DeleteObject`: a key to the trash.

use rustdrive_domain::{Access, Node, NodeKind};

use crate::credentials::Principal;
use crate::error::{AppError, ErrorCode};
use crate::ports::page::PageRequest;
use crate::ports::tree_repo::ChildQuery;
use crate::usecases::object_paths::{self, Resolved};
use crate::usecases::{Services, tree};

/// What deleting a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deleted {
    /// The file, or the empty folder of a folder marker, is in the trash (restorable through
    /// the REST API).
    Trashed,
    /// Nothing to delete: no such key, or a folder marker of a folder that still holds
    /// something (S3 folders are implicit, so the marker going changes nothing).
    Nothing,
}

/// Puts the file `key` names below `root` in the trash, or the folder a folder marker (`a/b/`)
/// names when it is empty. A missing key is no error (S3 deletes are idempotent), and a key the
/// caller cannot read, or that the credential's folder root does not reach, looks the same:
/// `Nothing` (the denial is still recorded as `operation`). A node the caller reads but may
/// not change is 403.
pub async fn delete_key(
    s: &Services,
    principal: &Principal,
    root: &Node,
    key: &str,
    operation: &'static str,
) -> Result<Deleted, AppError> {
    let node = match resolve(s, root, key).await? {
        Some(node) if node.id != root.id && wanted(s, &node, key).await? => node,
        _ => return Ok(Deleted::Nothing),
    };
    match object_paths::authorize(s, principal, &node, Access::Write, operation).await {
        Ok(_) => {}
        // Unreadable or out of reach: indistinguishable from a missing key.
        Err(err) if err.code() == ErrorCode::NotFound => return Ok(Deleted::Nothing),
        Err(err) => return Err(err),
    }
    tree::trash_node(s, &principal.ctx, node.id).await?;
    Ok(Deleted::Trashed)
}

/// The live node at `key`, if any; a path through a file or a malformed key finds nothing.
async fn resolve(s: &Services, root: &Node, key: &str) -> Result<Option<Node>, AppError> {
    match object_paths::resolve_path(s, root, key).await {
        Ok(Resolved::Found(node)) => Ok(Some(node)),
        Ok(Resolved::Missing { .. }) => Ok(None),
        Err(err) if matches!(err.code(), ErrorCode::NotFound | ErrorCode::InvalidRequest) => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Whether `node` is what `key` deletes: a file for a plain key, an empty folder for a folder
/// marker.
async fn wanted(s: &Services, node: &Node, key: &str) -> Result<bool, AppError> {
    match (node.kind, key.ends_with('/')) {
        (NodeKind::File, false) => Ok(true),
        (NodeKind::Folder, true) => is_empty(s, node).await,
        _ => Ok(false),
    }
}

async fn is_empty(s: &Services, folder: &Node) -> Result<bool, AppError> {
    let mut tx = s.uow.begin().await?;
    let page = PageRequest::first(1);
    let children = tx
        .tree()
        .list_children(folder.tenant, folder.id, &ChildQuery::default(), &page)
        .await?;
    Ok(children.items.is_empty())
}
