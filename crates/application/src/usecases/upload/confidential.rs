//! The confidential flag of a folder: uploads below it get random keys and never dedup.

use rustdrive_domain::{Access, EventKind, NewEvent, Node, NodeId, Scope};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::usecases::{Services, access};

/// Marks `folder` confidential or not. Needs manage access: a member who can write the folder
/// gets `forbidden`, a caller who cannot read it `not_found`. The change is audited. Content
/// already stored keeps its keys; only new uploads follow the flag.
pub async fn set_confidential(
    s: &Services,
    ctx: &RequestContext,
    folder: NodeId,
    confidential: bool,
) -> Result<Node, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, folder, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let mut node = tx
        .tree()
        .get_for_update(ctx.tenant, folder)
        .await?
        .ok_or_else(AppError::not_found)?;
    if !node.is_folder() {
        return Err(AppError::invalid("only folders can be confidential"));
    }
    if node.confidential == confidential {
        return Ok(node);
    }
    node.confidential = confidential;
    node.touch(s.clock.now());
    tx.tree().update(&node).await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::FileUpdated,
        Some(ctx.subject.clone()),
    )
    .node(&node)
    .change("confidential", !confidential, confidential)
    .audited();
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(node)
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::DriveRole;

    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeWorld;
    use crate::usecases::tree::{CreateFolder, create_folder};

    async fn folder(world: &FakeWorld, parent: NodeId, by: &str) -> Node {
        let cmd = CreateFolder {
            parent,
            name: "Secret".into(),
        };
        create_folder(&world.services, &world.ctx(by), cmd)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_organizer_sets_the_flag_and_the_change_is_audited() {
        let world = FakeWorld::new();
        let (_, root) = world.shared_drive("Team", "olga").await;
        let secret = folder(&world, root.id, "olga").await;

        let node = set_confidential(&world.services, &world.ctx("olga"), secret.id, true)
            .await
            .unwrap();

        assert!(node.confidential);
        assert_eq!(node.revision, secret.revision + 1);
        let events = world.uow.events_of(EventKind::FileUpdated).await;
        assert_eq!(events.len(), 1);
        assert!(events[0].audited);
        assert_eq!(events[0].payload["confidential"]["new"], true);

        // Setting it again changes nothing.
        set_confidential(&world.services, &world.ctx("olga"), secret.id, true)
            .await
            .unwrap();
        assert_eq!(world.uow.events_of(EventKind::FileUpdated).await.len(), 1);
    }

    #[tokio::test]
    async fn a_member_who_can_write_is_forbidden_and_an_outsider_gets_not_found() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "olga").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let secret = folder(&world, root.id, "bob").await;

        let err = set_confidential(&world.services, &world.ctx("bob"), secret.id, true)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = set_confidential(&world.services, &world.ctx("mallory"), secret.id, true)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);

        let state = world.uow.state().await;
        assert!(!state.tree.nodes[&secret.id].confidential);
        assert_eq!(world.uow.events_of(EventKind::FileUpdated).await.len(), 0);
        assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 2);
    }

    #[tokio::test]
    async fn files_cannot_be_confidential() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let ctx = world.ctx("alice");
        crate::usecases::upload::testing::provision_keys(&world).await;
        let file = crate::usecases::upload::testing::upload_bytes(&world, &ctx, root.id, "a", b"x")
            .await
            .node;
        let err = set_confidential(&world.services, &ctx, file.id, true)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }
}
