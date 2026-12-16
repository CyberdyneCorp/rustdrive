//! Version history: list, get, label, keep-forever, restore, delete (task 8.1).
//!
//! - Reading needs read access; labelling and restoring need write access; deleting needs
//!   manage access. A caller who cannot read the file gets 404, one who can read it but lacks
//!   the needed access gets 403 (decision A15).
//! - Restore copies the old version into a new current version over the same blob (reference
//!   count +1) and records `version.created`.
//! - Delete removes a non-current version (409 for the current one) and releases its blob
//!   (reference count -1). A blob at zero is left for blob GC ([`crate::content::gc`]),
//!   which reclaims it after the grace period.
//! - Changes are refused while the file is in the trash (409).
//! - [`VersionPrune`] deletes the versions a retention policy no longer keeps.

mod delete;
mod prune;
mod read;
mod restore;
mod update;

#[cfg(test)]
mod prune_tests;
#[cfg(test)]
mod tests;

pub use delete::delete_version;
pub use prune::VersionPrune;
pub use read::{get_version, list_versions};
pub use restore::restore_version;
pub use update::{MAX_LABEL_LEN, UpdateVersion, update_version};

use rustdrive_domain::{DomainError, Node, NodeId, NodeKind, TenantId, Version, VersionId};

use crate::error::AppError;
use crate::uow::Tx;

/// One version of one file, as addressed by `/v1/files/{fileId}/versions/{versionId}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionRef {
    pub file: NodeId,
    pub version: VersionId,
}

/// A version and whether it is its file's current version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionView {
    pub version: Version,
    pub current: bool,
}

impl VersionView {
    fn of(file: &Node, version: Version) -> Self {
        Self {
            current: file.current_version == Some(version.id),
            version,
        }
    }
}

/// The file `id`; `not_found` for any other kind of node. With `lock`, the row stays locked
/// until the transaction ends, so the current version and the version numbers cannot change
/// underneath the caller.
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
    node.filter(|n| n.kind == NodeKind::File)
        .ok_or_else(AppError::not_found)
}

/// Version `id` of `file`; `not_found` if it belongs to another file.
async fn load_version(tx: &mut dyn Tx, file: &Node, id: VersionId) -> Result<Version, AppError> {
    tx.version_history()
        .get(file.tenant, id)
        .await?
        .filter(|v| v.node == file.id)
        .ok_or_else(AppError::not_found)
}

/// Versions of a trashed file are read-only until the file is restored.
fn ensure_live(file: &Node) -> Result<(), AppError> {
    if file.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    Ok(())
}
