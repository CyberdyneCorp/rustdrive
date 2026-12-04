//! Sharing (tasks 4.2–4.6, decision B5): grants on files and folders, ownership transfer,
//! "Shared with me" and groups.
//!
//! - [`grants`]: grant, list (direct and inherited, with their source), change role, revoke.
//! - [`transfer`]: transfer ownership of a personal-drive node to another user.
//! - [`shared_with_me`]: the nodes shared with the caller, their groups and organization.
//! - [`groups`]: the tenant's groups and their members.
//!
//! Every change follows design D-2.4: one transaction writes the rows (`permissions`,
//! `share_index`, `group_members`), a `permission.*` or `group.*` event (audited) and the
//! relationship batch in the outbox; after the commit the batch is delivered to the graph, and
//! when that fails a compensation ([`undo`]) puts the rows back and the request answers 503.
//! A use case never writes to the `ReBAC` port itself.
//!
//! Subjects named in a request are resolved in the caller's tenant before anything is written
//! (design D-2.1): users through the [`MemberDirectory`](crate::ports::MemberDirectory), groups
//! through the group repository, the organization against the tenant. Anything else, including
//! every subject of another tenant, is 422 `invalid_subject`.

pub mod grants;
pub mod groups;
pub mod shared_with_me;
pub mod transfer;
pub mod tuples;
pub mod undo;

#[cfg(test)]
mod tests;

use rustdrive_domain::{
    EventKind, Grant, NewEvent, Node, ScopedSubject, ShareRole, Subject, SubjectRecord, TenantId,
};

use crate::error::AppError;
use crate::ports::ShareEntry;
use crate::uow::Tx;

/// Why an event undoes an earlier change (design D-2.4).
const COMPENSATED: &str = "compensated";

/// `subject`, as a tenant-scoped lookup in `tenant` finds it; 422 `invalid_subject` when it is
/// unknown there. A group is locked until the transaction ends, so a grant to it and its
/// deletion cannot interleave.
pub(crate) async fn resolve(
    tx: &mut dyn Tx,
    tenant: TenantId,
    subject: &Subject,
) -> Result<ScopedSubject, AppError> {
    let found = match subject {
        Subject::User(user) => tx.members().find(tenant, user).await?,
        Subject::Group(id) => tx
            .groups()
            .get_for_update(tenant, *id)
            .await?
            .map(|g| g.record()),
        Subject::Org(org) => tx
            .tenants()
            .get(tenant)
            .await?
            .filter(|t| t.org == *org)
            .map(|_| SubjectRecord {
                tenant,
                subject: subject.clone(),
            }),
    };
    Ok(ScopedSubject::resolve(tenant, found)?)
}

/// The shared-with-me row of a grant: shared by its granter, at the time of the grant.
pub(crate) fn share_entry(grant: &Grant) -> ShareEntry {
    ShareEntry {
        tenant: grant.tenant,
        subject: grant.subject.clone(),
        node: grant.node,
        role: grant.role,
        shared_by: grant.granted_by.clone(),
        shared_at: grant.granted_at,
    }
}

/// Writes `grant` (new or with a new role) and its shared-with-me row.
pub(crate) async fn store_grant(tx: &mut dyn Tx, grant: &Grant, new: bool) -> Result<(), AppError> {
    if new {
        tx.permissions().insert(grant).await?;
    } else {
        tx.permissions()
            .set_role(grant.tenant, grant.id, grant.role)
            .await?;
    }
    tx.share_index().upsert(&share_entry(grant)).await
}

/// Deletes `grant` and its shared-with-me row.
pub(crate) async fn drop_grant(tx: &mut dyn Tx, grant: &Grant) -> Result<(), AppError> {
    tx.permissions().delete(grant.tenant, grant.id).await?;
    tx.share_index()
        .remove(grant.tenant, &grant.subject, grant.node)
        .await?;
    Ok(())
}

/// `permission.added` (a new grant or a new role; `previous` is the role it replaces) or
/// `permission.removed` for `grant` on `node`. Both kinds are always audited, so the audit log
/// gets the actor, subject, role and target too (task 4.6).
pub(crate) fn grant_event(
    kind: EventKind,
    actor: &rustdrive_domain::SubjectId,
    node: &Node,
    grant: &Grant,
    previous: Option<ShareRole>,
) -> NewEvent {
    let mut event = NewEvent::new(grant.tenant, kind, Some(actor.clone()))
        .node(node)
        .field("permission", grant.id.to_string())
        .field("subject_type", grant.subject.kind().as_str())
        .field("subject", grant.subject.id_text())
        .field("role", grant.role.as_str());
    if let Some(previous) = previous {
        event = event.field("previous_role", previous.as_str());
    }
    event
}
