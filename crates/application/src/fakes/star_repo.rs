use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{NodeId, SubjectId, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::StarRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct StarTable {
    /// Value: insertion counter, for most-recent-first listing.
    pub stars: BTreeMap<(TenantId, SubjectId, NodeId), u64>,
    next: u64,
}

#[async_trait]
impl StarRepo for FakeTx {
    async fn set(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        node: NodeId,
        starred: bool,
    ) -> Result<bool, AppError> {
        let table = &mut self.state().stars;
        let key = (tenant, subject.clone(), node);
        if !starred {
            return Ok(table.stars.remove(&key).is_some());
        }
        if table.stars.contains_key(&key) {
            return Ok(false);
        }
        table.next += 1;
        table.stars.insert(key, table.next);
        Ok(true)
    }

    async fn starred_among(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        let stars = &self.state().stars.stars;
        Ok(nodes
            .iter()
            .filter(|n| stars.contains_key(&(tenant, subject.clone(), **n)))
            .copied()
            .collect())
    }

    async fn starred_by_anyone(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<bool, AppError> {
        let stars = &self.state().stars.stars;
        Ok(stars.keys().any(|(t, _, n)| *t == tenant && *n == node))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        page: &PageRequest,
    ) -> Result<Page<NodeId>, AppError> {
        let mut mine: Vec<(u64, NodeId)> = self
            .state()
            .stars
            .stars
            .iter()
            .filter(|((t, s, _), _)| *t == tenant && s == subject)
            .map(|((_, _, n), order)| (*order, *n))
            .collect();
        mine.sort_by(|a, b| b.cmp(a));
        Ok(paginate(mine.into_iter().map(|(_, n)| n).collect(), page))
    }
}
