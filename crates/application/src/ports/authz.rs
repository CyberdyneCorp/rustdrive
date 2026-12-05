//! Authorization decisions on drives and nodes.
//!
//! Phase 1 adapter: `crates/adapters/postgres` (drive owner / organizer / member, from
//! `drives` and `drive_members`). Phase 2 swaps in the Pyloros `ReBAC` adapter without touching
//! use cases. Use cases ask this port and apply decision A15 through
//! [`crate::usecases::access`]; only membership changes also re-read the caller's role under
//! the drive's row lock (`usecases::drives`).

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{Access, DriveId, Node, NodeId};

use crate::context::RequestContext;
use crate::error::AppError;

#[async_trait]
pub trait AuthzPort: Send + Sync + fmt::Debug {
    /// The caller's access to `node` in the caller's tenant; `None` when the caller cannot read
    /// it or it does not exist (indistinguishable on purpose).
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError>;

    /// Access to many nodes at once (folder listings, search results), in input order.
    async fn nodes_access(
        &self,
        ctx: &RequestContext,
        nodes: &[NodeId],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            out.push(self.node_access(ctx, *node).await?);
        }
        Ok(out)
    }

    /// Whether the caller can read each of `nodes`, in input order (listing and change-feed
    /// filters). `nodes` were read from the [`crate::ports::TreeRepo`] in the caller's tenant,
    /// so quarantined nodes (decision B9) never reach this method; an implementation need not
    /// read them again. The `ReBAC` adapter asks one `read` item per node, up to 100 per bulk
    /// check (design D-2.5).
    async fn readable_nodes(
        &self,
        ctx: &RequestContext,
        nodes: &[Node],
    ) -> Result<Vec<bool>, AppError> {
        let ids: Vec<NodeId> = nodes.iter().map(|n| n.id).collect();
        let levels = self.nodes_access(ctx, &ids).await?;
        Ok(levels.into_iter().map(|level| level.is_some()).collect())
    }

    /// The caller's access to a whole drive.
    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError>;

    /// Every drive the caller can read, with the access level (drive listing, change feed).
    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError>;
}
