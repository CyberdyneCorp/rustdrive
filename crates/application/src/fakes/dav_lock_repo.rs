use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{DavLock, LockDepth, LockToken, NodeId, TenantId, Timestamp};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::DavLockRepo;

#[derive(Debug, Clone, Default)]
pub struct DavLockTable {
    pub locks: BTreeMap<(TenantId, LockToken), DavLock>,
}

impl FakeTx {
    /// `node` and its ancestors, the node first.
    fn self_and_ancestors(&mut self, tenant: TenantId, node: NodeId) -> Vec<NodeId> {
        let tree = &self.state().tree;
        let mut chain = vec![node];
        let mut cursor = tree.find(tenant, node).and_then(|n| n.parent);
        while let Some(parent) = cursor {
            chain.push(parent);
            cursor = tree.find(tenant, parent).and_then(|n| n.parent);
        }
        chain
    }
}

#[async_trait]
impl DavLockRepo for FakeTx {
    async fn insert(&mut self, lock: &DavLock) -> Result<(), AppError> {
        let table = &mut self.state().dav_locks.locks;
        let key = (lock.tenant, lock.token.clone());
        if table.contains_key(&key) {
            return Err(AppError::conflict("the lock token exists"));
        }
        table.insert(key, lock.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        token: &LockToken,
    ) -> Result<Option<DavLock>, AppError> {
        let table = &self.state().dav_locks.locks;
        Ok(table.get(&(tenant, token.clone())).cloned())
    }

    async fn covering(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<DavLock>, AppError> {
        let chain = self.self_and_ancestors(tenant, node);
        let covers = |l: &DavLock| {
            l.tenant == tenant
                && !l.is_expired(at)
                && (l.node == node || (l.depth == LockDepth::Infinity && chain.contains(&l.node)))
        };
        let table = &self.state().dav_locks.locks;
        Ok(table.values().filter(|l| covers(l)).cloned().collect())
    }

    async fn inside(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<DavLock>, AppError> {
        let candidates: Vec<DavLock> = self
            .state()
            .dav_locks
            .locks
            .values()
            .filter(|l| l.tenant == tenant && l.node != node && !l.is_expired(at))
            .cloned()
            .collect();
        Ok(candidates
            .into_iter()
            .filter(|l| self.self_and_ancestors(tenant, l.node).contains(&node))
            .collect())
    }

    async fn refresh(
        &mut self,
        tenant: TenantId,
        token: &LockToken,
        expires_at: Timestamp,
    ) -> Result<bool, AppError> {
        let table = &mut self.state().dav_locks.locks;
        let Some(lock) = table.get_mut(&(tenant, token.clone())) else {
            return Ok(false);
        };
        lock.expires_at = expires_at;
        Ok(true)
    }

    async fn delete(&mut self, tenant: TenantId, token: &LockToken) -> Result<bool, AppError> {
        let table = &mut self.state().dav_locks.locks;
        Ok(table.remove(&(tenant, token.clone())).is_some())
    }

    async fn delete_expired(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let table = &mut self.state().dav_locks.locks;
        let expired: Vec<_> = table
            .iter()
            .filter(|(_, l)| l.expires_at < before)
            .map(|(k, _)| k.clone())
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect();
        for key in &expired {
            table.remove(key);
        }
        Ok(expired.len() as u64)
    }
}
