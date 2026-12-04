//! Direct grants on nodes (`permissions`). Reached through [`crate::uow::Tx::permissions`].
//!
//! The rows mirror the grant relationships Rustdrive writes to the `ReBAC` graph, so grants
//! can be listed (direct and inherited, with their source) and the last-owner rule checked
//! without asking the graph. Inherited grants are the direct grants of the node's ancestors.

use async_trait::async_trait;
use rustdrive_domain::{Grant, NodeId, PermissionId, ShareRole, Subject, TenantId};

use crate::error::AppError;

#[async_trait]
pub trait PermissionRepo: Send {
    /// Adds a grant. A subject holds at most one direct grant per node: a second one is
    /// `conflict`; change the role instead.
    async fn insert(&mut self, grant: &Grant) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: PermissionId) -> Result<Option<Grant>, AppError>;

    /// The subject's direct grant on `node`, if any.
    async fn find(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        subject: &Subject,
    ) -> Result<Option<Grant>, AppError>;

    /// Direct grants on each of `nodes` (a node and its ancestors, for inherited grants),
    /// ordered by node in input order, then by grant time.
    async fn list_for_nodes(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<Vec<Grant>, AppError>;

    /// Every direct grant to `subject` (a group's grants end with the group).
    async fn for_subject(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
    ) -> Result<Vec<Grant>, AppError>;

    /// Changes a grant's role; returns whether it existed.
    async fn set_role(
        &mut self,
        tenant: TenantId,
        id: PermissionId,
        role: ShareRole,
    ) -> Result<bool, AppError>;

    /// Removes a grant; returns whether it existed.
    async fn delete(&mut self, tenant: TenantId, id: PermissionId) -> Result<bool, AppError>;

    /// Owner grants on `node`, locked until the transaction ends so that two concurrent
    /// changes cannot both remove "the other" owner (last-owner rule).
    async fn owners_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<Grant>, AppError>;
}
