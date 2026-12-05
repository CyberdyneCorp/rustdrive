//! Ownership transfer (task 4.4): the caller, who manages a personal-drive node, makes another
//! user of the tenant its owner and keeps a lesser role (`editor` unless the request names
//! another). Editors and viewers get 403 (404 without `read`). A folder's transfer moves the
//! folder's ownership only; its descendants keep their grants and inherit as before.
//!
//! The caller's own grant on the node becomes the lesser role (one is created when they managed
//! the node through the drive or an ancestor). A caller who holds `owner` by a grant in someone
//! else's drive so drops to that role. The drive's owner cannot: they own every node of their
//! drive through the drive and keep `manage`, so their transfer adds an owner.

use rustdrive_domain::{
    Access, DriveKind, EventKind, Grant, NewEvent, Node, NodeId, PermissionId, Scope,
    ScopedSubject, ShareRole, Subject, SubjectId,
};

use super::grants::{commit_and_deliver, lock_node};
use super::undo::GrantChange;
use super::{grant_event, resolve, store_grant};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// A transfer of `node` to `new_owner`; the caller keeps `previous_owner_role` (default
/// `editor`, never `owner`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub node: NodeId,
    pub new_owner: SubjectId,
    pub previous_owner_role: Option<ShareRole>,
}

/// Transfers ownership and returns the new owner's grant.
pub async fn transfer_ownership(
    s: &Services,
    ctx: &RequestContext,
    cmd: Transfer,
) -> Result<Grant, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, cmd.node, Access::Manage).await?;
    let keep = cmd.previous_owner_role.unwrap_or(ShareRole::Editor);
    if keep == ShareRole::Owner {
        return Err(AppError::invalid(
            "the previous owner keeps a lesser role than owner",
        ));
    }
    if cmd.new_owner == ctx.subject {
        return Err(AppError::invalid("the caller already owns this node"));
    }
    let mut tx = s.uow.begin().await?;
    let node = lock_node(tx.as_mut(), ctx, cmd.node).await?;
    ensure_personal(tx.as_mut(), &node).await?;
    let new_owner = Subject::User(cmd.new_owner);
    let new_owner = resolve(tx.as_mut(), ctx.tenant, &new_owner).await?;
    tx.permissions()
        .owners_for_update(ctx.tenant, node.id)
        .await?;
    let caller = ScopedSubject::caller(ctx.tenant, ctx.subject.clone());
    let (gaining, owner) =
        set_role(s, ctx, tx.as_mut(), &node, new_owner, ShareRole::Owner).await?;
    let (keeping, _) = set_role(s, ctx, tx.as_mut(), &node, caller, keep).await?;
    let changes: Vec<GrantChange> = [gaining, keeping].into_iter().flatten().collect();
    if changes.is_empty() {
        // Both already hold their roles: nothing to record or deliver.
        return Ok(owner);
    }
    let events = changes
        .iter()
        .filter_map(|c| Some(transfer_event(ctx, c, c.after.as_ref()?)))
        .collect();
    commit_and_deliver(s, ctx, tx, events, changes).await?;
    Ok(owner)
}

/// Personal drives only: a shared drive owns its nodes.
async fn ensure_personal(tx: &mut dyn Tx, node: &Node) -> Result<(), AppError> {
    let drive = tx.drives().get(node.tenant, node.drive).await?;
    match drive.map(|d| d.kind) {
        Some(DriveKind::Personal { .. }) => Ok(()),
        _ => Err(AppError::invalid(
            "only nodes of personal drives have owners to transfer; a shared drive owns its nodes",
        )),
    }
}

/// Gives `subject` exactly `role` on `node`: a new grant, or its grant with the new role.
/// Returns the change (`None` when the subject already held exactly that grant) and the grant
/// as it is now.
async fn set_role(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    node: &Node,
    subject: ScopedSubject,
    role: ShareRole,
) -> Result<(Option<GrantChange>, Grant), AppError> {
    let before = tx
        .permissions()
        .find(ctx.tenant, node.id, subject.subject())
        .await?;
    let after = if let Some(g) = &before {
        Grant { role, ..g.clone() }
    } else {
        let id = PermissionId::from_uuid(s.ids.next());
        let by = (ctx.subject.clone(), s.clock.now());
        Grant::new(id, (ctx.tenant, node.id), subject, role, by)?
    };
    if before.as_ref() == Some(&after) {
        return Ok((None, after));
    }
    store_grant(tx, &after, before.is_none()).await?;
    let change = GrantChange {
        node: node.clone(),
        before,
        after: Some(after.clone()),
    };
    Ok((Some(change), after))
}

/// The `permission.added` event of one side of the transfer, marked as part of it.
fn transfer_event(ctx: &RequestContext, change: &GrantChange, grant: &Grant) -> NewEvent {
    let previous = change.before.as_ref().map(|g| g.role);
    grant_event(
        EventKind::PermissionAdded,
        &ctx.subject,
        &change.node,
        grant,
        previous,
    )
    .field("transfer", true)
}
