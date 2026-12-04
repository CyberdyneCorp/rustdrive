//! Grants on files and folders (tasks 4.2, 4.3): grant, list, change role, revoke.
//!
//! Listing needs `read` on the node; every change needs `manage` (A15: 404 without `read`, 403
//! with it). A subject holds at most one direct grant per node; granting again is 409
//! `conflict` (change the role instead). Inherited grants are changed or revoked on the folder
//! that holds them: on a descendant they are 409 `conflict`, naming that folder.
//!
//! The owner of a personal drive owns every node in it through the drive: they keep `manage`
//! whatever the node's grants say. Owner grants make further owners. The last owner grant of a
//! personal-drive node cannot be revoked or downgraded by anyone but the drive's owner (409
//! `last_owner`; transfer ownership instead); the drive's owner may, since the node stays
//! theirs. Nodes of shared drives are owned by the drive, whose organizers manage them, so the
//! rule does not apply there.

use rustdrive_domain::{
    Access, DriveKind, EventKind, Grant, Node, NodeId, PermissionId, Scope, ShareRole, Subject,
    ensure_owner_remains,
};

use super::undo::{GrantChange, RestoreGrants};
use super::{drop_grant, grant_event, resolve, store_grant};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::enqueue;
use crate::ports::page::{Page, PageCursor, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// A grant to make: `role` on `node` for `subject`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGrant {
    pub node: NodeId,
    pub subject: Subject,
    pub role: ShareRole,
}

/// A grant as a node's listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedGrant {
    pub grant: Grant,
    /// The ancestor folder holding the grant; `None` for a grant on the node itself.
    pub inherited_from: Option<NodeId>,
}

/// Grants `cmd.role` on `cmd.node` to `cmd.subject` and returns the grant. In force when this
/// returns (the relationship reached the graph); 503 and nothing kept otherwise.
pub async fn grant(s: &Services, ctx: &RequestContext, cmd: NewGrant) -> Result<Grant, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, cmd.node, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let node = lock_node(tx.as_mut(), ctx, cmd.node).await?;
    let subject = resolve(tx.as_mut(), ctx.tenant, &cmd.subject).await?;
    let existing = tx
        .permissions()
        .find(ctx.tenant, node.id, subject.subject())
        .await?;
    if existing.is_some() {
        return Err(AppError::conflict(
            "the subject already has a grant on this node; change its role instead",
        ));
    }
    let id = PermissionId::from_uuid(s.ids.next());
    let by = (ctx.subject.clone(), s.clock.now());
    let grant = Grant::new(id, (ctx.tenant, node.id), subject, cmd.role, by)?;
    store_grant(tx.as_mut(), &grant, true).await?;
    let event = grant_event(
        EventKind::PermissionAdded,
        &ctx.subject,
        &node,
        &grant,
        None,
    );
    let change = GrantChange {
        node,
        before: None,
        after: Some(grant.clone()),
    };
    commit_and_deliver(s, ctx, tx, vec![event], vec![change]).await?;
    Ok(grant)
}

/// The grants on `node` the caller may see with `read`: its own grants first, then those of
/// each ancestor from the nearest up, each marked with the folder it comes from.
pub async fn list(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    page: &PageRequest,
) -> Result<Page<ListedGrant>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, node, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let mut chain = tx.tree().ancestors(ctx.tenant, node).await?;
    chain.push(node);
    chain.reverse();
    let grants = tx.permissions().list_for_nodes(ctx.tenant, &chain).await?;
    let listed = grants
        .into_iter()
        .map(|grant| ListedGrant {
            inherited_from: (grant.node != node).then_some(grant.node),
            grant,
        })
        .collect();
    Ok(offset_page(listed, page))
}

/// Changes the role of the direct grant `id` on `node`.
pub async fn change_role(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    id: PermissionId,
    role: ShareRole,
) -> Result<Grant, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, node, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let node = lock_node(tx.as_mut(), ctx, node).await?;
    let before = direct_grant(tx.as_mut(), &node, id).await?;
    if before.role == role {
        return Ok(before);
    }
    role.ensure_allowed_for(before.subject.kind())?;
    ensure_an_owner_remains(tx.as_mut(), ctx, &node, &before, Some(role)).await?;
    let after = Grant {
        role,
        ..before.clone()
    };
    store_grant(tx.as_mut(), &after, false).await?;
    let event = grant_event(
        EventKind::PermissionAdded,
        &ctx.subject,
        &node,
        &after,
        Some(before.role),
    );
    let change = GrantChange {
        node,
        before: Some(before),
        after: Some(after.clone()),
    };
    commit_and_deliver(s, ctx, tx, vec![event], vec![change]).await?;
    Ok(after)
}

/// Revokes the direct grant `id` on `node`; the access it gave ends when this returns.
pub async fn revoke(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    id: PermissionId,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, node, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let node = lock_node(tx.as_mut(), ctx, node).await?;
    let before = direct_grant(tx.as_mut(), &node, id).await?;
    ensure_an_owner_remains(tx.as_mut(), ctx, &node, &before, None).await?;
    drop_grant(tx.as_mut(), &before).await?;
    let event = grant_event(
        EventKind::PermissionRemoved,
        &ctx.subject,
        &node,
        &before,
        None,
    );
    let change = GrantChange {
        node,
        before: Some(before),
        after: None,
    };
    commit_and_deliver(s, ctx, tx, vec![event], vec![change]).await
}

/// Appends `events`, enqueues the graph changes of `changes`, commits, and delivers them, so
/// they are in force on return: an entry queued behind an older change to the same object is
/// waited for. On a failed or late delivery the changes are undone and the request answers 503
/// (design D-2.4).
pub(super) async fn commit_and_deliver(
    s: &Services,
    ctx: &RequestContext,
    mut tx: Box<dyn Tx>,
    events: Vec<rustdrive_domain::NewEvent>,
    changes: Vec<GrantChange>,
) -> Result<(), AppError> {
    for event in &events {
        tx.events().append(event).await?;
    }
    let undo = RestoreGrants {
        actor: ctx.subject.clone(),
        changes,
    };
    let pending = enqueue(tx.as_mut(), undo.ops()?).await?;
    tx.commit().await?;
    s.relationships
        .deliver_in_force(ctx.tenant, &pending, &undo)
        .await
}

/// The node, locked until the transaction ends; every grant change on a node locks it first.
pub(super) async fn lock_node(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: NodeId,
) -> Result<Node, AppError> {
    tx.tree()
        .get_for_update(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// The grant `id`, made on `node` itself. One made on an ancestor is 409 naming that ancestor;
/// any other is 404.
async fn direct_grant(tx: &mut dyn Tx, node: &Node, id: PermissionId) -> Result<Grant, AppError> {
    let grant = tx
        .permissions()
        .get(node.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    if grant.node == node.id {
        return Ok(grant);
    }
    let ancestors = tx.tree().ancestors(node.tenant, node.id).await?;
    if ancestors.contains(&grant.node) {
        Err(AppError::conflict(format!(
            "this grant is inherited from folder {}; change or revoke it there",
            grant.node
        )))
    } else {
        Err(AppError::not_found())
    }
}

/// Fails with 409 `last_owner` when `ctx`'s caller changing `grant` to `new` (`None`:
/// revoking it) would leave a personal-drive node without an owner grant. The drive's owner
/// may: they own every node of their drive through the drive, so the node keeps an owner.
async fn ensure_an_owner_remains(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    node: &Node,
    grant: &Grant,
    new: Option<ShareRole>,
) -> Result<(), AppError> {
    if grant.role != ShareRole::Owner {
        return Ok(());
    }
    let drive = tx.drives().get(node.tenant, node.drive).await?;
    let applies = drive.is_some_and(|d| {
        matches!(d.kind, DriveKind::Personal { .. }) && !d.is_personal_of(&ctx.subject)
    });
    let owners = tx
        .permissions()
        .owners_for_update(node.tenant, node.id)
        .await?;
    Ok(ensure_owner_remains(
        grant.role,
        new,
        owners.len(),
        applies,
    )?)
}

/// One page of an in-memory list; the cursor is the number of items already returned. A
/// node's grants are few, so they are read whole.
fn offset_page<T>(items: Vec<T>, page: &PageRequest) -> Page<T> {
    let skip = page
        .after
        .as_ref()
        .and_then(|c| c.0.parse::<usize>().ok())
        .unwrap_or(0);
    let total = items.len();
    let items: Vec<T> = items
        .into_iter()
        .skip(skip)
        .take(page.limit_usize())
        .collect();
    let end = skip + items.len();
    let next = (end < total).then(|| PageCursor(end.to_string()));
    Page { items, next }
}
