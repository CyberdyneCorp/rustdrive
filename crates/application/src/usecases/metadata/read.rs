//! Read one namespace's document, or every document of a node.
//!
//! Pure reads: after the access check (on the primary) they run in a read transaction at the
//! request's consistency, so they may read a replica (phase 7, decision S7).

use rustdrive_domain::{Access, MetadataEntry, NodeId, Scope};

use super::{load_node, parse_namespace};
use crate::consistency;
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
    let mut read = s.uow.begin_read(consistency::current()).await?;
    load_node(read.repos(), ctx.tenant, node).await?;
    read.repos()
        .metadata()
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
    let mut read = s.uow.begin_read(consistency::current()).await?;
    load_node(read.repos(), ctx.tenant, node).await?;
    read.repos().metadata().list(ctx.tenant, node).await
}
