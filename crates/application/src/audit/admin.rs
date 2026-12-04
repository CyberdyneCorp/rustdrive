//! Admin use cases on the caller's tenant: list, export and verify (task 11.3).
//!
//! Each needs the `drive.admin.audit` permission; a caller without it gets 403 and an
//! `authz.denied` entry (decision A5). Verify and export are admin actions and are audited
//! themselves.

use std::sync::Arc;

use rustdrive_domain::{EventKind, NewEvent, Permission, TenantId};

use crate::audit::verify::{VerifyReport, verify_chain};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::AuditLog;
use crate::ports::audit_log::AuditEntry;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::Services;

/// Entries per page of an export.
const EXPORT_PAGE: u16 = 500;

/// One page of the tenant's entries with `seq >= from`.
pub async fn list(
    s: &Services,
    ctx: &RequestContext,
    from: i64,
    page: &PageRequest,
) -> Result<Page<AuditEntry>, AppError> {
    require_audit_permission(s, ctx).await?;
    s.audit.entries(ctx.tenant, from, page).await
}

/// Recomputes the tenant's chain from `from` and records the outcome.
pub async fn verify(
    s: &Services,
    ctx: &RequestContext,
    from: i64,
) -> Result<VerifyReport, AppError> {
    require_audit_permission(s, ctx).await?;
    let policy = &s.settings.audit_verify;
    let now = s.clock.now();
    let report = verify_chain(&*s.audit, &*s.kms, policy, ctx.tenant, from, now).await?;
    let event = admin_event(ctx, EventKind::AuditVerified)
        .field("from", from)
        .field("ok", report.ok())
        .field("first_failed_seq", report.first_failed_seq);
    record(s, &event).await?;
    Ok(report)
}

/// Starts an export of the tenant's entries from `from`; read it with
/// [`AuditExport::next_page`].
pub async fn export(
    s: &Services,
    ctx: &RequestContext,
    from: i64,
) -> Result<AuditExport, AppError> {
    require_audit_permission(s, ctx).await?;
    record(
        s,
        &admin_event(ctx, EventKind::AuditExported).field("from", from),
    )
    .await?;
    Ok(AuditExport {
        log: s.audit.clone(),
        tenant: ctx.tenant,
        from,
        next: Some(PageRequest::first(EXPORT_PAGE)),
    })
}

/// An export in progress, read page by page so memory stays bounded.
#[derive(Debug)]
pub struct AuditExport {
    log: Arc<dyn AuditLog>,
    tenant: TenantId,
    from: i64,
    next: Option<PageRequest>,
}

impl AuditExport {
    /// The next page of entries; `None` once every entry was returned.
    pub async fn next_page(&mut self) -> Result<Option<Vec<AuditEntry>>, AppError> {
        let Some(page) = self.next.take() else {
            return Ok(None);
        };
        let batch = self.log.entries(self.tenant, self.from, &page).await?;
        self.next = batch.next.map(|c| PageRequest::after(c, EXPORT_PAGE));
        Ok(Some(batch.items))
    }
}

/// 403 unless the caller holds `drive.admin.audit`; the denial is audited.
async fn require_audit_permission(s: &Services, ctx: &RequestContext) -> Result<(), AppError> {
    let permission = Permission::AdminAudit;
    let Err(denied) = ctx.require_permission(permission) else {
        return Ok(());
    };
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::AuthzDenied,
        Some(ctx.subject.clone()),
    )
    .field("target_kind", "permission")
    .field("target", permission.as_str());
    record(s, &event).await?;
    Err(denied)
}

fn admin_event(ctx: &RequestContext, kind: EventKind) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
}

async fn record(s: &Services, event: &NewEvent) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    tx.events().append(event).await?;
    tx.commit().await
}
