//! Product-permission checks (decision A4) with denial auditing (decision A5).
//!
//! A caller lacking a permission gets 403 `forbidden`, and the denial is written as an
//! `authz.denied` event in the caller's tenant (audited, hidden from the change feed).

use rustdrive_domain::{EventKind, NewEvent, Permission};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::Services;

/// Fails with 403 unless the caller holds `permission`, recording the denial.
pub async fn authorize_permission(
    s: &Services,
    ctx: &RequestContext,
    permission: Permission,
) -> Result<(), AppError> {
    match ctx.require_permission(permission) {
        Ok(()) => Ok(()),
        Err(denied) => {
            record_denial(s, ctx, permission).await?;
            Err(denied)
        }
    }
}

async fn record_denial(
    s: &Services,
    ctx: &RequestContext,
    permission: Permission,
) -> Result<(), AppError> {
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::AuthzDenied,
        Some(ctx.subject.clone()),
    )
    .field("target_kind", "permission")
    .field("needed", permission.as_str());
    let mut tx = s.uow.begin().await?;
    tx.events().append(&event).await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;

    #[tokio::test]
    async fn a_held_permission_passes_without_an_event() {
        let world = FakeWorld::new();
        let ctx = world.admin_ctx("root");
        authorize_permission(&world.services, &ctx, Permission::AdminAudit)
            .await
            .unwrap();
        assert_eq!(
            world.uow.events_of(EventKind::AuthzDenied).await,
            Vec::new()
        );
    }

    #[tokio::test]
    async fn a_missing_permission_is_403_and_an_audited_denial() {
        let world = FakeWorld::new();
        let ctx = world.ctx("alice");
        let err = authorize_permission(&world.services, &ctx, Permission::AdminKeys)
            .await
            .unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::Forbidden);
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 1);
        assert!(denials[0].audited);
        assert_eq!(denials[0].tenant, ctx.tenant);
        assert_eq!(denials[0].payload["target_kind"], "permission");
        assert_eq!(denials[0].payload["needed"], "drive.admin.keys");
    }
}
