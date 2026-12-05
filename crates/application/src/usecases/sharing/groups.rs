//! Group administration (decision B5): create, delete, add and remove members. Needs scope
//! `rustdrive:admin` and the `drive.admin.groups` permission (403, recorded as
//! `authz.denied`). Names are unique within the tenant, case-insensitively (409).
//!
//! A membership is a `group#member` relationship, delivered like a grant: a member's access
//! through the group starts and ends when the request returns, or the request answers 503 and
//! changes nothing. Deleting a group ends every grant made to it in the same way.

use rustdrive_domain::{
    EventKind, Group, GroupId, GroupMember, GroupSummary, Node, Permission, RelationshipOp, Scope,
    Subject, SubjectId, valid_group_name,
};

use super::tuples::member_tuple;
use super::undo::{
    GrantChange, RestoreGrants, RestoreGroup, RestoreMembership, group_event, member_event,
};
use super::{drop_grant, grant_event, resolve};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::enqueue;
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// The tenant's groups by name.
pub async fn list_groups(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<GroupSummary>, AppError> {
    authorize(s, ctx).await?;
    let mut tx = s.uow.begin().await?;
    tx.groups().list(ctx.tenant, page).await
}

/// Creates a group named `name`.
pub async fn create_group(
    s: &Services,
    ctx: &RequestContext,
    name: &str,
) -> Result<GroupSummary, AppError> {
    authorize(s, ctx).await?;
    if !valid_group_name(name) {
        return Err(AppError::invalid(
            "a group name is 1 to 255 characters without surrounding whitespace",
        ));
    }
    let group = Group {
        id: GroupId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        name: name.to_owned(),
        created_by: ctx.subject.clone(),
        created_at: s.clock.now(),
    };
    let mut tx = s.uow.begin().await?;
    tx.groups().insert(&group).await?;
    let event = group_event(&group, EventKind::GroupCreated, &ctx.subject);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(GroupSummary { group, members: 0 })
}

/// A group's members.
pub async fn list_members(
    s: &Services,
    ctx: &RequestContext,
    group: GroupId,
    page: &PageRequest,
) -> Result<Page<GroupMember>, AppError> {
    authorize(s, ctx).await?;
    let mut tx = s.uow.begin().await?;
    tx.groups()
        .get(ctx.tenant, group)
        .await?
        .ok_or_else(AppError::not_found)?;
    tx.groups().members(ctx.tenant, group, page).await
}

/// Adds `subject`, a user of the tenant, to `group`; adding a member again changes nothing.
pub async fn add_member(
    s: &Services,
    ctx: &RequestContext,
    group: GroupId,
    subject: SubjectId,
) -> Result<GroupMember, AppError> {
    authorize(s, ctx).await?;
    let mut tx = s.uow.begin().await?;
    locked_group(tx.as_mut(), ctx, group).await?;
    if let Some(existing) = tx.groups().member(ctx.tenant, group, &subject).await? {
        return Ok(existing);
    }
    resolve(tx.as_mut(), ctx.tenant, &Subject::User(subject.clone())).await?;
    let member = GroupMember {
        tenant: ctx.tenant,
        group,
        subject,
        added_by: ctx.subject.clone(),
        added_at: s.clock.now(),
    };
    tx.groups().insert_member(&member).await?;
    let undo = RestoreMembership {
        tenant: ctx.tenant,
        group,
        subject: member.subject.clone(),
        before: None,
        after: Some(member.clone()),
        actor: ctx.subject.clone(),
    };
    let op = RelationshipOp::Write(member_tuple(&member)?);
    membership_commit(s, ctx, tx, EventKind::GroupMemberAdded, op, undo).await?;
    Ok(member)
}

/// Removes `subject` from `group`; 404 if they are not a member.
pub async fn remove_member(
    s: &Services,
    ctx: &RequestContext,
    group: GroupId,
    subject: &SubjectId,
) -> Result<(), AppError> {
    authorize(s, ctx).await?;
    let mut tx = s.uow.begin().await?;
    locked_group(tx.as_mut(), ctx, group).await?;
    let member = tx
        .groups()
        .member(ctx.tenant, group, subject)
        .await?
        .ok_or_else(AppError::not_found)?;
    tx.groups()
        .remove_member(ctx.tenant, group, subject)
        .await?;
    let undo = RestoreMembership {
        tenant: ctx.tenant,
        group,
        subject: subject.clone(),
        before: Some(member.clone()),
        after: None,
        actor: ctx.subject.clone(),
    };
    let op = RelationshipOp::Delete(member_tuple(&member)?);
    membership_commit(s, ctx, tx, EventKind::GroupMemberRemoved, op, undo).await
}

/// Deletes `group`, its memberships and every grant made to it.
pub async fn delete_group(s: &Services, ctx: &RequestContext, id: GroupId) -> Result<(), AppError> {
    authorize(s, ctx).await?;
    let mut tx = s.uow.begin().await?;
    let group = locked_group(tx.as_mut(), ctx, id).await?;
    let members = tx.groups().all_members(ctx.tenant, id).await?;
    let grants = revoke_group_grants(tx.as_mut(), ctx, id).await?;
    tx.groups().delete(ctx.tenant, id).await?;
    let event = group_event(&group, EventKind::GroupDeleted, &ctx.subject);
    tx.events().append(&event).await?;
    let mut ops = Vec::new();
    for member in &members {
        ops.push(RelationshipOp::Delete(member_tuple(member)?));
    }
    ops.extend(grants.ops()?);
    let pending = enqueue(tx.as_mut(), ops).await?;
    tx.commit().await?;
    let undo = RestoreGroup {
        group,
        members,
        grants,
    };
    s.relationships
        .deliver_in_force(ctx.tenant, &pending, &undo)
        .await
}

/// Deletes the grants made to group `id`, each with its `permission.removed` event.
async fn revoke_group_grants(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: GroupId,
) -> Result<RestoreGrants, AppError> {
    let grants = tx
        .permissions()
        .for_subject(ctx.tenant, &Subject::Group(id))
        .await?;
    let mut changes = Vec::with_capacity(grants.len());
    for grant in grants {
        // A grant's node row cascades with it, so a grant always has its node.
        let Some(node) = tx.tree().get(ctx.tenant, grant.node).await? else {
            continue;
        };
        drop_grant(tx, &grant).await?;
        let event = grant_event(
            EventKind::PermissionRemoved,
            &ctx.subject,
            &node,
            &grant,
            None,
        )
        .field("reason", "group_deleted");
        tx.events().append(&event).await?;
        changes.push(changed(node, grant));
    }
    Ok(RestoreGrants {
        actor: ctx.subject.clone(),
        changes,
    })
}

fn changed(node: Node, grant: rustdrive_domain::Grant) -> GrantChange {
    GrantChange {
        node,
        before: Some(grant),
        after: None,
    }
}

/// Appends the membership event, enqueues `op`, commits and delivers it (design D-2.4).
async fn membership_commit(
    s: &Services,
    ctx: &RequestContext,
    mut tx: Box<dyn Tx>,
    kind: EventKind,
    op: RelationshipOp,
    undo: RestoreMembership,
) -> Result<(), AppError> {
    let event = member_event(ctx.tenant, kind, &ctx.subject, undo.group, &undo.subject);
    tx.events().append(&event).await?;
    let pending = enqueue(tx.as_mut(), vec![op]).await?;
    tx.commit().await?;
    s.relationships
        .deliver_in_force(ctx.tenant, &pending, &undo)
        .await
}

/// The admin scope and `drive.admin.groups`; a missing permission is recorded as a denial.
async fn authorize(s: &Services, ctx: &RequestContext) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission(s, ctx, Permission::AdminGroups).await
}

/// The group, locked until the transaction ends; 404 if the tenant has none of this id.
async fn locked_group(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: GroupId,
) -> Result<Group, AppError> {
    tx.groups()
        .get_for_update(ctx.tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}
