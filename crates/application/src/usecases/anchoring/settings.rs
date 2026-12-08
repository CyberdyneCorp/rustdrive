//! The tenant's anchoring setting (task 4.1): read with one page of anchors, and changed, by a
//! tenant admin holding `drive.admin.audit`. Each change writes the audited, hidden
//! `audit.anchoring_updated` event in its transaction.

use rustdrive_domain::{AnchoringSettings, AuditAnchor, EventKind, NewEvent, Permission, Role};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::usecases::{Services, access};

/// The setting and one page of the tenant's anchors, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchoringView {
    pub settings: AnchoringSettings,
    pub anchors: Page<AuditAnchor>,
}

/// `GET /v1/admin/audit/anchoring`.
pub async fn get(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<AnchoringView, AppError> {
    require_audit_admin(s, ctx, "anchoring.get").await?;
    let mut tx = s.uow.begin().await?;
    let settings = tx.anchoring_settings().get(ctx.tenant).await?;
    let anchors = tx.audit_anchors().list(ctx.tenant, page).await?;
    tx.rollback().await?;
    Ok(AnchoringView { settings, anchors })
}

/// `PUT /v1/admin/audit/anchoring`: turns anchoring on or off and sets its interval (15 minutes
/// to a week).
pub async fn put(
    s: &Services,
    ctx: &RequestContext,
    enabled: bool,
    interval_minutes: u32,
) -> Result<AnchoringSettings, AppError> {
    require_audit_admin(s, ctx, "anchoring.put").await?;
    let interval_minutes = AnchoringSettings::check_interval(interval_minutes)?;
    let settings = AnchoringSettings {
        tenant: ctx.tenant,
        enabled,
        interval_minutes,
        updated_by: Some(ctx.subject.clone()),
        updated_at: Some(s.clock.now()),
    };
    let mut tx = s.uow.begin().await?;
    let before = tx.anchoring_settings().get(ctx.tenant).await?;
    tx.anchoring_settings().put(&settings).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::AuditAnchoringUpdated,
        Some(ctx.subject.clone()),
    )
    .change("enabled", before.enabled, enabled)
    .change(
        "interval_minutes",
        before.interval_minutes,
        interval_minutes,
    );
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(settings)
}

/// 403 unless the caller holds `drive.admin.audit` and the admin role; each denial is audited.
async fn require_audit_admin(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    access::require_permission_for(s, ctx, Permission::AdminAudit, Some(operation)).await?;
    access::require_role_for(s, ctx, &[Role::Admin], operation).await
}
