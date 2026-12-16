//! Placing, adding to, listing and lifting holds (retention task 2.3), over the fakes.

use rustdrive_domain::{
    Access, EventKind, HoldId, HoldTarget, MAX_HOLD_TARGETS, Node, Permission, Scope, SubjectId,
};
use serde_json::json;

use super::*;
use crate::fakes::FakeWorld;
use crate::usecases::tree::delete_node;
use crate::usecases::tree::testing::{file, folder, seed_children, stored};

fn place(targets: Vec<HoldOn>) -> PlaceHold {
    PlaceHold {
        name: "  Case 7 ".into(),
        reason: "litigation".into(),
        targets,
    }
}

async fn placed(world: &FakeWorld, targets: Vec<HoldOn>) -> HoldChange {
    let admin = world.admin_ctx("counsel");
    place_hold(&world.services, &admin, place(targets))
        .await
        .unwrap()
}

fn lift(id: HoldId, confirm_name: &str) -> LiftHold {
    LiftHold {
        id,
        reason: "settled".into(),
        confirm_name: confirm_name.into(),
    }
}

async fn hold_events(world: &FakeWorld) -> usize {
    let mut n = 0;
    for kind in [
        EventKind::LegalHoldPlaced,
        EventKind::LegalHoldChanged,
        EventKind::LegalHoldReleased,
    ] {
        n += world.uow.events_of(kind).await.len();
    }
    n
}

#[tokio::test]
async fn a_hold_is_on_files_folders_drives_and_users() {
    let world = FakeWorld::new();
    let (mine, root) = world.personal_drive("alice").await;
    let (team, team_root) = world.shared_drive("Team", "olga").await;
    let docs = folder(&world, "alice", root.id, "docs").await;
    let (doc, _) = file(&world, &root, "doc.pdf", 1).await;
    world.join("alice").await;
    let targets = vec![
        HoldOn::Node(doc.id),
        HoldOn::Node(docs.id),
        HoldOn::Node(root.id),
        // The same drive, named twice.
        HoldOn::Drive(mine.id),
        HoldOn::Drive(team.id),
        HoldOn::User(SubjectId::new("alice")),
        HoldOn::Node(doc.id),
    ];

    let change = placed(&world, targets).await;

    let mut added = change.added.clone();
    added.sort();
    let mut expected = vec![
        HoldTarget::File(doc.id),
        HoldTarget::Folder(docs.id),
        HoldTarget::Drive(root.id),
        HoldTarget::Drive(team_root.id),
        HoldTarget::User(SubjectId::new("alice")),
    ];
    expected.sort();
    assert_eq!(added, expected);
    assert_eq!((change.hold.targets, change.hold.derived), (5, 0));
    assert_eq!(change.hold.hold.name, "Case 7");
    assert!(change.hold.hold.is_active());
    assert_eq!(change.partly_deleted, vec![]);
    let events = world.uow.events_of(EventKind::LegalHoldPlaced).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].actor, Some(SubjectId::new("counsel")));
    let payload = &events[0].payload;
    assert_eq!(payload["hold"], change.hold.hold.id.to_string());
    assert_eq!(payload["name"], "Case 7");
    assert_eq!(payload["reason"], "litigation");
    let listed = payload["targets"].as_array().unwrap();
    assert_eq!(listed.len(), 5);
    assert!(listed.contains(&json!({ "kind": "user", "id": "alice" })));
    assert!(listed.contains(&json!({ "kind": "file", "id": doc.id.to_string() })));
}

/// A tenant admin without the permission, as the role alone gives it, and a caller without the
/// admin scope: 403 for every use case, nothing changed, the missing permission recorded.
#[tokio::test]
async fn an_admin_without_the_permission_is_denied_everything() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let id = placed(&world, vec![HoldOn::Node(root.id)])
        .await
        .hold
        .hold
        .id;
    let mut admin = world.admin_ctx("root");
    admin.permissions = crate::auth::roles::permissions_for(&admin.roles);
    assert!(admin.permissions.contains(&Permission::AdminRetention));
    let mut unscoped = world.admin_ctx("counsel");
    unscoped.scopes.remove(&Scope::Admin);
    let before = format!("{:?}", world.uow.state().await.retention);
    let s = &world.services;
    let page = PageRequest::first(10);

    for (ctx, expected, denials) in [
        (&admin, ErrorCode::Forbidden, 6),
        (&unscoped, ErrorCode::InsufficientScope, 6),
    ] {
        let more = vec![HoldOn::Node(root.id)];
        let outcomes = [
            place_hold(s, ctx, place(more.clone())).await.err(),
            add_targets(s, ctx, id, more).await.err(),
            lift_hold(s, ctx, lift(id, "Case 7")).await.err(),
            list_holds(s, ctx, false, &page).await.err(),
            get_hold(s, ctx, id).await.err(),
            list_targets(s, ctx, id, &page).await.err(),
        ];
        for outcome in outcomes {
            assert_eq!(outcome.map(|e| e.code()), Some(expected));
        }
        let recorded = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(recorded.len(), denials);
        assert!(recorded.iter().all(|e| e.audited
            && e.actor == Some(SubjectId::new("root"))
            && e.payload["needed"] == "drive.admin.legal_hold"));
    }
    assert_eq!(format!("{:?}", world.uow.state().await.retention), before);
    assert_eq!(hold_events(&world).await, 1);
}

/// R9: the person who places a hold reads nothing more than before.
#[tokio::test]
async fn placing_a_hold_gives_no_access_to_the_content() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let (doc, _) = file(&world, &root, "secret plan.pdf", 1).await;
    let counsel = world.admin_ctx("counsel");
    let s = &world.services;
    let access = || s.authz.node_access(&counsel, doc.id);
    let before = access().await.unwrap();
    assert!(before.is_none_or(|a| !a.allows(Access::Read)));

    let id = placed(&world, vec![HoldOn::Node(doc.id)])
        .await
        .hold
        .hold
        .id;

    assert_eq!(access().await.unwrap(), before);
    let read = crate::usecases::tree::get_node(s, &counsel, doc.id).await;
    assert_eq!(read.unwrap_err().code(), ErrorCode::NotFound);
    let page = PageRequest::first(10);
    let targets = list_targets(s, &counsel, id, &page).await.unwrap();
    assert_eq!(targets.items[0].target, HoldTarget::File(doc.id));
    let events = world.uow.events_of(EventKind::LegalHoldPlaced).await;
    let shown = format!("{targets:?}{:?}", events[0].payload);
    assert!(!shown.contains("secret"), "IDs only: {shown}");
}

#[tokio::test]
async fn targets_the_tenant_does_not_have_are_refused_and_nothing_is_placed() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let (doc, _) = file(&world, &root, "doc.pdf", 1).await;
    let shortcut = crate::usecases::tree::CreateNode {
        parent: root.id,
        name: "link".into(),
        kind: crate::usecases::tree::NewKind::Shortcut { target: doc.id },
        description: None,
    };
    let alice = world.ctx("alice");
    let shortcut = crate::usecases::tree::create_node(&world.services, &alice, shortcut)
        .await
        .unwrap();
    let mut other = world.admin_ctx("counsel");
    other.tenant = world.other_tenant();
    let admin = world.admin_ctx("counsel");
    let drive = HoldOn::Drive(DriveId::from_uuid(uuid::Uuid::from_u128(0xDEAD)));
    let node = HoldOn::Node(doc.id);
    let nobody = HoldOn::User(SubjectId::new("nobody"));
    for (ctx, targets, expected) in [
        (&other, vec![node.clone()], ErrorCode::NotFound),
        (&admin, vec![node.clone(), drive], ErrorCode::NotFound),
        (
            &admin,
            vec![node.clone(), nobody],
            ErrorCode::InvalidSubject,
        ),
        (
            &admin,
            vec![node.clone(), HoldOn::Node(shortcut.id)],
            ErrorCode::InvalidRequest,
        ),
        (&admin, vec![], ErrorCode::InvalidRequest),
    ] {
        let err = place_hold(&world.services, ctx, place(targets)).await;
        assert_eq!(err.unwrap_err().code(), expected);
    }
    for (name, reason) in [(" ", "reason"), ("name", "")] {
        let cmd = PlaceHold {
            name: name.into(),
            reason: reason.into(),
            targets: vec![node.clone()],
        };
        let err = place_hold(&world.services, &admin, cmd).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }
    assert!(world.uow.state().await.retention.holds.is_empty());
    assert_eq!(hold_events(&world).await, 0);
}

/// 1000 targets a person put there; those a move added do not count.
#[tokio::test]
async fn a_hold_takes_at_most_a_thousand_targets() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let nodes = seed_children(&world, &root, MAX_HOLD_TARGETS + 1).await;
    let all: Vec<HoldOn> = nodes.iter().map(|n| HoldOn::Node(n.id)).collect();
    let admin = world.admin_ctx("counsel");
    let s = &world.services;

    let err = place_hold(s, &admin, place(all.clone())).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert!(world.uow.state().await.retention.holds.is_empty());

    let change = placed(&world, all[..MAX_HOLD_TARGETS].to_vec()).await;
    assert_eq!(change.hold.targets, 1000);
    let id = change.hold.hold.id;
    let err = add_targets(s, &admin, id, all[MAX_HOLD_TARGETS..].to_vec()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
    let again = add_targets(s, &admin, id, all[..1].to_vec()).await.unwrap();
    assert_eq!((again.added.len(), again.hold.targets), (0, 1000));
    assert_eq!(hold_events(&world).await, 1, "nothing changed since");
}

async fn delete(world: &FakeWorld, node: &Node) -> Option<ErrorCode> {
    let alice = world.ctx("alice");
    let deleted = delete_node(&world.services, &alice, node.id).await;
    deleted.err().map(|e| e.code())
}

#[tokio::test]
async fn two_overlapping_holds_keep_until_both_are_lifted() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let docs = folder(&world, "alice", root.id, "docs").await;
    let (doc, _) = file(&world, &docs, "doc.pdf", 1).await;
    let admin = world.admin_ctx("counsel");
    let on_folder = placed(&world, vec![HoldOn::Node(docs.id)]).await;
    let on_file = placed(&world, vec![HoldOn::Node(doc.id)]).await;
    for hold in [on_folder, on_file] {
        assert_eq!(delete(&world, &doc).await, Some(ErrorCode::Retained));
        let id = hold.hold.hold.id;
        lift_hold(&world.services, &admin, lift(id, "Case 7"))
            .await
            .unwrap();
    }
    assert_eq!(delete(&world, &doc).await, None);
    assert!(stored(&world, doc.id).await.is_none());
}

#[tokio::test]
async fn lifting_needs_the_reason_and_the_name_and_happens_once() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let admin = world.admin_ctx("counsel");
    let s = &world.services;
    let id = placed(&world, vec![HoldOn::Node(root.id)])
        .await
        .hold
        .hold
        .id;
    let no_reason = LiftHold {
        reason: "  ".into(),
        ..lift(id, "Case 7")
    };
    let unknown = HoldId::from_uuid(uuid::Uuid::from_u128(0xDEAD));
    let mut other = world.admin_ctx("counsel");
    other.tenant = world.other_tenant();
    for (ctx, cmd, expected) in [
        (&admin, no_reason, ErrorCode::InvalidRequest),
        (&admin, lift(id, "case 7"), ErrorCode::InvalidRequest),
        (&admin, lift(id, ""), ErrorCode::InvalidRequest),
        (&admin, lift(unknown, "Case 7"), ErrorCode::NotFound),
        (&other, lift(id, "Case 7"), ErrorCode::NotFound),
    ] {
        let err = lift_hold(s, ctx, cmd).await.unwrap_err();
        assert_eq!(err.code(), expected);
    }
    assert!(get_hold(s, &admin, id).await.unwrap().hold.is_active());

    let lifted = lift_hold(s, &admin, lift(id, "Case 7")).await.unwrap();

    assert_eq!((lifted.targets, lifted.derived), (1, 0));
    let release = lifted.hold.release.unwrap();
    assert_eq!(release.reason, "settled");
    assert_eq!(release.by, SubjectId::new("counsel"));
    let events = world.uow.events_of(EventKind::LegalHoldReleased).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["reason"], "settled");
    let again = lift_hold(s, &admin, lift(id, "Case 7")).await.unwrap_err();
    assert_eq!(again.code(), ErrorCode::Conflict);
    let more = add_targets(s, &admin, id, vec![HoldOn::Node(root.id)]).await;
    assert_eq!(more.unwrap_err().code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn holds_and_their_targets_are_listed_with_what_was_added_later() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let nodes = seed_children(&world, &root, 3).await;
    let admin = world.admin_ctx("counsel");
    let s = &world.services;
    let first = placed(&world, vec![HoldOn::Node(nodes[0].id)]).await;
    let first = first.hold.hold.id;
    world.clock.advance(std::time::Duration::from_secs(60));
    let second = placed(&world, vec![HoldOn::Node(nodes[1].id)]).await;
    let second = second.hold.hold.id;

    let more = vec![HoldOn::Node(nodes[0].id), HoldOn::Node(nodes[2].id)];
    let change = add_targets(s, &admin, first, more).await.unwrap();

    assert_eq!(change.added, vec![HoldTarget::Folder(nodes[2].id)]);
    let events = world.uow.events_of(EventKind::LegalHoldChanged).await;
    let added = json!([{ "kind": "folder", "id": nodes[2].id.to_string() }]);
    assert_eq!(events[0].payload["added"], added);
    assert_eq!(events[0].actor, Some(SubjectId::new("counsel")));
    let page = PageRequest::first(10);
    let targets = list_targets(s, &admin, first, &page).await.unwrap();
    let on: Vec<_> = targets
        .items
        .iter()
        .filter_map(|t| t.target.node())
        .collect();
    assert_eq!(on, vec![nodes[0].id, nodes[2].id]);
    lift_hold(s, &admin, lift(second, "Case 7")).await.unwrap();
    for (active_only, expected) in [(false, vec![second, first]), (true, vec![first])] {
        let holds = list_holds(s, &admin, active_only, &page).await.unwrap();
        let ids: Vec<HoldId> = holds.items.iter().map(|h| h.hold.id).collect();
        assert_eq!(ids, expected);
    }
    let unknown = HoldId::from_uuid(uuid::Uuid::from_u128(0xDEAD));
    let missing = list_targets(s, &admin, unknown, &page).await.unwrap_err();
    assert_eq!(missing.code(), ErrorCode::NotFound);
}
