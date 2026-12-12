//! Product-permission checks (decision A4) and install-permission checks (tui-console K11),
//! with denial auditing (decision A5).
//!
//! A caller lacking a permission gets 403 `forbidden`, and the denial is written as an
//! `authz.denied` event in the caller's tenant (audited, hidden from the change feed).

use rustdrive_domain::{EventKind, InstallPermission, NewEvent, Permission};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// Fails with 403 unless the caller holds `permission`, recording the denial with outcome
/// `denied` ([`access::require_permission`]).
pub async fn authorize_permission(
    s: &Services,
    ctx: &RequestContext,
    permission: Permission,
) -> Result<(), AppError> {
    access::require_permission(s, ctx, permission).await
}

/// Fails with 403 unless the caller holds the install permission `permission` in the operator
/// organization, recording the denial in the caller's tenant like a product permission's
/// (`target_kind: install_permission`, `needed: <name>`).
pub async fn authorize_install_permission(
    s: &Services,
    ctx: &RequestContext,
    permission: InstallPermission,
) -> Result<(), AppError> {
    if ctx.has_install_permission(permission) {
        return Ok(());
    }
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::AuthzDenied,
        Some(ctx.subject.clone()),
    )
    .field("target_kind", "install_permission")
    .field("target", permission.as_str())
    .field("outcome", "denied")
    .field("needed", permission.as_str());
    let mut tx = s.uow.begin().await?;
    tx.events().append(&event).await?;
    tx.commit().await?;
    Err(AppError::forbidden(format!(
        "this operation needs the `{}` permission",
        permission.as_str()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::EventKind;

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
        assert_eq!(denials[0].payload["outcome"], "denied");
    }

    #[tokio::test]
    async fn a_tenant_admin_lacks_the_operator_permission_and_the_denial_is_audited() {
        let world = FakeWorld::new();
        let ctx = world.admin_ctx("root");
        let err =
            authorize_install_permission(&world.services, &ctx, InstallPermission::OperatorRead)
                .await
                .unwrap_err();
        assert_eq!(err.code(), crate::ErrorCode::Forbidden);
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 1);
        assert!(denials[0].audited);
        assert_eq!(denials[0].payload["target_kind"], "install_permission");
        assert_eq!(denials[0].payload["needed"], "drive.operator.read");
    }

    #[tokio::test]
    async fn an_operator_passes_without_an_event() {
        let world = FakeWorld::new();
        let mut ctx = world.admin_ctx("root");
        ctx.install_permissions
            .insert(InstallPermission::OperatorRead);
        authorize_install_permission(&world.services, &ctx, InstallPermission::OperatorRead)
            .await
            .unwrap();
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 0);
    }
}
