//! Read one namespace's document, or every document of a node.

use rustdrive_domain::{Access, MetadataEntry, NodeId, Scope};

use super::{load_node, parse_namespace};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// The node's document of `namespace`. `invalid_request` for a malformed namespace;
/// `not_found` when the caller cannot read the node, for `system.labels` (never stored), and
/// when the node has no such document.
pub async fn get_metadata(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    namespace: &str,
) -> Result<MetadataEntry, AppError> {
    ctx.require_scope(Scope::Read)?;
    let namespace = parse_namespace(namespace)?;
    access::authorize_node(s, ctx, node, Access::Read).await?;
    if namespace.is_virtual() {
        return Err(AppError::not_found());
    }
    let mut tx = s.uow.begin().await?;
    load_node(tx.as_mut(), ctx.tenant, node).await?;
    tx.metadata()
        .get(ctx.tenant, node, &namespace)
        .await?
        .ok_or_else(AppError::not_found)
}

/// Every stored document of the node, by namespace (`system.labels` is never among them).
/// `not_found` when the caller cannot read the node.
pub async fn list_metadata(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
) -> Result<Vec<MetadataEntry>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, node, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    load_node(tx.as_mut(), ctx.tenant, node).await?;
    tx.metadata().list(ctx.tenant, node).await
}
