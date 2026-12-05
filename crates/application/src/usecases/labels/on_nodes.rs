//! Labels on files and folders: `PUT` and `DELETE /v1/files/{id}/labels/{labelId}`. Both need
//! `write` on the node (404 when the caller cannot read it, 403 when they only read it); a
//! label ID outside the tenant's catalog is 404. Attaching a label the node carries, or
//! detaching one it does not, changes and records nothing.

use rustdrive_domain::{Access, LabelId, NodeId, Scope};

use super::{Change, labels_changed};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// Attaches catalog label `label` to `node`.
pub async fn attach_label(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    label: LabelId,
) -> Result<(), AppError> {
    set_label(s, ctx, node, label, Change::Attached).await
}

/// Detaches catalog label `label` from `node`.
pub async fn detach_label(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    label: LabelId,
) -> Result<(), AppError> {
    set_label(s, ctx, node, label, Change::Detached).await
}

async fn set_label(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    label: LabelId,
    change: Change,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    let operation = match change {
        Change::Attached => "labels.attach",
        Change::Detached => "labels.detach",
    };
    access::authorize_node_for(s, ctx, node, Access::Write, Some(operation)).await?;
    let mut tx = s.uow.begin().await?;
    let node = tx
        .tree()
        .get(ctx.tenant, node)
        .await?
        .ok_or_else(AppError::not_found)?;
    if tx.labels().get(ctx.tenant, label).await?.is_none() {
        return Err(AppError::not_found());
    }
    let changed = match change {
        Change::Attached => {
            let at = s.clock.now();
            tx.labels()
                .attach(ctx.tenant, node.id, label, &ctx.subject, at)
                .await?
        }
        Change::Detached => tx.labels().detach(ctx.tenant, node.id, label).await?,
    };
    if changed {
        let event = labels_changed(ctx, (node.drive, node.id), label, change);
        tx.events().append(&event).await?;
    }
    tx.commit().await
}
