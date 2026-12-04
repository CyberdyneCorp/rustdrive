//! The relationships each phase-1 operation writes, and its compensation.

use std::collections::BTreeSet;

use rustdrive_domain::{DriveKind, DriveRole, EventKind, Relationship, RelationshipOp};

use super::*;
use crate::error::ErrorCode;
use crate::outbox::tuples::{drive_role, new_drive, parent_of};
use crate::ports::kms::KmsKeyId;
use crate::usecases::drives::{create_shared_drive, put_member, remove_member};
use crate::usecases::tenancy::Provisioner;
use crate::usecases::tree::{
    CopyNode, UpdateNode, copy_node, restore_node, trash_node, update_node,
};
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};

fn graph_set(world: &FakeWorld) -> BTreeSet<Relationship> {
    world.rebac.relationships().into_iter().collect()
}

#[tokio::test]
async fn a_move_rewrites_exactly_one_parent_relationship() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(&world, root.id, "a").await;
    let b = folder(&world, root.id, "b").await;
    let c = folder(&world, a.id, "c").await;
    let child = folder(&world, c.id, "child").await;
    let before = graph.written().len();

    let cmd = UpdateNode {
        parent: Some(b.id),
        ..UpdateNode::new(c.id)
    };
    let moved = update_node(&world.services, &world.ctx("alice"), cmd, |_| Ok(()))
        .await
        .unwrap()
        .node;

    let sent = graph.written();
    assert_eq!(sent.len(), before + 1, "one batch");
    let ops = sent[before].ops();
    assert_eq!(
        ops,
        [
            RelationshipOp::Delete(parent_of(&c).unwrap()),
            RelationshipOp::Write(parent_of(&moved).unwrap()),
        ]
    );
    assert_eq!(parents(&world, c.id), [parent_of(&moved).unwrap()]);
    assert_eq!(
        parents(&world, child.id),
        [parent_of(&child).unwrap()],
        "untouched"
    );
}

#[tokio::test]
async fn a_rename_writes_no_relationship() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(&world, root.id, "a").await;
    let before = graph.written().len();

    let cmd = UpdateNode {
        name: Some("b".into()),
        ..UpdateNode::new(a.id)
    };
    update_node(&world.services, &world.ctx("alice"), cmd, |_| Ok(()))
        .await
        .unwrap();

    assert_eq!(graph.written().len(), before);
}

#[tokio::test]
async fn a_copied_subtree_has_a_parent_for_every_copy_and_a_failed_copy_leaves_none() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(&world, root.id, "a").await;
    let b = folder(&world, a.id, "b").await;
    folder(&world, b.id, "c").await;
    let ctx = world.ctx("alice");
    let copy = |name: &str| CopyNode {
        source: a.id,
        parent: Some(root.id),
        name: Some(name.into()),
    };

    let copied = copy_node(&world.services, &ctx, copy("a2"))
        .await
        .unwrap()
        .node;

    let state = world.uow.state().await;
    assert_eq!(state.tree.nodes.len(), 7, "the root, a/b/c and its copy");
    for node in state.tree.nodes.values().filter(|n| !n.is_root()) {
        assert_eq!(parents(&world, node.id), [parent_of(node).unwrap()]);
    }
    assert_eq!(parents(&world, copied.id), [parent_of(&copied).unwrap()]);

    let nodes_before = world.uow.state().await.tree.nodes.len();
    graph.then(down());
    graph.then(down());
    let err = copy_node(&world.services, &ctx, copy("a3"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(world.uow.state().await.tree.nodes.len(), nodes_before);
}

#[tokio::test]
async fn an_uploaded_file_has_its_parent_and_a_new_version_writes_nothing() {
    let (world, graph) = world();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");

    let first = upload_bytes(&world, &ctx, root.id, "a.txt", b"one").await;
    assert_eq!(
        parents(&world, first.node.id),
        [parent_of(&first.node).unwrap()]
    );
    let sent = graph.written().len();

    let next = rustdrive_domain::UploadTarget::NewVersion {
        file: first.node.id,
    };
    let again = upload_to(&world, &ctx, next, b"two").await;
    assert_eq!(again.node.id, first.node.id);
    assert_eq!(graph.written().len(), sent);
}

#[tokio::test]
async fn a_failed_upload_leaves_no_file() {
    let (world, graph) = world();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");
    graph.then(down());
    graph.then(down());

    let target = crate::usecases::upload::target_from(Some(root.id), Some("a.txt".into()), None);
    let cmd = crate::usecases::upload::SimpleUpload {
        target: target.unwrap(),
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(b"x"))])),
    };
    let err = crate::usecases::upload::simple_upload(&world.services, &ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    assert!(
        state
            .tree
            .nodes
            .values()
            .all(|n| n.name.as_str() != "a.txt")
    );
    assert!(state.versions.versions.is_empty());
    assert!(state.blobs.blobs.values().all(|b| b.refcount == 0));
}

#[tokio::test]
async fn a_restore_to_the_root_rewrites_the_parent_and_a_failed_one_goes_back_to_the_trash() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");
    let a = folder(&world, root.id, "a").await;
    let f = folder(&world, a.id, "f").await;
    trash_node(&world.services, &ctx, f.id).await.unwrap();
    trash_node(&world.services, &ctx, a.id).await.unwrap();

    // `a` is in the trash, so `f` comes back at the root.
    graph.then(down());
    let err = restore_node(&world.services, &ctx, f.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    let back = &state.tree.nodes[&f.id];
    assert!(back.is_trashed(), "back in the trash");
    assert_eq!(back.parent, Some(root.id), "where the restore put it");
    assert_eq!(states(&world).await.last(), Some(&OutboxState::Pending));

    run_relay(&world, &graph).await;
    let at_root = rustdrive_domain::Node {
        parent: Some(root.id),
        ..f.clone()
    };
    assert_eq!(parents(&world, f.id), [parent_of(&at_root).unwrap()]);

    let restored = restore_node(&world.services, &ctx, f.id).await.unwrap();
    assert_eq!(restored.node.parent, Some(root.id));
    assert_eq!(
        parents(&world, f.id),
        [parent_of(&at_root).unwrap()],
        "unchanged"
    );
}

#[tokio::test]
async fn new_drives_have_their_organizer_and_root() {
    let (world, _) = world();
    let ctx = world.ctx("olga");

    let team = create_shared_drive(&world.services, &ctx, "Team".into())
        .await
        .unwrap()
        .drive;
    let personal = Provisioner::new(&world.services, KmsKeyId("fake-master".into()))
        .ensure_personal_drive(world.tenant(), &user("olga"))
        .await
        .unwrap();

    assert!(matches!(personal.kind, DriveKind::Personal { .. }));
    let mut expected: BTreeSet<Relationship> = new_drive(&team).unwrap().into_iter().collect();
    expected.extend(new_drive(&personal).unwrap());
    assert_eq!(graph_set(&world), expected);
}

#[tokio::test]
async fn a_drive_whose_organizer_was_not_delivered_stays_for_the_relay() {
    let (world, graph) = world();
    graph.then(down());

    let err = create_shared_drive(&world.services, &world.ctx("olga"), "Team".into()).await;

    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
    let drive = world
        .uow
        .state()
        .await
        .drives
        .drives
        .values()
        .next()
        .cloned();
    let drive = drive.expect("the drive stays");
    run_relay(&world, &graph).await;
    let expected: BTreeSet<Relationship> = new_drive(&drive).unwrap().into_iter().collect();
    assert_eq!(graph_set(&world), expected);
}

#[tokio::test]
async fn membership_changes_follow_the_member_and_root_editor_rule() {
    let (world, graph) = world();
    let (team, _) = world.shared_drive("Team", "olga").await;
    let olga = world.ctx("olga");
    let bob = user("bob");
    let member = |role| drive_role(&team, &bob, role).unwrap();

    put_member(
        &world.services,
        &olga,
        team.id,
        bob.clone(),
        DriveRole::Member,
    )
    .await
    .unwrap();
    assert_eq!(
        graph_set(&world),
        member(DriveRole::Member).into_iter().collect()
    );

    put_member(
        &world.services,
        &olga,
        team.id,
        bob.clone(),
        DriveRole::Organizer,
    )
    .await
    .unwrap();
    assert_eq!(
        graph_set(&world),
        member(DriveRole::Organizer).into_iter().collect()
    );

    graph.then(down());
    graph.then(down());
    let err = remove_member(&world.services, &olga, team.id, &bob).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
    let rows = world.uow.state().await.drives.members;
    assert_eq!(
        rows[&(team.id, bob.clone())].role,
        DriveRole::Organizer,
        "restored"
    );
    let restored = world.uow.events_of(EventKind::DriveMemberAdded).await;
    assert_eq!(restored.last().unwrap().payload["reason"], "compensated");

    remove_member(&world.services, &olga, team.id, &bob)
        .await
        .unwrap();
    run_relay(&world, &graph).await;
    assert!(graph_set(&world).is_empty());
}
