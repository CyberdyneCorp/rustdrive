//! Create a folder under a parent folder.

use rustdrive_domain::{
    Access, DomainError, EventKind, NewEvent, NewNode, Node, NodeId, NodeKind, NodeName, Scope,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateFolder {
    pub parent: NodeId,
    pub name: String,
}

/// Creates folder `name` in `parent` and records `file.created`.
///
/// Fails with `not_found` if the caller cannot read the parent, `forbidden` without write
/// access, `name_conflict` if a live sibling has the name, `depth_limit` past the nesting limit.
pub async fn create_folder(
    s: &Services,
    ctx: &RequestContext,
    cmd: CreateFolder,
) -> Result<Node, AppError> {
    ctx.require_scope(Scope::Write)?;
    let name = NodeName::parse(cmd.name)?;
    access::authorize_node(s, ctx, cmd.parent, Access::Write).await?;

    let mut tx = s.uow.begin().await?;
    let parent = tx
        .tree()
        .get_for_update(ctx.tenant, cmd.parent)
        .await?
        .ok_or_else(AppError::not_found)?;
    if tx
        .tree()
        .find_child(ctx.tenant, parent.id, &name)
        .await?
        .is_some()
    {
        return Err(DomainError::NameConflict.into());
    }
    let new = NewNode {
        id: NodeId::from_uuid(s.ids.next()),
        kind: NodeKind::Folder,
        name,
        created_by: ctx.subject.clone(),
        at: s.clock.now(),
    };
    let node = Node::child_of(&parent, new, s.settings.max_depth)?;
    tx.tree().insert(&node).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::FileCreated,
        Some(ctx.subject.clone()),
    )
    .node(&node)
    .field("kind", node.kind.as_str())
    .field("name", node.name.as_str())
    .field("parent", parent.id.to_string());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::DepthLimit;

    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;

    fn cmd(parent: NodeId, name: &str) -> CreateFolder {
        CreateFolder {
            parent,
            name: name.to_owned(),
        }
    }

    #[tokio::test]
    async fn creates_a_folder_and_records_one_event() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");

        let node = create_folder(&world.services, &ctx, cmd(root.id, "Reports"))
            .await
            .unwrap();

        assert_eq!(node.parent, Some(root.id));
        assert_eq!((node.drive, node.depth), (drive.id, 1));
        assert!(node.is_folder());
        let state = world.uow.state().await;
        assert_eq!(state.tree.nodes.get(&node.id), Some(&node));
        let events = world.uow.events_of(EventKind::FileCreated).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].node, Some(node.id));
        assert_eq!(events[0].payload["name"], "Reports");
    }

    #[tokio::test]
    async fn duplicate_name_is_a_conflict_and_creates_nothing() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        create_folder(&world.services, &ctx, cmd(root.id, "Reports"))
            .await
            .unwrap();

        let err = create_folder(&world.services, &ctx, cmd(root.id, "Reports"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NameConflict);
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 1);
    }

    #[tokio::test]
    async fn caller_without_access_gets_not_found_and_a_recorded_denial() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mallory = world.ctx("mallory");

        let err = create_folder(&world.services, &mallory, cmd(root.id, "x"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 0);
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 1);
        assert!(denials[0].audited);
        assert_eq!(denials[0].payload["target"], root.id.to_string());
    }

    #[tokio::test]
    async fn read_only_caller_is_forbidden() {
        let world = FakeWorld::new();
        let (drive, root) = world.personal_drive("alice").await;
        world.authz.grant_drive("bob", drive.id, Access::Read);

        let err = create_folder(&world.services, &world.ctx("bob"), cmd(root.id, "x"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    #[tokio::test]
    async fn read_scope_alone_is_insufficient() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mut ctx = world.ctx("alice");
        ctx.scopes.remove(&Scope::Write);

        let err = create_folder(&world.services, &ctx, cmd(root.id, "x"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::InsufficientScope);
    }

    #[tokio::test]
    async fn invalid_names_are_rejected() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let err = create_folder(&world.services, &world.ctx("alice"), cmd(root.id, "a/b"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    #[tokio::test]
    async fn nesting_limit_is_enforced() {
        let mut world = FakeWorld::new();
        world.services.settings.max_depth = DepthLimit::new(2);
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let a = create_folder(&world.services, &ctx, cmd(root.id, "a"))
            .await
            .unwrap();
        let b = create_folder(&world.services, &ctx, cmd(a.id, "b"))
            .await
            .unwrap();

        let err = create_folder(&world.services, &ctx, cmd(b.id, "c"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::DepthLimit);
    }

    #[tokio::test]
    async fn a_failed_commit_leaves_no_folder_and_no_event() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        world.uow.fail_next_commit();

        let err = create_folder(&world.services, &world.ctx("alice"), cmd(root.id, "x"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Unavailable);
        let state = world.uow.state().await;
        assert!(state.tree.nodes.values().all(|n| n.name.as_str() != "x"));
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 0);
    }

    #[tokio::test]
    async fn another_tenants_folder_is_not_found() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let mut ctx = world.ctx("alice");
        ctx.tenant = world.other_tenant();

        let err = create_folder(&world.services, &ctx, cmd(root.id, "x"))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NotFound);
    }
}
