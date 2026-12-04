//! Per-user stars (`node_stars`). Reached through [`crate::uow::Tx::stars`].

use async_trait::async_trait;
use rustdrive_domain::{NodeId, SubjectId, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait StarRepo: Send {
    /// Stars or unstars; returns whether anything changed.
    async fn set(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        node: NodeId,
        starred: bool,
    ) -> Result<bool, AppError>;

    /// The subset of `nodes` that `subject` starred.
    async fn starred_among(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError>;

    /// Everything `subject` starred, most recent first.
    async fn list(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        page: &PageRequest,
    ) -> Result<Page<NodeId>, AppError>;
}
