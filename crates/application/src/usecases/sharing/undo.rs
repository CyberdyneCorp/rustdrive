//! The compensations of the sharing changes (design D-2.4).
//!
//! Each runs after its operation committed and the graph write failed. Like the phase-1 ones
//! (`crate::outbox::undo`), it locks the rows first and undoes the operation only while they
//! still hold what it wrote; otherwise the later change stays and the relay delivers the
//! operation's entries, then the later ones, in commit order. Each records what it undid as an
//! event with `"reason": "compensated"`.

use async_trait::async_trait;
use rustdrive_domain::{
    EventKind, Grant, Group, GroupId, GroupMember, NewEvent, Node, RelationshipOp, Subject,
    SubjectId, TenantId,
};

use super::{COMPENSATED, drop_grant, grant_event, store_grant, tuples};
use crate::error::AppError;
use crate::outbox::{Compensation, GraphUndo};
use crate::uow::Tx;

/// One subject's direct grant on one node before and after an operation (`None`: no grant).
#[derive(Debug, Clone)]
pub struct GrantChange {
    pub node: Node,
    pub before: Option<Grant>,
    pub after: Option<Grant>,
}

impl GrantChange {
    fn subject(&self) -> Option<&Subject> {
        self.after
            .as_ref()
            .or(self.before.as_ref())
            .map(|g| &g.subject)
    }

    /// The graph change the operation made.
    pub fn ops(&self) -> Result<Vec<RelationshipOp>, AppError> {
        tuples::grant_change(self.before.as_ref(), self.after.as_ref(), self.node.kind)
    }

    /// Whether the subject's grant on the node is still the one the operation left.
    async fn untouched(&self, tx: &mut dyn Tx) -> Result<bool, AppError> {
        let Some(subject) = self.subject() else {
            return Ok(true);
        };
        let current = tx
            .permissions()
            .find(self.node.tenant, self.node.id, subject)
            .await?;
        Ok(same_grant(current.as_ref(), self.after.as_ref()))
    }

    /// Puts `before` back and records it.
    async fn restore(&self, tx: &mut dyn Tx, actor: &SubjectId) -> Result<(), AppError> {
        if let Some(after) = &self.after {
            drop_grant(tx, after).await?;
        }
        let event = match (&self.before, &self.after) {
            (Some(before), _) => {
                store_grant(tx, before, true).await?;
                grant_event(EventKind::PermissionAdded, actor, &self.node, before, None)
            }
            (None, Some(after)) => {
                grant_event(EventKind::PermissionRemoved, actor, &self.node, after, None)
            }
            (None, None) => return Ok(()),
        };
        tx.events()
            .append(&event.field("reason", COMPENSATED))
            .await?;
        Ok(())
    }
}

/// Whether two grant rows are the same version: same row and role.
fn same_grant(a: Option<&Grant>, b: Option<&Grant>) -> bool {
    a.map(|g| (g.id, g.role)) == b.map(|g| (g.id, g.role))
}

/// Puts the grants an operation changed back as they were, unless one changed again since.
#[derive(Debug, Clone)]
pub struct RestoreGrants {
    pub actor: SubjectId,
    pub changes: Vec<GrantChange>,
}

impl RestoreGrants {
    /// The graph changes of every grant change, in order.
    pub fn ops(&self) -> Result<Vec<RelationshipOp>, AppError> {
        let mut ops = Vec::new();
        for change in &self.changes {
            ops.extend(change.ops()?);
        }
        Ok(ops)
    }

    async fn untouched(&self, tx: &mut dyn Tx) -> Result<bool, AppError> {
        for change in &self.changes {
            if !change.untouched(tx).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn restore(&self, tx: &mut dyn Tx) -> Result<(), AppError> {
        for change in &self.changes {
            change.restore(tx, &self.actor).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Compensation for RestoreGrants {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        // Every grant change locks its node first; a node deleted since takes its grants along.
        for change in &self.changes {
            let node = change.node.id;
            if tx
                .tree()
                .get_for_update(change.node.tenant, node)
                .await?
                .is_none()
            {
                return Ok(GraphUndo::Keep);
            }
        }
        if !self.untouched(tx).await? {
            return Ok(GraphUndo::Keep);
        }
        self.restore(tx).await?;
        Ok(GraphUndo::Revert)
    }
}

/// Gives a group member back their previous state (`None`: not a member), unless the
/// membership changed again since.
#[derive(Debug, Clone)]
pub struct RestoreMembership {
    pub tenant: TenantId,
    pub group: GroupId,
    pub subject: SubjectId,
    pub before: Option<GroupMember>,
    pub after: Option<GroupMember>,
    pub actor: SubjectId,
}

/// Whether two membership rows are the same version: who added the member and when (to the
/// microsecond the database keeps).
fn same_member(a: Option<&GroupMember>, b: Option<&GroupMember>) -> bool {
    let version = |m: &GroupMember| (m.added_by.clone(), m.added_at.unix_timestamp_nanos() / 1000);
    a.map(version) == b.map(version)
}

#[async_trait]
impl Compensation for RestoreMembership {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        let groups = tx.groups();
        if groups
            .get_for_update(self.tenant, self.group)
            .await?
            .is_none()
        {
            return Ok(GraphUndo::Keep);
        }
        let current = groups
            .member(self.tenant, self.group, &self.subject)
            .await?;
        if !same_member(current.as_ref(), self.after.as_ref()) {
            return Ok(GraphUndo::Keep);
        }
        let kind = if let Some(before) = &self.before {
            groups.insert_member(before).await?;
            EventKind::GroupMemberAdded
        } else {
            groups
                .remove_member(self.tenant, self.group, &self.subject)
                .await?;
            EventKind::GroupMemberRemoved
        };
        let event = member_event(self.tenant, kind, &self.actor, self.group, &self.subject)
            .field("reason", COMPENSATED);
        tx.events().append(&event).await?;
        Ok(GraphUndo::Revert)
    }
}

/// Recreates a deleted group with its members and grants. The group's id cannot be taken
/// again, and nobody can grant to or join a deleted group, so nothing can have changed since;
/// a name taken in the meantime fails the compensation, and the relay delivers the deletion.
#[derive(Debug, Clone)]
pub struct RestoreGroup {
    pub group: Group,
    pub members: Vec<GroupMember>,
    pub grants: RestoreGrants,
}

#[async_trait]
impl Compensation for RestoreGroup {
    async fn undo(&self, tx: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        tx.groups().insert(&self.group).await?;
        for member in &self.members {
            tx.groups().insert_member(member).await?;
        }
        self.grants.restore(tx).await?;
        let event = group_event(&self.group, EventKind::GroupCreated, &self.grants.actor)
            .field("reason", COMPENSATED);
        tx.events().append(&event).await?;
        Ok(GraphUndo::Revert)
    }
}

/// A `group.member_added` or `group.member_removed` event.
pub(crate) fn member_event(
    tenant: TenantId,
    kind: EventKind,
    actor: &SubjectId,
    group: GroupId,
    subject: &SubjectId,
) -> NewEvent {
    NewEvent::new(tenant, kind, Some(actor.clone()))
        .field("group", group.to_string())
        .field("subject", subject.as_str())
}

/// A `group.created` or `group.deleted` event.
pub(crate) fn group_event(group: &Group, kind: EventKind, actor: &SubjectId) -> NewEvent {
    NewEvent::new(group.tenant, kind, Some(actor.clone()))
        .field("group", group.id.to_string())
        .field("name", group.name.as_str())
}
