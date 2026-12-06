//! Anchors of signed audit checkpoints (`audit_anchors`, phase 6 C13). Reached through
//! [`crate::uow::Tx::audit_anchors`]; the Postgres adapter is W2-ANCHOR's.
//!
//! These rows record what Rustdrive submitted; verification never relies on them (C14). The
//! audit tables stay append-only and the audit writer does not change: the API role reads
//! `audit_checkpoints` (it has `SELECT`) through [`AuditAnchorRepo::newest_checkpoint`].

use async_trait::async_trait;
use rustdrive_domain::{AuditAnchor, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait AuditAnchorRepo: Send {
    /// Inserts an anchor; returns `false` when the checkpoint already has one.
    async fn insert(&mut self, anchor: &AuditAnchor) -> Result<bool, AppError>;

    /// The anchor of checkpoint `seq`, locked until the transaction ends.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        seq: i64,
    ) -> Result<Option<AuditAnchor>, AppError>;

    /// The tenant's newest anchor, whatever its state.
    async fn newest(&mut self, tenant: TenantId) -> Result<Option<AuditAnchor>, AppError>;

    /// Replaces the mutable fields (state, IDs, cost, timestamps). Returns whether the row
    /// exists.
    async fn update(&mut self, anchor: &AuditAnchor) -> Result<bool, AppError>;

    /// The tenant's anchors, newest first (`GET /v1/admin/audit/anchoring`).
    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<AuditAnchor>, AppError>;

    /// The sequence number of the tenant's newest signed checkpoint, if any.
    async fn newest_checkpoint(&mut self, tenant: TenantId) -> Result<Option<i64>, AppError>;
}
