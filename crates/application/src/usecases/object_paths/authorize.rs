//! The credential scope, then the user's access (decision C2 of D-4a.6).

use rustdrive_domain::{Access, Node, NodeId, TenantId};

use crate::credentials::Principal;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// The ancestry of `node`: drive root first, the node itself last.
pub(super) async fn ancestry(
    tx: &mut dyn Tx,
    tenant: TenantId,
    node: NodeId,
) -> Result<Vec<NodeId>, AppError> {
    let mut chain = tx.tree().ancestors(tenant, node).await?;
    chain.push(node);
    Ok(chain)
}

/// Whether the principal's credential reaches `node` (always without a folder root).
pub async fn reaches(s: &Services, principal: &Principal, node: NodeId) -> Result<bool, AppError> {
    if principal.scope.root.is_none() {
        return Ok(true);
    }
    let mut tx = s.uow.begin().await?;
    let chain = ancestry(tx.as_mut(), principal.ctx.tenant, node).await?;
    drop(tx);
    Ok(principal.scope.reaches(&chain))
}

/// Fails unless the principal may do what needs `needed` on `node`; returns the user's access.
///
/// In order: outside the credential's folder is 404 (the node is not in its namespace); a
/// read-only credential asking for more than `comment` is 403 when the user can read the node;
/// then the user's own access decides (`access::authorize_node_for`, 404 or 403). Each denial
/// writes `authz.denied` naming `operation` (such as `s3.put_object`).
pub async fn authorize(
    s: &Services,
    principal: &Principal,
    node: &Node,
    needed: Access,
    operation: &'static str,
) -> Result<Access, AppError> {
    let ctx = &principal.ctx;
    if !reaches(s, principal, node.id).await? {
        return Err(access::deny_node_for(s, ctx, node.id, false, needed, operation).await);
    }
    if needed.allows(Access::Write) && !principal.scope.allows_write() {
        access::authorize_node_for(s, ctx, node.id, Access::Read, Some(operation)).await?;
        return Err(access::deny_node_operation(
            s,
            ctx,
            node.id,
            needed,
            operation,
            "this credential is read-only",
        )
        .await);
    }
    access::authorize_node_for(s, ctx, node.id, needed, Some(operation)).await
}
