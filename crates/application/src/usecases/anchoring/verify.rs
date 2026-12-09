//! The anchor step of `audit verify` (task 4.3; decision C14), shared by
//! `POST /v1/admin/audit/verify` and `rustdrive admin audit verify`.
//!
//! It runs when asked (`anchors`), else when the tenant has anchoring enabled. Anchors are
//! found on the gateway, never in `audit_anchors`; the local rows only name the confirmed
//! anchors the gateway must also return. With `arweave.mode` set to `off` the step is
//! `unchecked`, as with an unreachable gateway: nothing was checked and nothing passed.

use rustdrive_domain::{AnchorState, Permission, TenantId};

use crate::audit::anchors::{AnchorReport, verify_anchors};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::PageRequest;
use crate::ports::{ArweavePort, AuditLog};
use crate::publishing::Publishing;
use crate::uow::UnitOfWork;
use crate::usecases::{Services, access};

/// Anchors read per page while collecting the confirmed ones.
const PAGE: u16 = 500;

/// The anchor step for the caller's tenant (`drive.admin.audit`); `None` when it does not run.
pub async fn verify(
    s: &Services,
    publishing: &Publishing,
    ctx: &RequestContext,
    requested: Option<bool>,
) -> Result<Option<AnchorReport>, AppError> {
    access::require_permission(s, ctx, Permission::AdminAudit).await?;
    let arweave = publishing.arweave.as_deref();
    anchor_step(&*s.uow, &*s.audit, arweave, ctx.tenant, requested).await
}

/// The anchor step for `tenant`, without a caller (the CLI reads the database directly).
pub async fn anchor_step(
    uow: &dyn UnitOfWork,
    log: &dyn AuditLog,
    arweave: Option<&dyn ArweavePort>,
    tenant: TenantId,
    requested: Option<bool>,
) -> Result<Option<AnchorReport>, AppError> {
    let mut tx = uow.begin().await?;
    let enabled = tx.anchoring_settings().get(tenant).await?.enabled;
    if !requested.unwrap_or(enabled) {
        return Ok(None);
    }
    let mut confirmed = Vec::new();
    let mut page = PageRequest::first(PAGE);
    loop {
        let anchors = tx.audit_anchors().list(tenant, &page).await?;
        let done = anchors
            .items
            .iter()
            .filter(|a| a.state == AnchorState::Confirmed);
        confirmed.extend(done.map(|a| a.checkpoint_seq));
        match anchors.next {
            Some(cursor) => page = PageRequest::after(cursor, PAGE),
            None => break,
        }
    }
    tx.rollback().await?;
    match arweave {
        Some(arweave) => verify_anchors(arweave, log, tenant, &confirmed)
            .await
            .map(Some),
        None => Ok(Some(AnchorReport::unreachable())),
    }
}
