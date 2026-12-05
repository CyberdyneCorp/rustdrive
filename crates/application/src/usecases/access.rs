//! Access checks shared by every use case (decisions A5 and A15).
//!
//! - A caller who cannot read the target gets 404, exactly as for a target that does not exist.
//! - A caller who can read it but lacks the needed access gets 403.
//! - Every denial writes an `authz.denied` event in the caller's tenant, flagged for the audit
//!   log and hidden from the change feed. The event's target is a payload field, never a
//!   foreign key, so a probe for another tenant's ID records nothing about that tenant. Its
//!   payload says `outcome: denied`, the access that was needed and, where the use case names
//!   it, the attempted operation (`file.download`); never any content (task 3.6).

use rustdrive_domain::{Access, DriveId, EventKind, NewEvent, NodeId, Permission, Role};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::Services;

/// Fails unless the caller has at least `needed` on `node`; returns the caller's access.
pub async fn authorize_node(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    needed: Access,
) -> Result<Access, AppError> {
    authorize_node_for(s, ctx, node, needed, None).await
}

/// Like [`authorize_node`], naming `operation` (such as `file.download`) in a denial's audit
/// entry.
pub async fn authorize_node_for(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    needed: Access,
    operation: Option<&'static str>,
) -> Result<Access, AppError> {
    let access = s.authz.node_access(ctx, node).await?;
    decide(s, ctx, (Target::Node(node), operation), access, needed).await
}

/// Fails unless the caller has at least `needed` on `drive`; returns the caller's access.
pub async fn authorize_drive(
    s: &Services,
    ctx: &RequestContext,
    drive: DriveId,
    needed: Access,
) -> Result<Access, AppError> {
    let access = s.authz.drive_access(ctx, drive).await?;
    decide(s, ctx, (Target::Drive(drive), None), access, needed).await
}

/// Fails unless the caller has at least `needed` on `node`, a node whose existence the caller
/// already knows because they read a node related to it (the current folder of a node they
/// move). Without the access the answer is 403 `forbidden` even when the caller cannot read
/// `node`: a 404 would claim that the folder of a node they read does not exist.
pub async fn authorize_known_node(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    needed: Access,
) -> Result<Access, AppError> {
    match s.authz.node_access(ctx, node).await? {
        Some(a) if a.allows(needed) => Ok(a),
        _ => Err(deny(s, ctx, (Target::Node(node), None), true, needed).await),
    }
}

/// Fails with 403 `forbidden` unless the caller holds the product `permission`, and records
/// the denial like any other.
pub async fn require_permission(
    s: &Services,
    ctx: &RequestContext,
    permission: Permission,
) -> Result<(), AppError> {
    require_permission_for(s, ctx, permission, None).await
}

/// Like [`require_permission`], naming `operation` (such as `jobs.requeue`) in a denial's audit
/// entry. Every product-permission check goes through here, so every such denial carries
/// `outcome: denied` (task 3.6).
pub async fn require_permission_for(
    s: &Services,
    ctx: &RequestContext,
    permission: Permission,
    operation: Option<&'static str>,
) -> Result<(), AppError> {
    if ctx.has_permission(permission) {
        return Ok(());
    }
    let mut event = denial(ctx, "permission", permission.as_str().to_owned())
        .field("needed", permission.as_str());
    if let Some(operation) = operation {
        event = event.field("operation", operation);
    }
    append(s, &event).await?;
    ctx.require_permission(permission)
}

/// Fails with 403 `forbidden` unless the caller holds one of `roles`, for the few rules that
/// follow the caller's role rather than a product permission (the label catalog, decision
/// C13). The denial is recorded like any other, naming `operation`.
pub async fn require_role_for(
    s: &Services,
    ctx: &RequestContext,
    roles: &[Role],
    operation: &'static str,
) -> Result<(), AppError> {
    if roles.iter().any(|r| ctx.roles.contains(r)) {
        return Ok(());
    }
    let needed: Vec<&str> = roles.iter().map(|r| r.name()).collect();
    let needed = needed.join("|");
    let event = denial(ctx, "role", needed.clone())
        .field("needed", needed.as_str())
        .field("operation", operation);
    append(s, &event).await?;
    Err(AppError::forbidden(format!(
        "this operation needs the {needed} role"
    )))
}

#[derive(Debug, Clone, Copy)]
enum Target {
    Node(NodeId),
    Drive(DriveId),
}

/// What was denied: the target and, when the use case names it, the attempted operation.
type Denied = (Target, Option<&'static str>);

/// Records the denial of `needed` on `drive` and returns its error: 403 `forbidden` when the
/// caller can still read the drive, 404 `not_found` otherwise. For a decision made from an
/// access level the use case looked up itself, such as the organizer re-check under the drive's
/// row lock in [`super::drives`].
pub async fn deny_drive(
    s: &Services,
    ctx: &RequestContext,
    drive: DriveId,
    readable: bool,
    needed: Access,
) -> AppError {
    deny(s, ctx, (Target::Drive(drive), None), readable, needed).await
}

/// Records the denial of `needed` on `node` and returns its error: 403 `forbidden` when the
/// caller can still read the node, 404 `not_found` otherwise. For a decision the use case made
/// itself, such as a folder listing that found nothing the caller may read.
pub async fn deny_node(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    readable: bool,
    needed: Access,
) -> AppError {
    deny(s, ctx, (Target::Node(node), None), readable, needed).await
}

/// Like [`deny_node`], naming `operation` (such as `s3.get_object`) in the audit entry.
pub async fn deny_node_for(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    readable: bool,
    needed: Access,
    operation: &'static str,
) -> AppError {
    deny(
        s,
        ctx,
        (Target::Node(node), Some(operation)),
        readable,
        needed,
    )
    .await
}

/// Records the denial of `operation` on `node` for a reason other than a missing access level,
/// such as someone other than an annotation's author editing its body, and returns
/// `forbidden` with `detail`. `needed` is the access level the operation needs besides that
/// condition (the caller holds it), so the audit entry reads like every other denial.
pub async fn deny_node_operation(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    needed: Access,
    operation: &'static str,
    detail: &'static str,
) -> AppError {
    match record_denial(s, ctx, (Target::Node(node), Some(operation)), needed).await {
        Ok(()) => AppError::forbidden(detail),
        Err(e) => e,
    }
}

async fn decide(
    s: &Services,
    ctx: &RequestContext,
    denied: Denied,
    access: Option<Access>,
    needed: Access,
) -> Result<Access, AppError> {
    match access {
        Some(a) if a.allows(needed) => Ok(a),
        _ => Err(deny(s, ctx, denied, access.is_some(), needed).await),
    }
}

async fn deny(
    s: &Services,
    ctx: &RequestContext,
    denied: Denied,
    readable: bool,
    needed: Access,
) -> AppError {
    if let Err(e) = record_denial(s, ctx, denied, needed).await {
        return e;
    }
    if readable {
        AppError::forbidden(format!("this operation needs {} access", needed.as_str()))
    } else {
        AppError::not_found()
    }
}

async fn record_denial(
    s: &Services,
    ctx: &RequestContext,
    (target, operation): Denied,
    needed: Access,
) -> Result<(), AppError> {
    let (kind, id) = match target {
        Target::Node(id) => ("node", id.to_string()),
        Target::Drive(id) => ("drive", id.to_string()),
    };
    let mut event = denial(ctx, kind, id).field("needed", needed.as_str());
    if let Some(operation) = operation {
        event = event.field("operation", operation);
    }
    append(s, &event).await
}

fn denial(ctx: &RequestContext, target_kind: &str, target: String) -> NewEvent {
    NewEvent::new(
        ctx.tenant,
        EventKind::AuthzDenied,
        Some(ctx.subject.clone()),
    )
    .field("target_kind", target_kind)
    .field("target", target)
    .field("outcome", "denied")
}

async fn append(s: &Services, event: &NewEvent) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    tx.events().append(event).await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::DriveRole;
    use uuid::Uuid;

    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;

    #[tokio::test]
    async fn sufficient_access_passes_without_an_event() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");

        let access = authorize_drive(&world.services, &ctx, drive.id, Access::Manage).await;
        assert_eq!(access.unwrap(), Access::Manage);
        authorize_node(&world.services, &ctx, root.id, Access::Write)
            .await
            .unwrap();
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 0);
    }

    #[tokio::test]
    async fn another_users_drive_is_not_found_and_the_denial_is_recorded() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("mallory");

        let err = authorize_node(&world.services, &ctx, root.id, Access::Read)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        let err = authorize_drive(&world.services, &ctx, drive.id, Access::Read)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);

        let events = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(events.len(), 2);
        let e = &events[1];
        assert!(e.audited);
        assert_eq!(e.tenant, world.tenant());
        assert_eq!(e.actor.as_ref().unwrap().as_str(), "mallory");
        assert_eq!(e.payload["target_kind"], "drive");
        assert_eq!(e.payload["target"], drive.id.to_string());
        assert_eq!(e.payload["needed"], "read");
        assert_eq!(
            e.drive, None,
            "the target is a payload field, never a reference"
        );
    }

    #[tokio::test]
    async fn another_tenants_drive_is_not_found_and_recorded_in_the_callers_tenant() {
        let world = FakeWorld::new();
        let (drive, _) = world.personal_drive("alice").await;
        let mut ctx = world.ctx("alice");
        ctx.tenant = world.other_tenant();

        let err = authorize_drive(&world.services, &ctx, drive.id, Access::Read)
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NotFound);
        let events = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].tenant, world.other_tenant());
    }

    #[tokio::test]
    async fn readable_but_insufficient_is_forbidden_and_recorded() {
        let world = FakeWorld::new();
        let (drive, _) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let ctx = world.ctx("bob");

        let err = authorize_drive(&world.services, &ctx, drive.id, Access::Manage)
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Forbidden);
        let events = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["needed"], "manage");
    }

    #[tokio::test]
    async fn an_unknown_node_is_not_found() {
        let world = FakeWorld::new();
        let ctx = world.ctx("alice");
        let missing = NodeId::from_uuid(Uuid::from_u128(0xDEAD));
        let err = authorize_node(&world.services, &ctx, missing, Access::Read)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn a_missing_permission_is_forbidden_and_recorded() {
        let world = FakeWorld::new();
        let mut guest = world.ctx("gina");
        guest.roles = [Role::Guest].into();
        guest.permissions.clear();

        let err = require_permission(&world.services, &guest, Permission::CreateSharedDrive)
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Forbidden);
        let events = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["target_kind"], "permission");
        assert_eq!(events[0].payload["needed"], "drive.create_shared");
        let member = world.ctx("bob");
        require_permission(&world.services, &member, Permission::CreateSharedDrive)
            .await
            .unwrap();
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 1);
    }

    #[tokio::test]
    async fn a_missing_role_is_forbidden_and_recorded() {
        let world = FakeWorld::new();
        let mut guest = world.ctx("gina");
        guest.roles = [Role::Guest].into();
        let roles = [Role::Admin, Role::Member];

        let err = require_role_for(&world.services, &guest, &roles, "labels.create")
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Forbidden);
        let events = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["target_kind"], "role");
        assert_eq!(events[0].payload["needed"], "admin|member");
        assert_eq!(events[0].payload["operation"], "labels.create");
        require_role_for(&world.services, &world.ctx("bob"), &roles, "labels.create")
            .await
            .unwrap();
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 1);
    }

    /// Task 4.4: the access rule is documented, linked from the README, and the permission
    /// table names every permission this build knows.
    #[test]
    fn the_authz_doc_is_linked_and_names_every_permission() {
        let readme = include_str!("../../../../README.md");
        let doc = include_str!("../../../../docs/authz.md");
        assert!(readme.contains("](docs/authz.md)"));
        for p in Permission::ALL {
            assert!(
                doc.contains(&format!("`{}`", p.as_str())),
                "{p} is undocumented"
            );
        }
        for level in [Access::Read, Access::Write, Access::Manage] {
            assert!(doc.contains(&format!("`{}`", level.as_str())));
        }
    }
}
