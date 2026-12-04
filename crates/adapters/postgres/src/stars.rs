//! `StarRepo` (stub; owned by W3-TREE).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::StarRepo;
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_domain::{NodeId, SubjectId, TenantId};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl StarRepo for PgTx {
    async fn set(
        &mut self,
        _tenant: TenantId,
        _subject: &SubjectId,
        _node: NodeId,
        _starred: bool,
    ) -> Result<bool, AppError> {
        Err(pending("StarRepo::set"))
    }

    async fn starred_among(
        &mut self,
        _tenant: TenantId,
        _subject: &SubjectId,
        _nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        Err(pending("StarRepo::starred_among"))
    }

    async fn list(
        &mut self,
        _tenant: TenantId,
        _subject: &SubjectId,
        _page: &PageRequest,
    ) -> Result<Page<NodeId>, AppError> {
        Err(pending("StarRepo::list"))
    }
}
