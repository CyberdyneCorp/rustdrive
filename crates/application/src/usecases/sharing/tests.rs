//! Sharing use cases over the fakes.
//!
//! Who can read what is decided by `RebacAuthz` over the fake graph that mirrors the database
//! (grants and group memberships included), so these tests pick [`TestAuthz::Rebac`]. What the
//! use cases deliver is checked on `world.rebac`, which receives only their writes; the
//! move-out-of-a-shared-folder test decides over that graph alone.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{
    Access, DriveRole, EventKind, GroupId, Node, NodeId, ObjectRef, OrgId, PermissionId,
    Relationship, ShareRole, Subject, SubjectId, SubjectKind, TenantId,
};

use super::grants::{self, NewGrant};
use super::groups;
use super::shared_with_me::shared_with_me;
use super::transfer::{Transfer, transfer_ownership};
use super::tuples::grant_tuple;
use crate::authz::RebacAuthz;
use crate::context::RequestContext;
use crate::error::ErrorCode;
use crate::fakes::{FakeUnitOfWork, FakeWorld, TestAuthz};
use crate::outbox::tuples::{enqueue, new_drive, parent_of, writes};
use crate::ports::page::PageRequest;
use crate::ports::{AuthzPort, OutboxId, OutboxState, ShareEntry};
use crate::uow::UnitOfWork;
use crate::usecases::tree::{CreateFolder, UpdateNode, create_folder, trash_node, update_node};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

fn world() -> FakeWorld {
    FakeWorld::with_authz(TestAuthz::Rebac)
}

fn user(who: &str) -> Subject {
    Subject::User(SubjectId::new(who))
}

async fn folder(world: &FakeWorld, who: &str, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.to_owned(),
    };
    create_folder(&world.services, &world.ctx(who), cmd)
        .await
        .unwrap()
}

async fn share(
    world: &FakeWorld,
    by: &str,
    node: NodeId,
    subject: Subject,
    role: ShareRole,
) -> Result<rustdrive_domain::Grant, crate::AppError> {
    let cmd = NewGrant {
        node,
        subject,
        role,
    };
    grants::grant(&world.services, &world.ctx(by), cmd).await
}

async fn level(world: &FakeWorld, ctx: &RequestContext, node: NodeId) -> Option<Access> {
    world.services.authz.node_access(ctx, node).await.unwrap()
}

/// Alice's personal drive with folder `A`; bob and carol are users of the tenant.
async fn alice_with_folder(world: &FakeWorld) -> (Node, Node) {
    for who in ["alice", "bob", "carol"] {
        world.join(who).await;
    }
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(world, "alice", root.id, "A").await;
    (root, a)
}

fn page() -> PageRequest {
    PageRequest::first(100)
}

#[tokio::test]
async fn an_editor_grant_lets_the_grantee_upload_at_once_and_is_recorded() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let bob = world.ctx("bob");
    assert_eq!(level(&world, &bob, a.id).await, None);

    let grant = share(&world, "alice", a.id, user("bob"), ShareRole::Editor)
        .await
        .unwrap();

    assert_eq!(grant.role, ShareRole::Editor);
    assert_eq!(grant.granted_by, SubjectId::new("alice"));
    assert!(world.rebac.contains(&grant_tuple(&grant, a.kind).unwrap()));
    folder(&world, "bob", a.id, "from bob").await;
    let events = world.uow.events_of(EventKind::PermissionAdded).await;
    let event = &events[0];
    assert!(event.audited, "every grant is audited");
    assert_eq!(event.node, Some(a.id));
    assert_eq!(event.actor, Some(SubjectId::new("alice")));
    assert_eq!(event.payload["subject"], "bob");
    assert_eq!(event.payload["subject_type"], "user");
    assert_eq!(event.payload["role"], "editor");
    let state = world.uow.state().await;
    let entry = state.share_index.entries.values().next().unwrap();
    assert_eq!((entry.node, entry.role), (a.id, ShareRole::Editor));
}

#[tokio::test]
async fn every_member_of_a_group_reads_what_the_group_was_granted() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let admin = world.admin_ctx("root");
    let group = groups::create_group(&world.services, &admin, "Finance")
        .await
        .unwrap()
        .group;
    groups::add_member(&world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    let file = folder(&world, "alice", a.id, "report").await;

    share(
        &world,
        "alice",
        file.id,
        Subject::Group(group.id),
        ShareRole::Viewer,
    )
    .await
    .unwrap();

    assert_eq!(
        level(&world, &world.ctx("bob"), file.id).await,
        Some(Access::Read)
    );
    assert_eq!(level(&world, &world.ctx("carol"), file.id).await, None);
    groups::add_member(&world.services, &admin, group.id, SubjectId::new("carol"))
        .await
        .unwrap();
    assert_eq!(
        level(&world, &world.ctx("carol"), file.id).await,
        Some(Access::Read)
    );
}

#[tokio::test]
async fn a_grantee_without_manage_cannot_share_and_nothing_is_written() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    share(&world, "alice", a.id, user("bob"), ShareRole::Editor)
        .await
        .unwrap();
    let written = world.rebac.relationships().len();

    let err = share(&world, "bob", a.id, user("carol"), ShareRole::Viewer)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = share(&world, "carol", a.id, user("carol"), ShareRole::Owner)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "carol cannot read A");
    assert_eq!(world.rebac.relationships().len(), written);
    assert_eq!(world.uow.state().await.permissions.grants.len(), 1);
}

#[tokio::test]
async fn subjects_hold_only_the_roles_of_their_kind() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let tenant = world.uow.state().await.tenants.tenants[&world.tenant()].clone();
    let org = Subject::Org(tenant.org.clone());
    let err = share(&world, "alice", a.id, org.clone(), ShareRole::Editor)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRoleForSubject);
    assert!(err.detail().contains("viewer"), "{}", err.detail());
    share(&world, "alice", a.id, org, ShareRole::Viewer)
        .await
        .unwrap();

    let admin = world.admin_ctx("root");
    let group = groups::create_group(&world.services, &admin, "G")
        .await
        .unwrap()
        .group;
    let err = share(
        &world,
        "alice",
        a.id,
        Subject::Group(group.id),
        ShareRole::Owner,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRoleForSubject);
}

/// Task 2.6 at the use-case level: a subject that the tenant does not know, including a user,
/// group or organization of another tenant, is 422 and nothing reaches the graph.
#[tokio::test]
async fn subjects_outside_the_tenant_are_invalid() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let calls = world.rebac.calls();
    let unknown_group = Subject::Group(GroupId::from_uuid(uuid::Uuid::from_u128(77)));
    for subject in [
        user("stranger"),
        unknown_group,
        Subject::Org(OrgId::new("another-org")),
    ] {
        let err = share(&world, "alice", a.id, subject, ShareRole::Viewer)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidSubject);
    }
    assert_eq!(world.rebac.calls(), calls);
    let err = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer).await;
    err.unwrap();
    let again = share(&world, "alice", a.id, user("bob"), ShareRole::Editor)
        .await
        .unwrap_err();
    assert_eq!(again.code(), ErrorCode::Conflict, "change the role instead");
}

#[tokio::test]
async fn a_listing_shows_direct_grants_then_inherited_ones_with_their_source() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let b = folder(&world, "alice", a.id, "B").await;
    let f = folder(&world, "alice", b.id, "F").await;
    share(&world, "alice", a.id, user("bob"), ShareRole::Editor)
        .await
        .unwrap();
    share(&world, "alice", f.id, user("carol"), ShareRole::Viewer)
        .await
        .unwrap();

    let listed = grants::list(&world.services, &world.ctx("carol"), f.id, &page())
        .await
        .unwrap();

    let rows: Vec<(String, ShareRole, Option<NodeId>)> = listed
        .items
        .iter()
        .map(|l| (l.grant.subject.id_text(), l.grant.role, l.inherited_from))
        .collect();
    assert_eq!(
        rows,
        [
            ("carol".into(), ShareRole::Viewer, None),
            ("bob".into(), ShareRole::Editor, Some(a.id)),
        ]
    );
    let first = grants::list(
        &world.services,
        &world.ctx("carol"),
        f.id,
        &PageRequest::first(1),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 1);
    let rest = PageRequest::after(first.next.unwrap(), 1);
    let second = grants::list(&world.services, &world.ctx("carol"), f.id, &rest)
        .await
        .unwrap();
    assert_eq!(second.items[0].inherited_from, Some(a.id));
    assert!(second.next.is_none());
}

#[tokio::test]
async fn a_revocation_ends_the_access_and_is_recorded() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let grant = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    let bob = world.ctx("bob");
    assert_eq!(level(&world, &bob, a.id).await, Some(Access::Read));

    grants::revoke(&world.services, &world.ctx("alice"), a.id, grant.id)
        .await
        .unwrap();

    assert_eq!(level(&world, &bob, a.id).await, None, "404 for bob");
    assert!(!world.rebac.contains(&grant_tuple(&grant, a.kind).unwrap()));
    let state = world.uow.state().await;
    assert!(state.permissions.grants.is_empty());
    assert!(state.share_index.entries.is_empty());
    let removed = world.uow.events_of(EventKind::PermissionRemoved).await;
    assert_eq!(removed.len(), 1);
    assert!(removed[0].audited);
    assert_eq!(removed[0].payload["subject"], "bob");
    let err = grants::revoke(&world.services, &world.ctx("alice"), a.id, grant.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn an_inherited_grant_is_changed_where_it_was_made() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let f = folder(&world, "alice", a.id, "F").await;
    let grant = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    let alice = world.ctx("alice");

    let err = grants::revoke(&world.services, &alice, f.id, grant.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert!(err.detail().contains(&a.id.to_string()), "{}", err.detail());
    let err = grants::change_role(&world.services, &alice, f.id, grant.id, ShareRole::Editor)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    let changed = grants::change_role(&world.services, &alice, a.id, grant.id, ShareRole::Editor)
        .await
        .unwrap();
    assert_eq!(changed.role, ShareRole::Editor);
    assert_eq!(
        level(&world, &world.ctx("bob"), f.id).await,
        Some(Access::Write)
    );
    let events = world.uow.events_of(EventKind::PermissionAdded).await;
    assert_eq!(events.last().unwrap().payload["previous_role"], "viewer");
}

#[tokio::test]
async fn the_last_owner_grant_cannot_be_downgraded_or_revoked() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let bob_owner = share(&world, "alice", a.id, user("bob"), ShareRole::Owner)
        .await
        .unwrap();
    let bob = world.ctx("bob");

    let err = grants::change_role(&world.services, &bob, a.id, bob_owner.id, ShareRole::Editor)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LastOwner);
    let err = grants::revoke(&world.services, &bob, a.id, bob_owner.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::LastOwner);
    assert_eq!(
        world.uow.state().await.permissions.grants[&(world.tenant(), bob_owner.id)].role,
        ShareRole::Owner,
        "kept"
    );

    share(&world, "bob", a.id, user("carol"), ShareRole::Owner)
        .await
        .unwrap();
    grants::change_role(&world.services, &bob, a.id, bob_owner.id, ShareRole::Editor)
        .await
        .unwrap();
}

/// The drive's owner owns every node of the drive through it, so they may remove the only
/// owner grant someone else holds; they are never locked out of their own node.
#[tokio::test]
async fn the_drive_owner_may_revoke_the_only_owner_grant_of_another_user() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let bob_owner = share(&world, "alice", a.id, user("bob"), ShareRole::Owner)
        .await
        .unwrap();
    let alice = world.ctx("alice");

    grants::change_role(
        &world.services,
        &alice,
        a.id,
        bob_owner.id,
        ShareRole::Editor,
    )
    .await
    .unwrap();
    grants::revoke(&world.services, &alice, a.id, bob_owner.id)
        .await
        .unwrap();

    assert_eq!(level(&world, &world.ctx("bob"), a.id).await, None);
    assert_eq!(level(&world, &alice, a.id).await, Some(Access::Manage));
}

#[tokio::test]
async fn owner_grants_in_a_shared_drive_have_no_last_owner_rule() {
    let world = world();
    world.join("bob").await;
    let (_, root) = world.shared_drive("Team", "olga").await;
    let a = folder(&world, "olga", root.id, "A").await;
    let owner = share(&world, "olga", a.id, user("bob"), ShareRole::Owner)
        .await
        .unwrap();
    grants::revoke(&world.services, &world.ctx("olga"), a.id, owner.id)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_transfer_makes_the_new_owner_and_keeps_the_previous_one_as_editor() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let f = folder(&world, "alice", a.id, "F").await;
    let cmd = |by: &str| Transfer {
        node: f.id,
        new_owner: SubjectId::new(by),
        previous_owner_role: None,
    };

    let owner = transfer_ownership(&world.services, &world.ctx("alice"), cmd("bob"))
        .await
        .unwrap();

    assert_eq!(
        (owner.subject.clone(), owner.role),
        (user("bob"), ShareRole::Owner)
    );
    let listed = grants::list(&world.services, &world.ctx("bob"), f.id, &page())
        .await
        .unwrap();
    let roles: Vec<(String, ShareRole)> = listed
        .items
        .iter()
        .map(|l| (l.grant.subject.id_text(), l.grant.role))
        .collect();
    assert!(
        roles.contains(&("bob".into(), ShareRole::Owner)),
        "{roles:?}"
    );
    assert!(
        roles.contains(&("alice".into(), ShareRole::Editor)),
        "{roles:?}"
    );
    assert_eq!(
        level(&world, &world.ctx("bob"), f.id).await,
        Some(Access::Manage)
    );
    let transfers = world.uow.events_of(EventKind::PermissionAdded).await;
    assert!(transfers.iter().all(|e| e.payload["transfer"] == true));
    assert_eq!(
        level(&world, &world.ctx("alice"), f.id).await,
        Some(Access::Manage),
        "the drive's owner owns the node through the drive"
    );

    share(&world, "bob", f.id, user("carol"), ShareRole::Editor)
        .await
        .unwrap();
    let err = transfer_ownership(&world.services, &world.ctx("carol"), cmd("carol"))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Forbidden,
        "an editor cannot transfer"
    );
}

/// A user who owns a node by a grant in someone else's drive really drops to the kept role.
#[tokio::test]
async fn a_grantee_owner_who_transfers_keeps_only_the_lesser_role() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    share(&world, "alice", a.id, user("bob"), ShareRole::Owner)
        .await
        .unwrap();
    let to = |who: &str| Transfer {
        node: a.id,
        new_owner: SubjectId::new(who),
        previous_owner_role: None,
    };

    transfer_ownership(&world.services, &world.ctx("bob"), to("carol"))
        .await
        .unwrap();

    let bob = world.ctx("bob");
    assert_eq!(level(&world, &bob, a.id).await, Some(Access::Write));
    assert_eq!(
        level(&world, &world.ctx("carol"), a.id).await,
        Some(Access::Manage)
    );
    let err = transfer_ownership(&world.services, &bob, to("alice"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden, "an editor now");
}

/// A side of a transfer that changes nothing records nothing.
#[tokio::test]
async fn a_transfer_records_only_the_grants_it_changes() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let alice = world.ctx("alice");
    let to = |who: &str| Transfer {
        node: a.id,
        new_owner: SubjectId::new(who),
        previous_owner_role: None,
    };
    transfer_ownership(&world.services, &alice, to("bob"))
        .await
        .unwrap();
    let before = world.uow.events_of(EventKind::PermissionAdded).await.len();

    // Alice already holds `editor`: only Carol's grant changes.
    transfer_ownership(&world.services, &alice, to("carol"))
        .await
        .unwrap();

    let events = world.uow.events_of(EventKind::PermissionAdded).await;
    let added: Vec<&str> = events[before..]
        .iter()
        .map(|e| e.payload["subject"].as_str().unwrap())
        .collect();
    assert_eq!(added, ["carol"]);
}

#[tokio::test]
async fn transfers_need_a_personal_drive_a_lesser_role_and_a_known_user() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let alice = world.ctx("alice");
    let to = |who: &str, keep| Transfer {
        node: a.id,
        new_owner: SubjectId::new(who),
        previous_owner_role: keep,
    };
    let err = transfer_ownership(&world.services, &alice, to("bob", Some(ShareRole::Owner)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    let err = transfer_ownership(&world.services, &alice, to("stranger", None))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidSubject);

    let (_, team) = world.shared_drive("Team", "alice").await;
    let cmd = Transfer {
        node: team.id,
        ..to("bob", None)
    };
    let err = transfer_ownership(&world.services, &alice, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn shared_with_me_lists_direct_group_and_org_shares_newest_first() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let admin = world.admin_ctx("root");
    let group = groups::create_group(&world.services, &admin, "G")
        .await
        .unwrap()
        .group;
    groups::add_member(&world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    let org = world.uow.state().await.tenants.tenants[&world.tenant()]
        .org
        .clone();
    let direct = folder(&world, "alice", a.id, "direct").await;
    let by_group = folder(&world, "alice", a.id, "group").await;
    let by_org = folder(&world, "alice", a.id, "org").await;
    let shares = [
        (direct.id, user("bob")),
        (by_group.id, Subject::Group(group.id)),
        (by_org.id, Subject::Org(org)),
    ];
    for (node, subject) in shares {
        world.clock.advance(std::time::Duration::from_secs(1));
        share(&world, "alice", node, subject, ShareRole::Viewer)
            .await
            .unwrap();
    }
    let (_, bobs) = world.personal_drive("bob").await;
    let own = folder(&world, "bob", bobs.id, "mine").await;
    share(&world, "bob", own.id, user("bob"), ShareRole::Owner)
        .await
        .unwrap();

    let listed = shared_with_me(&world.services, &world.ctx("bob"), &page())
        .await
        .unwrap();

    let seen: Vec<(NodeId, SubjectKind)> =
        listed.items.iter().map(|i| (i.node.id, i.via)).collect();
    assert_eq!(
        seen,
        [
            (by_org.id, SubjectKind::Org),
            (by_group.id, SubjectKind::Group),
            (direct.id, SubjectKind::User),
        ],
        "newest first; bob's own drive is left out"
    );
    assert!(!listed.truncated);
    assert_eq!(listed.items[2].shared_by, SubjectId::new("alice"));
    let carol = shared_with_me(&world.services, &world.ctx("carol"), &page())
        .await
        .unwrap();
    assert_eq!(
        carol.items.len(),
        1,
        "carol sees the organization's share only"
    );
}

#[tokio::test]
async fn a_revoked_or_trashed_share_disappears_and_pages_follow_the_cursor() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let mut grants_made = Vec::new();
    for name in ["one", "two", "three"] {
        let node = folder(&world, "alice", a.id, name).await;
        world.clock.advance(std::time::Duration::from_secs(1));
        let grant = share(&world, "alice", node.id, user("bob"), ShareRole::Viewer)
            .await
            .unwrap();
        grants_made.push((node, grant));
    }
    let bob = world.ctx("bob");
    let first = shared_with_me(&world.services, &bob, &PageRequest::first(2))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let next = PageRequest::after(first.next.clone().unwrap(), 2);
    let second = shared_with_me(&world.services, &bob, &next).await.unwrap();
    assert_eq!(second.items[0].node.id, grants_made[0].0.id);
    assert!(second.next.is_none());

    let (node, grant) = &grants_made[2];
    grants::revoke(&world.services, &world.ctx("alice"), node.id, grant.id)
        .await
        .unwrap();
    let after = shared_with_me(&world.services, &bob, &page())
        .await
        .unwrap();
    let ids: Vec<NodeId> = after.items.iter().map(|i| i.node.id).collect();
    assert_eq!(ids, [grants_made[1].0.id, grants_made[0].0.id]);

    trash_node(&world.services, &world.ctx("alice"), grants_made[1].0.id)
        .await
        .unwrap();
    let after = shared_with_me(&world.services, &bob, &page())
        .await
        .unwrap();
    let ids: Vec<NodeId> = after.items.iter().map(|i| i.node.id).collect();
    assert_eq!(ids, [grants_made[0].0.id]);
}

/// A share-index row whose grant the graph no longer honours drops out too.
#[tokio::test]
async fn shared_with_me_confirms_each_row_with_the_graph() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let entry = ShareEntry {
        tenant: world.tenant(),
        subject: user("bob"),
        node: a.id,
        role: ShareRole::Editor,
        shared_by: SubjectId::new("alice"),
        shared_at: crate::ports::Clock::now(&*world.clock),
    };
    world
        .uow
        .shared_state()
        .lock()
        .await
        .share_index
        .entries
        .insert((entry.tenant, entry.subject.clone(), entry.node), entry);
    let listed = shared_with_me(&world.services, &world.ctx("bob"), &page())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 0);
}

#[tokio::test]
async fn shared_with_me_reads_at_most_ten_thousand_candidates_per_request() {
    let world = world();
    world.join("bob").await;
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        let now = crate::ports::Clock::now(&*world.clock);
        for n in 0..10_001u128 {
            let entry = ShareEntry {
                tenant: world.tenant(),
                subject: user("bob"),
                node: NodeId::from_uuid(uuid::Uuid::from_u128(n + 1)),
                role: ShareRole::Viewer,
                shared_by: SubjectId::new("alice"),
                shared_at: now,
            };
            state
                .share_index
                .entries
                .insert((entry.tenant, entry.subject.clone(), entry.node), entry);
        }
    }
    let listed = shared_with_me(&world.services, &world.ctx("bob"), &page())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 0, "none of those nodes exists");
    assert!(listed.truncated);
    let rest = PageRequest::after(listed.next.unwrap(), 100);
    let last = shared_with_me(&world.services, &world.ctx("bob"), &rest)
        .await
        .unwrap();
    assert!(!last.truncated && last.next.is_none());
}

/// Design D-2.4: with the graph down, a grant answers 503 and leaves no grant, no
/// shared-with-me row and no pending outbox entry behind.
#[tokio::test]
async fn a_grant_the_graph_does_not_confirm_is_undone() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    world.rebac.set_unavailable(true);

    let err = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    assert!(state.permissions.grants.is_empty());
    assert!(state.share_index.entries.is_empty());
    let pending = state
        .outbox
        .entries
        .values()
        .filter(|e| e.state == OutboxState::Pending)
        .count();
    assert_eq!(
        pending, 1,
        "only the inverse of a write that may have landed"
    );
    let removed = world.uow.events_of(EventKind::PermissionRemoved).await;
    assert_eq!(removed[0].payload["reason"], "compensated");
}

#[tokio::test]
async fn a_revocation_the_graph_does_not_confirm_keeps_the_grant() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let grant = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    world.rebac.set_unavailable(true);

    let err = grants::revoke(&world.services, &world.ctx("alice"), a.id, grant.id)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    assert_eq!(state.permissions.grants.len(), 1);
    assert_eq!(state.share_index.entries.len(), 1);
}

/// An older change to `node` that is still pending (a crash after its commit, or the inverse of
/// an earlier compensation the relay still owes): later changes to the node queue behind it.
async fn older_pending_change(world: &FakeWorld, node: &Node) -> OutboxId {
    let mut tx = world.uow.begin().await.unwrap();
    let ops = writes(vec![parent_of(node).unwrap()]);
    let ids = enqueue(tx.as_mut(), ops).await.unwrap();
    tx.commit().await.unwrap();
    ids[0]
}

/// Delivers `id` the way the relay would.
async fn deliver_by_hand(uow: Arc<FakeUnitOfWork>, tenant: TenantId, id: OutboxId) {
    let mut tx = uow.begin().await.unwrap();
    let lease = Duration::from_secs(10);
    let claim = tx.outbox().claim(tenant, id, lease).await.unwrap().unwrap();
    assert!(tx.outbox().mark_delivered(&claim).await.unwrap());
    tx.commit().await.unwrap();
}

async fn outbox_states(world: &FakeWorld) -> Vec<OutboxState> {
    let state = world.uow.state().await;
    state.outbox.entries.values().map(|e| e.state).collect()
}

/// A revocation queued behind an older change to the same node waits for it: the access has
/// left the graph when the request returns, not later through the relay.
#[tokio::test]
async fn a_revocation_behind_an_older_pending_change_is_in_force_on_return() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let grant = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    let older = older_pending_change(&world, &a).await;
    let (uow, tenant) = (world.uow.clone(), world.tenant());
    let relay = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        deliver_by_hand(uow, tenant, older).await;
    });

    grants::revoke(&world.services, &world.ctx("alice"), a.id, grant.id)
        .await
        .unwrap();

    relay.await.unwrap();
    assert!(!world.rebac.contains(&grant_tuple(&grant, a.kind).unwrap()));
    assert!(
        outbox_states(&world)
            .await
            .iter()
            .all(|s| *s == OutboxState::Delivered)
    );
}

/// When the older change does not reach the graph within the claim lease, the revocation is
/// undone and answers 503, like a graph outage: never 204 while the grant still works.
#[tokio::test(start_paused = true)]
async fn a_revocation_stuck_behind_an_older_change_is_503_and_keeps_the_grant() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let grant = share(&world, "alice", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    older_pending_change(&world, &a).await;

    let err = grants::revoke(&world.services, &world.ctx("alice"), a.id, grant.id)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    assert_eq!(state.permissions.grants.len(), 1, "the grant is restored");
    assert_eq!(state.share_index.entries.len(), 1);
    drop(state);
    assert!(world.rebac.contains(&grant_tuple(&grant, a.kind).unwrap()));
    assert_eq!(
        level(&world, &world.ctx("bob"), a.id).await,
        Some(Access::Read)
    );
    let restored = world.uow.events_of(EventKind::PermissionAdded).await;
    assert_eq!(restored.last().unwrap().payload["reason"], "compensated");
    // The relay delivers the older change, the revocation and the revocation's inverse in
    // order, so the graph ends with the grant.
    assert_eq!(outbox_states(&world).await[2..], [OutboxState::Pending; 3]);
}

#[tokio::test]
async fn groups_have_unique_names_and_only_admins_with_the_permission_manage_them() {
    let world = world();
    let admin = world.admin_ctx("root");
    groups::create_group(&world.services, &admin, "Finance")
        .await
        .unwrap();
    let err = groups::create_group(&world.services, &admin, "finance")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    let err = groups::create_group(&world.services, &admin, " padded")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);

    let err = groups::create_group(&world.services, &world.ctx("bob"), "Mine")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
    let mut no_permission = world.admin_ctx("eve");
    no_permission.permissions.clear();
    let err = groups::create_group(&world.services, &no_permission, "Mine")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials[0].payload["needed"], "drive.admin.groups");

    let listed = groups::list_groups(&world.services, &admin, &page())
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    let created = world.uow.events_of(EventKind::GroupCreated).await;
    assert!(created[0].audited);
}

#[tokio::test]
async fn group_members_are_users_of_the_tenant_and_leaving_ends_access() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let admin = world.admin_ctx("root");
    let group = groups::create_group(&world.services, &admin, "G")
        .await
        .unwrap()
        .group;
    share(
        &world,
        "alice",
        a.id,
        Subject::Group(group.id),
        ShareRole::Editor,
    )
    .await
    .unwrap();
    let err = groups::add_member(&world.services, &admin, group.id, SubjectId::new("x"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidSubject);

    let member = groups::add_member(&world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    let again = groups::add_member(&world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    assert_eq!(again, member, "idempotent");
    let bob = world.ctx("bob");
    assert_eq!(level(&world, &bob, a.id).await, Some(Access::Write));
    let members = groups::list_members(&world.services, &admin, group.id, &page())
        .await
        .unwrap();
    assert_eq!(members.items, [member]);

    groups::remove_member(&world.services, &admin, group.id, &SubjectId::new("bob"))
        .await
        .unwrap();
    assert_eq!(level(&world, &bob, a.id).await, None);
    let err = groups::remove_member(&world.services, &admin, group.id, &SubjectId::new("bob"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let kinds = [EventKind::GroupMemberAdded, EventKind::GroupMemberRemoved];
    for kind in kinds {
        assert_eq!(world.uow.events_of(kind).await.len(), 1, "{kind}");
    }
}

#[tokio::test]
async fn deleting_a_group_ends_its_grants_and_memberships() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let admin = world.admin_ctx("root");
    let group = groups::create_group(&world.services, &admin, "G")
        .await
        .unwrap()
        .group;
    groups::add_member(&world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    let grant = share(
        &world,
        "alice",
        a.id,
        Subject::Group(group.id),
        ShareRole::Viewer,
    )
    .await
    .unwrap();

    groups::delete_group(&world.services, &admin, group.id)
        .await
        .unwrap();

    assert_eq!(level(&world, &world.ctx("bob"), a.id).await, None);
    let graph: Vec<Relationship> = world.rebac.relationships();
    assert!(!graph.contains(&grant_tuple(&grant, a.kind).unwrap()));
    let group_ref = ObjectRef::group(world.tenant(), group.id);
    assert!(graph.iter().all(|r| r.object() != group_ref));
    let state = world.uow.state().await;
    assert!(state.permissions.grants.is_empty() && state.share_index.entries.is_empty());
    assert!(state.groups.groups.is_empty() && state.groups.members.is_empty());
    let removed = world.uow.events_of(EventKind::PermissionRemoved).await;
    assert_eq!(removed[0].payload["reason"], "group_deleted");
    let err = groups::delete_group(&world.services, &admin, group.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_group_change_the_graph_does_not_confirm_is_undone() {
    let world = world();
    let (_, a) = alice_with_folder(&world).await;
    let admin = world.admin_ctx("root");
    let group = groups::create_group(&world.services, &admin, "G")
        .await
        .unwrap()
        .group;
    share(
        &world,
        "alice",
        a.id,
        Subject::Group(group.id),
        ShareRole::Viewer,
    )
    .await
    .unwrap();
    world.rebac.set_unavailable(true);

    let err = groups::add_member(&world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(world.uow.state().await.groups.members.is_empty());

    let err = groups::delete_group(&world.services, &admin, group.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    assert_eq!(state.groups.groups.len(), 1, "the group is back");
    assert_eq!(state.permissions.grants.len(), 1, "with its grant");
    assert_eq!(state.share_index.entries.len(), 1);
}

/// Task 3.4: a grantee of a shared folder loses access to an item moved out of it, through the
/// outbox's `parent` rewrite alone (the graph here holds only what was delivered), while a
/// direct grant on the item still applies.
#[tokio::test]
async fn an_item_moved_out_of_a_shared_folder_is_no_longer_readable_by_its_grantees() {
    let world = FakeWorld::with_authz(TestAuthz::Phase1);
    for who in ["alice", "bob", "carol"] {
        world.join(who).await;
    }
    let (drive, root) = world.personal_drive("alice").await;
    let delivered: Vec<Relationship> = new_drive(&drive).unwrap();
    world.rebac.seed(delivered);
    let graph = RebacAuthz::new(world.rebac.clone(), world.uow.clone(), world.authz.clone());
    let decides: Arc<dyn AuthzPort> = Arc::new(graph);
    let alice = world.ctx("alice");
    let shared = folder(&world, "alice", root.id, "Shared").await;
    let private = folder(&world, "alice", root.id, "Private").await;
    provision_keys(&world).await;
    let file = upload_bytes(&world, &alice, shared.id, "f.txt", b"data")
        .await
        .node;
    share(&world, "alice", shared.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    share(&world, "alice", file.id, user("carol"), ShareRole::Viewer)
        .await
        .unwrap();
    let bob = world.ctx("bob");
    let carol = world.ctx("carol");
    assert_eq!(
        decides.node_access(&bob, file.id).await.unwrap(),
        Some(Access::Read)
    );

    let cmd = UpdateNode {
        parent: Some(private.id),
        ..UpdateNode::new(file.id)
    };
    update_node(&world.services, &alice, cmd, |_| Ok(()))
        .await
        .unwrap();

    assert_eq!(decides.node_access(&bob, file.id).await.unwrap(), None);
    assert_eq!(
        decides.node_access(&bob, shared.id).await.unwrap(),
        Some(Access::Read)
    );
    assert_eq!(
        decides.node_access(&carol, file.id).await.unwrap(),
        Some(Access::Read),
        "the direct grant moved with the file"
    );
    assert_eq!(
        decides.node_access(&alice, file.id).await.unwrap(),
        Some(Access::Manage)
    );
}

#[tokio::test]
async fn grants_by_shared_drive_organizers_reach_members_of_other_drives() {
    let world = world();
    world.join("bob").await;
    let (drive, root) = world.shared_drive("Team", "olga").await;
    world.add_member(drive.id, "mia", DriveRole::Member).await;
    let a = folder(&world, "mia", root.id, "A").await;
    let err = share(&world, "mia", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Forbidden,
        "members write but do not manage"
    );
    share(&world, "olga", a.id, user("bob"), ShareRole::Viewer)
        .await
        .unwrap();
    assert_eq!(
        level(&world, &world.ctx("bob"), a.id).await,
        Some(Access::Read)
    );
    let unknown = PermissionId::from_uuid(uuid::Uuid::from_u128(5));
    let err = grants::revoke(&world.services, &world.ctx("olga"), a.id, unknown)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}
