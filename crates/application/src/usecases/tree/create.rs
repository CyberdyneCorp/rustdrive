//! Create a folder or a shortcut under a parent folder.

use rustdrive_domain::{
    Access, EventKind, NewEvent, NewNode, Node, NodeId, NodeKind, NodeName, Scope,
};

use super::{description, ensure_name_free, lock_node};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::enqueue_parents;
use crate::outbox::undo::RemoveCreated;
use crate::usecases::{Services, access, locks};

/// What [`create_node`] creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewKind {
    Folder,
    /// Points at `target`, which the caller must be able to read. It grants no access.
    Shortcut {
        target: NodeId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateNode {
    pub parent: NodeId,
    pub name: String,
    pub kind: NewKind,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateFolder {
    pub parent: NodeId,
    pub name: String,
}

/// Creates folder `name` in `parent`; see [`create_node`].
pub async fn create_folder(
    s: &Services,
    ctx: &RequestContext,
    cmd: CreateFolder,
) -> Result<Node, AppError> {
    let cmd = CreateNode {
        parent: cmd.parent,
        name: cmd.name,
        kind: NewKind::Folder,
        description: None,
    };
    create_node(s, ctx, cmd).await
}

/// Creates a folder or shortcut in `parent` and records `file.created`.
///
/// Fails with `not_found` if the caller cannot read the parent (or a shortcut's target),
/// `forbidden` without write access, `name_conflict` if a live sibling has the name,
/// `depth_limit` past the nesting limit.
pub async fn create_node(
    s: &Services,
    ctx: &RequestContext,
    cmd: CreateNode,
) -> Result<Node, AppError> {
    ctx.require_scope(Scope::Write)?;
    let name = NodeName::parse(cmd.name)?;
    let description = description(cmd.description)?;
    access::authorize_node(s, ctx, cmd.parent, Access::Write).await?;
    let kind = match cmd.kind {
        NewKind::Folder => NodeKind::Folder,
        NewKind::Shortcut { target } => {
            access::authorize_node(s, ctx, target, Access::Read).await?;
            NodeKind::Shortcut { target }
        }
    };

    let mut tx = s.uow.begin().await?;
    let parent = lock_node(tx.as_mut(), ctx.tenant, cmd.parent).await?;
    locks::ensure_writable(tx.as_mut(), ctx, parent.id, s.clock.now()).await?;
    ensure_name_free(tx.as_mut(), ctx.tenant, parent.id, &name, None).await?;
    let new = NewNode {
        id: NodeId::from_uuid(s.ids.next()),
        kind,
        name,
        created_by: ctx.subject.clone(),
        at: s.clock.now(),
    };
    let mut node = Node::child_of(&parent, new, s.settings.max_depth)?;
    node.description = description;
    tx.tree().insert(&node).await?;
    tx.events()
        .append(&created_event(ctx, &node, &parent))
        .await?;
    let pending = enqueue_parents(tx.as_mut(), std::slice::from_ref(&node)).await?;
    tx.commit().await?;
    let undo = RemoveCreated::new(ctx, vec![node.clone()], None);
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(node)
}

/// `file.created` for `node` in `parent`.
pub(super) fn created_event(ctx: &RequestContext, node: &Node, parent: &Node) -> NewEvent {
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::FileCreated,
        Some(ctx.subject.clone()),
    )
    .node(node)
    .field("kind", node.kind.as_str())
    .field("name", node.name.as_str())
    .field("parent", parent.id.to_string());
    match node.kind {
        NodeKind::Shortcut { target } => event.field("target", target.to_string()),
        _ => event,
    }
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
    async fn invalid_names_and_descriptions_are_rejected() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let err = create_folder(&world.services, &ctx, cmd(root.id, "a/b"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);

        let long = CreateNode {
            parent: root.id,
            name: "x".into(),
            kind: NewKind::Folder,
            description: Some("d".repeat(super::super::MAX_DESCRIPTION_BYTES + 1)),
        };
        let err = create_node(&world.services, &ctx, long).await.unwrap_err();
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
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 2);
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

    #[tokio::test]
    async fn creates_a_shortcut_to_a_readable_node_with_a_description() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        let target = create_folder(&world.services, &ctx, cmd(root.id, "Target"))
            .await
            .unwrap();

        let shortcut = create_node(
            &world.services,
            &ctx,
            CreateNode {
                parent: root.id,
                name: "Link".into(),
                kind: NewKind::Shortcut { target: target.id },
                description: Some("see there".into()),
            },
        )
        .await
        .unwrap();

        assert_eq!(shortcut.kind, NodeKind::Shortcut { target: target.id });
        assert_eq!(shortcut.description.as_deref(), Some("see there"));
        let events = world.uow.events_of(EventKind::FileCreated).await;
        assert_eq!(events[1].payload["kind"], "shortcut");
        assert_eq!(events[1].payload["target"], target.id.to_string());
    }

    #[tokio::test]
    async fn a_shortcut_to_an_unreadable_node_is_not_found() {
        let world = FakeWorld::new();
        let (_, alices) = world.personal_drive("alice").await;
        let (_, bobs) = world.personal_drive("bob").await;

        let err = create_node(
            &world.services,
            &world.ctx("bob"),
            CreateNode {
                parent: bobs.id,
                name: "Peek".into(),
                kind: NewKind::Shortcut { target: alices.id },
                description: None,
            },
        )
        .await
        .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(world.uow.events_of(EventKind::FileCreated).await.len(), 0);
    }
}
