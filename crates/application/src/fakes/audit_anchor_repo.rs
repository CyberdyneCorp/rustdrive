use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{AuditAnchor, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::AuditAnchorRepo;
use crate::ports::page::{Page, PageRequest};

/// Anchors by checkpoint, and the newest signed checkpoint per tenant (what Postgres reads
/// from `audit_checkpoints`; tests set it).
#[derive(Debug, Clone, Default)]
pub struct AuditAnchorTable {
    pub anchors: BTreeMap<(TenantId, i64), AuditAnchor>,
    pub newest_checkpoints: BTreeMap<TenantId, i64>,
}

#[async_trait]
impl AuditAnchorRepo for FakeTx {
    async fn insert(&mut self, anchor: &AuditAnchor) -> Result<bool, AppError> {
        let table = &mut self.state().audit_anchors.anchors;
        let key = (anchor.tenant, anchor.checkpoint_seq);
        if table.contains_key(&key) {
            return Ok(false);
        }
        table.insert(key, anchor.clone());
        Ok(true)
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        seq: i64,
    ) -> Result<Option<AuditAnchor>, AppError> {
        let table = &self.state().audit_anchors.anchors;
        Ok(table.get(&(tenant, seq)).cloned())
    }

    async fn newest(&mut self, tenant: TenantId) -> Result<Option<AuditAnchor>, AppError> {
        let table = &self.state().audit_anchors.anchors;
        Ok(table
            .range((tenant, i64::MIN)..=(tenant, i64::MAX))
            .next_back()
            .map(|(_, a)| a.clone()))
    }

    async fn update(&mut self, anchor: &AuditAnchor) -> Result<bool, AppError> {
        let table = &mut self.state().audit_anchors.anchors;
        match table.get_mut(&(anchor.tenant, anchor.checkpoint_seq)) {
            Some(row) => {
                *row = anchor.clone();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<AuditAnchor>, AppError> {
        let table = &self.state().audit_anchors.anchors;
        let anchors: Vec<AuditAnchor> = table
            .range((tenant, i64::MIN)..=(tenant, i64::MAX))
            .rev()
            .map(|(_, a)| a.clone())
            .collect();
        Ok(paginate(anchors, page))
    }

    async fn newest_checkpoint(&mut self, tenant: TenantId) -> Result<Option<i64>, AppError> {
        let table = &self.state().audit_anchors.newest_checkpoints;
        Ok(table.get(&tenant).copied())
    }
}
