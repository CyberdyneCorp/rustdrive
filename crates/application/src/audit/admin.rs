//! Admin use cases on the caller's tenant: list, export and verify (task 11.3).
//!
//! Each needs the `drive.admin.audit` permission; a caller without it gets 403 and an
//! `authz.denied` entry (decision A5). Verify and export are admin actions and are audited
//! themselves.
//!
//! Legal holds are confidential (retention R6), so a reader without `drive.admin.legal_hold`
//! gets the entries about them as [`RESTRICTED`]: their place in the chain, their hashes and
//! their time, nothing else. The log itself is complete, and verifying it checks them all.

use std::sync::Arc;

use rustdrive_domain::{EventKind, NewEvent, Permission, TenantId};

use crate::audit::verify::{VerifyReport, verify_chain};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::AuditLog;
use crate::ports::audit_log::AuditEntry;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// The `action` shown instead of one the reader may not see.
pub const RESTRICTED: &str = "restricted";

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
    let entries = s.audit.entries(ctx.tenant, from, page).await?;
    let sees_holds = ctx.has_permission(Permission::AdminLegalHold);
    Ok(entries.map(|entry| readable(entry, sees_holds)))
}

/// `entry` as a reader who may (`sees_holds`) or may not see legal holds gets it.
fn readable(entry: AuditEntry, sees_holds: bool) -> AuditEntry {
    if sees_holds || !is_about_a_hold(&entry.action) {
        return entry;
    }
    AuditEntry {
        actor: None,
        action: RESTRICTED.to_owned(),
        target: None,
        payload: serde_json::Map::new(),
        ..entry
    }
}

/// Whether `action` is one of `legal_hold.*`, also one a newer node wrote.
fn is_about_a_hold(action: &str) -> bool {
    action.starts_with("legal_hold.")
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
        sees_holds: ctx.has_permission(Permission::AdminLegalHold),
        next: Some(PageRequest::first(EXPORT_PAGE)),
    })
}

/// An export in progress, read page by page so memory stays bounded.
#[derive(Debug)]
pub struct AuditExport {
    log: Arc<dyn AuditLog>,
    tenant: TenantId,
    from: i64,
    sees_holds: bool,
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
        let entries = batch.items.into_iter();
        Ok(Some(
            entries.map(|e| readable(e, self.sees_holds)).collect(),
        ))
    }
}

/// 403 unless the caller holds `drive.admin.audit`; the denial is audited with outcome
/// `denied`.
async fn require_audit_permission(s: &Services, ctx: &RequestContext) -> Result<(), AppError> {
    access::require_permission(s, ctx, Permission::AdminAudit).await
}

fn admin_event(ctx: &RequestContext, kind: EventKind) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
}

async fn record(s: &Services, event: &NewEvent) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    tx.events().append(event).await?;
    tx.commit().await
}
