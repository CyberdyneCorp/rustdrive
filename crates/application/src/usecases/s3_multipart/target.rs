//! Object keys as write targets: the file a key names, or where to create it.

use rustdrive_domain::{Access, DomainError, Node, NodeKind, NodeName, UploadTarget};

use crate::credentials::Principal;
use crate::error::AppError;
use crate::usecases::Services;
use crate::usecases::object_paths::{self, Resolved};
use crate::usecases::tree::{EnsurePath, ensure_path};

/// The longest key S3 accepts, in bytes.
pub(super) const MAX_KEY_BYTES: usize = 1024;

/// Fails unless `key` can name a file: not empty, at most 1024 bytes, not a folder marker.
/// Its segments are checked when it is resolved.
pub(super) fn check_file_key(key: &str) -> Result<(), AppError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(AppError::invalid("an object key has 1 to 1024 bytes"));
    }
    if key.ends_with('/') {
        return Err(AppError::invalid("a key ending in / names a folder"));
    }
    Ok(())
}

fn names_a_folder() -> AppError {
    DomainError::NameConflict.into()
}

/// Resolves the file `key` names below `root` and checks the principal may write it: the
/// existing file, or the deepest existing folder on the key's path. A key naming a folder is
/// 409 `name_conflict`; denials are 404 or 403 and recorded as `operation`.
pub(super) async fn authorize_key(
    s: &Services,
    principal: &Principal,
    root: &Node,
    key: &str,
    operation: &'static str,
) -> Result<Resolved, AppError> {
    check_file_key(key)?;
    let resolved = object_paths::resolve_path(s, root, key).await?;
    let node = match &resolved {
        Resolved::Found(node) if node.kind == NodeKind::File => node,
        Resolved::Found(_) => return Err(names_a_folder()),
        Resolved::Missing { parent, .. } => parent,
    };
    object_paths::authorize(s, principal, node, Access::Write, operation).await?;
    Ok(resolved)
}

/// Where a write of `key` below `root` goes: a new version of the file it names, or a new
/// file, whose missing folders are created now (one `file.created` each). Checked like
/// [`authorize_key`].
pub async fn write_target(
    s: &Services,
    principal: &Principal,
    root: &Node,
    key: &str,
    operation: &'static str,
) -> Result<UploadTarget, AppError> {
    match authorize_key(s, principal, root, key, operation).await? {
        Resolved::Found(file) => Ok(UploadTarget::NewVersion { file: file.id }),
        Resolved::Missing {
            parent,
            mut missing,
        } => {
            let name = missing
                .pop()
                .ok_or_else(|| AppError::internal("a missing path names nothing"))?;
            let folder = create_folders(s, principal, parent, missing, true).await?;
            Ok(UploadTarget::NewFile {
                parent: folder.id,
                name,
            })
        }
    }
}

/// The folder an S3 folder marker (`a/b/`, sent with an empty body) names below `root`,
/// created with its missing parents. An existing folder is returned as it is, once the
/// principal may write it; a file of that name is 409 `name_conflict`.
pub async fn ensure_folder(
    s: &Services,
    principal: &Principal,
    root: &Node,
    key: &str,
    operation: &'static str,
) -> Result<Node, AppError> {
    if key.len() > MAX_KEY_BYTES || !key.ends_with('/') {
        return Err(AppError::invalid(
            "a folder key ends in / and has at most 1024 bytes",
        ));
    }
    let (start, missing) = match object_paths::resolve_path(s, root, key).await? {
        Resolved::Found(node) if node.kind == NodeKind::Folder => (node, Vec::new()),
        Resolved::Found(_) => return Err(names_a_folder()),
        Resolved::Missing { parent, missing } => (parent, missing),
    };
    object_paths::authorize(s, principal, &start, Access::Write, operation).await?;
    create_folders(s, principal, start, missing, false).await
}

async fn create_folders(
    s: &Services,
    principal: &Principal,
    start: Node,
    missing: Vec<NodeName>,
    for_file: bool,
) -> Result<Node, AppError> {
    if missing.is_empty() {
        return Ok(start);
    }
    let cmd = EnsurePath {
        start: start.id,
        folders: missing.iter().map(|n| n.as_str().to_owned()).collect(),
        for_file,
    };
    ensure_path(s, &principal.ctx, cmd).await
}
