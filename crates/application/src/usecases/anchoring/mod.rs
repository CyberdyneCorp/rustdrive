//! Audit checkpoint anchoring (phase 6, decisions C13 and C14).
//!
//! - [`settings`]: the tenant setting behind `drive.admin.audit` and the admin role
//!   (`GET`/`PUT /v1/admin/audit/anchoring`), audited as `audit.anchoring_updated`.
//! - [`scan`]: the `audit.anchor_scan` singleton. Once per tenant interval it queues the anchor
//!   of the tenant's newest signed checkpoint, recorded in `audit_anchors` because the
//!   checkpoints themselves are append-only and the audit writer does not change.
//! - [`anchor`]: the `audit.anchor` job. It reserves the tenant's credits, uploads the anchor,
//!   then polls the gateway until the anchor is confirmed (credits settled) or its window has
//!   passed (`failed`, credits refunded).
//! - [`verify`]: the anchor step of `audit verify` (API and CLI); the comparison itself is
//!   [`crate::audit::anchors`].
//!
//! Anchors write no event: an audited anchor event would add an entry that a later checkpoint
//! and anchor would cover again.

pub mod anchor;
pub mod scan;
pub mod settings;
pub mod verify;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{CreditRef, CreditRefKind, JobId, TenantId, Timestamp};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use anchor::AnchorJob;
pub use scan::AnchorScan;

use crate::error::AppError;
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{ArweavePort, AuditLog, Clock, IdGen};
use crate::uow::UnitOfWork;

/// The job kind that anchors one checkpoint.
pub const ANCHOR_KIND: &str = "audit.anchor";
/// The singleton that finds the checkpoints to anchor, once per tenant interval.
pub const SCAN_NAME: &str = "audit.anchor_scan";

/// How anchors are priced and confirmed (`arweave.*`, decisions C12 and C20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchorSettings {
    /// `arweave.confirmations`: an anchor with this many is confirmed.
    pub confirmations: u32,
    /// `arweave.confirm_window_hours`: an anchor not confirmed this long after its submission
    /// fails and its credits are refunded.
    pub confirm_window: Duration,
    /// `arweave.poll_interval_seconds`: pause between two status checks.
    pub poll_interval: Duration,
    /// `arweave.price_margin_percent`, added to the gateway's price.
    pub price_margin_percent: u32,
}

impl Default for AnchorSettings {
    fn default() -> Self {
        Self {
            confirmations: 10,
            confirm_window: Duration::from_hours(48),
            poll_interval: Duration::from_mins(1),
            price_margin_percent: 10,
        }
    }
}

/// What the scan and the job work with. `arweave` is `None` when `arweave.mode` is `off`: the
/// scan then queues nothing and a queued job is retried.
#[derive(Debug, Clone)]
pub struct AnchorPorts {
    pub uow: Arc<dyn UnitOfWork>,
    /// Read-only: the signed checkpoints.
    pub audit: Arc<dyn AuditLog>,
    pub arweave: Option<Arc<dyn ArweavePort>>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    pub settings: AnchorSettings,
}

impl AnchorPorts {
    fn arweave(&self) -> Result<&Arc<dyn ArweavePort>, AppError> {
        self.arweave
            .as_ref()
            .ok_or_else(|| AppError::unavailable("Arweave is not enabled on this installation"))
    }
}

/// The ledger reference of the anchor of `tenant`'s checkpoint `seq`: a UUID derived from both,
/// so each checkpoint has one reservation at most.
pub fn credit_ref(tenant: TenantId, seq: i64) -> CreditRef {
    let mut hash = Sha256::new();
    hash.update(b"rustdrive-audit-anchor-v1");
    hash.update(tenant.as_uuid().as_bytes());
    hash.update(seq.to_be_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    CreditRef {
        kind: CreditRefKind::Anchor,
        id: uuid::Builder::from_custom_bytes(bytes).into_uuid(),
    }
}

/// An `audit.anchor` job for checkpoint `seq`. The scan's job carries a deduplication key, so
/// at most one is queued or running per checkpoint; the polls the job queues for itself carry
/// none, because the job that queues one is still running (and holds the key). The scan revives
/// a poll chain that died only when no job of the checkpoint is queued or running.
fn anchor_job(id: Uuid, tenant: TenantId, seq: i64, run_at: Timestamp, dedup: bool) -> NewJob {
    NewJob {
        id: JobId::from_uuid(id),
        tenant,
        kind: ANCHOR_KIND.to_owned(),
        payload: json!({ "seq": seq }),
        run_at,
        max_attempts: u32::MAX,
        dedup_key: dedup.then(|| format!("seq:{seq}")),
    }
}

/// The checkpoint sequence an `audit.anchor` job names; `None` for a malformed payload.
fn job_seq(job: &Job) -> Option<i64> {
    let seq = job.payload.get("seq").and_then(serde_json::Value::as_i64);
    seq.filter(|seq| *seq >= 1)
}
