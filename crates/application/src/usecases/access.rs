//! Access checks shared by every use case (decisions A5 and A15).
//!
//! - A caller who cannot read the target gets 404, exactly as for a target that does not exist.
//! - A caller who can read it but lacks the needed access gets 403.
//! - Every denial writes an `authz.denied` event in the caller's tenant, flagged for the audit
//!   log and hidden from the change feed. The event's target is a payload field, never a
//!   foreign key, so a probe for another tenant's ID records nothing about that tenant.

use rustdrive_domain::{Access, DriveId, EventKind, NewEvent, NodeId};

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
    let access = s.authz.node_access(ctx, node).await?;
    decide(s, ctx, Target::Node(node), access, needed).await
}

/// Fails unless the caller has at least `needed` on `drive`; returns the caller's access.
pub async fn authorize_drive(
    s: &Services,
    ctx: &RequestContext,
    drive: DriveId,
    needed: Access,
) -> Result<Access, AppError> {
    let access = s.authz.drive_access(ctx, drive).await?;
    decide(s, ctx, Target::Drive(drive), access, needed).await
}

#[derive(Debug, Clone, Copy)]
enum Target {
    Node(NodeId),
    Drive(DriveId),
}

async fn decide(
    s: &Services,
    ctx: &RequestContext,
    target: Target,
    access: Option<Access>,
    needed: Access,
) -> Result<Access, AppError> {
    match access {
        Some(a) if a.allows(needed) => Ok(a),
        Some(_) => {
            record_denial(s, ctx, target, needed).await?;
            Err(AppError::forbidden(format!(
                "this operation needs {} access",
                needed.as_str()
            )))
        }
        None => {
            record_denial(s, ctx, target, needed).await?;
            Err(AppError::not_found())
        }
    }
}

async fn record_denial(
    s: &Services,
    ctx: &RequestContext,
    target: Target,
    needed: Access,
) -> Result<(), AppError> {
    let (kind, id) = match target {
        Target::Node(id) => ("node", id.to_string()),
        Target::Drive(id) => ("drive", id.to_string()),
    };
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::AuthzDenied,
        Some(ctx.subject.clone()),
    )
    .field("target_kind", kind)
    .field("target", id)
    .field("needed", needed.as_str());
    let mut tx = s.uow.begin().await?;
    tx.events().append(&event).await?;
    tx.commit().await
}
