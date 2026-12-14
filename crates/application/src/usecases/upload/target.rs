//! Where an upload lands: a new file in a folder, or a new version of an existing file.

use rustdrive_domain::{
    Access, DepthLimit, DomainError, Node, NodeId, NodeKind, NodeName, TenantId, UploadTarget,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::TreeRepo;
use crate::usecases::{Services, access};

/// The target named by a request: `parent` and `name` for a new file, or `file` for a new
/// version of it, never both.
pub fn target_from(
    parent: Option<NodeId>,
    name: Option<String>,
    file: Option<NodeId>,
) -> Result<UploadTarget, AppError> {
    match (parent, name, file) {
        (Some(parent), Some(name), None) => Ok(UploadTarget::NewFile {
            parent,
            name: NodeName::parse(name)?,
        }),
        (None, None, Some(file)) => Ok(UploadTarget::NewVersion { file }),
        _ => Err(AppError::invalid(
            "send parentId and name for a new file, or fileId for a new version",
        )),
    }
}

/// Fails unless the caller can write the target's folder or file (404 if they cannot read
/// it, 403 if they can only read it). Call it before beginning a transaction.
pub(super) async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    target: &UploadTarget,
) -> Result<(), AppError> {
    let node = match target {
        UploadTarget::NewFile { parent, .. } => *parent,
        UploadTarget::NewVersion { file } => *file,
    };
    access::authorize_node(s, ctx, node, Access::Write).await?;
    Ok(())
}

/// The target's nodes, read and locked inside the commit transaction.
#[derive(Debug, Clone)]
pub(super) enum Placement {
    NewFile { parent: Node, name: NodeName },
    NewVersion { file: Node },
}

/// Locks the target's folder or file and checks it can take the upload: a live folder below
/// the depth limit without a live child of that name, or a live file. Every check the commit
/// makes on the tree is here, so a commit that would fail on one stores nothing first.
pub(super) async fn locate(
    tree: &mut dyn TreeRepo,
    tenant: TenantId,
    target: &UploadTarget,
    limit: DepthLimit,
) -> Result<Placement, AppError> {
    match target {
        UploadTarget::NewFile { parent, name } => {
            let parent = locked(tree, tenant, *parent).await?;
            parent.ensure_live_folder()?;
            limit.place(parent.depth, 0)?;
            if tree.find_child(tenant, parent.id, name).await?.is_some() {
                return Err(DomainError::NameConflict.into());
            }
            Ok(Placement::NewFile {
                parent,
                name: name.clone(),
            })
        }
        UploadTarget::NewVersion { file } => {
            let file = locked(tree, tenant, *file).await?;
            if file.kind != NodeKind::File {
                return Err(AppError::invalid("only files have versions"));
            }
            if file.is_trashed() {
                return Err(DomainError::TrashState.into());
            }
            Ok(Placement::NewVersion { file })
        }
    }
}

async fn locked(tree: &mut dyn TreeRepo, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    tree.get_for_update(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// Whether the content lands anywhere below a confidential folder.
pub(super) async fn in_confidential_folder(
    tree: &mut dyn TreeRepo,
    tenant: TenantId,
    placement: &Placement,
) -> Result<bool, AppError> {
    let start = match placement {
        Placement::NewFile { parent, .. } if parent.confidential => return Ok(true),
        Placement::NewFile { parent, .. } => parent.id,
        Placement::NewVersion { file } => file.id,
    };
    below_confidential_folder(tree, tenant, start).await
}

/// Whether an ancestor of `node` is a confidential folder: a new version of `node` would be
/// stored with a random key and without dedup.
pub(crate) async fn below_confidential_folder(
    tree: &mut dyn TreeRepo,
    tenant: TenantId,
    node: NodeId,
) -> Result<bool, AppError> {
    for id in tree.ancestors(tenant, node).await? {
        if tree.get(tenant, id).await?.is_some_and(|n| n.confidential) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use uuid::Uuid;

    fn id(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn a_target_is_a_new_file_or_a_new_version_never_both() {
        assert!(matches!(
            target_from(Some(id(1)), Some("a.txt".into()), None),
            Ok(UploadTarget::NewFile { .. })
        ));
        assert_eq!(
            target_from(None, None, Some(id(2))).unwrap(),
            UploadTarget::NewVersion { file: id(2) }
        );
        for (parent, name, file) in [
            (Some(id(1)), None, None),
            (None, Some("a".to_owned()), None),
            (Some(id(1)), Some("a".to_owned()), Some(id(2))),
            (None, None, None),
        ] {
            let err = target_from(parent, name, file).unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest);
        }
        let err = target_from(Some(id(1)), Some("a/b".into()), None).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }
}
