//! The label use cases over the fakes: the catalog's role rules, attach and detach by access
//! level, the `system.labels` events, and labels following a node through copies, versions,
//! renames and moves.

use rustdrive_domain::{
    Access, Event, EventKind, Label, LabelId, Node, NodeId, Role, Scope, UploadTarget,
};
use uuid::Uuid;

use super::*;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::fakes::FakeWorld;
use crate::ports::page::PageRequest;
use crate::uow::UnitOfWork;
use crate::usecases::tree::{self, CopyNode, CreateFolder, UpdateNode};
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use crate::usecases::versions::{VersionRef, restore_version};

/// Alice's personal drive with `root/A/report.txt`; Vic reads it, Eve edits it.
struct Env {
    world: FakeWorld,
    root: Node,
    folder: Node,
    file: Node,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("vic", drive.id, Access::Read);
    world.authz.grant_drive("eve", drive.id, Access::Write);
    let alice = world.ctx("alice");
    let cmd = CreateFolder {
        parent: root.id,
        name: "A".into(),
    };
    let folder = tree::create_folder(&world.services, &alice, cmd)
        .await
        .unwrap();
    let file = upload_bytes(&world, &alice, folder.id, "report.txt", b"v1")
        .await
        .node;
    Env {
        world,
        root,
        folder,
        file,
    }
}

impl Env {
    fn ctx(&self, who: &str) -> RequestContext {
        self.world.ctx(who)
    }

    fn admin(&self) -> RequestContext {
        self.world.admin_ctx("root")
    }

    fn guest(&self) -> RequestContext {
        let mut ctx = self.world.ctx("gina");
        ctx.roles = [Role::Guest].into();
        ctx
    }

    async fn create(&self, ctx: &RequestContext, name: &str) -> Result<Label, AppError> {
        let cmd = NewLabel {
            name: name.into(),
            color: "#2E7D32".into(),
        };
        create_label(&self.world.services, ctx, cmd).await
    }

    async fn finance(&self) -> Label {
        self.create(&self.ctx("alice"), "finance").await.unwrap()
    }

    async fn attach(&self, who: &str, node: NodeId, label: LabelId) -> Result<(), AppError> {
        attach_label(&self.world.services, &self.ctx(who), node, label).await
    }

    async fn detach(&self, who: &str, node: NodeId, label: LabelId) -> Result<(), AppError> {
        detach_label(&self.world.services, &self.ctx(who), node, label).await
    }

    /// The names of `node`'s labels, as one batched read returns them.
    async fn labels_on(&self, node: NodeId) -> Vec<String> {
        let mut tx = self.world.uow.begin().await.unwrap();
        let of = tx
            .labels()
            .labels_of(self.world.tenant(), &[node])
            .await
            .unwrap();
        of.get(&node)
            .map(|labels| labels.iter().map(|l| l.name.to_string()).collect())
            .unwrap_or_default()
    }

    async fn label_events(&self) -> Vec<Event> {
        let events = self.world.uow.events_of(EventKind::MetadataUpdated).await;
        events
            .into_iter()
            .filter(|e| e.payload["namespace"] == "system.labels")
            .collect()
    }

    async fn page(&self, ctx: &RequestContext) -> Vec<String> {
        let page = list_labels(&self.world.services, ctx, &PageRequest::first(50))
            .await
            .unwrap();
        page.items.iter().map(|l| l.name.to_string()).collect()
    }
}

fn unknown() -> LabelId {
    LabelId::from_uuid(Uuid::from_u128(0xBEEF))
}

// --- the catalog ------------------------------------------------------------------------------

#[tokio::test]
async fn members_and_admins_create_labels_and_everyone_lists_them() {
    let env = env().await;
    let label = env.finance().await;
    assert_eq!(label.color.as_str(), "#2e7d32", "stored lowercase");
    assert_eq!(label.created_by.as_str(), "alice");
    env.create(&env.admin(), "Legal").await.unwrap();

    assert_eq!(env.page(&env.guest()).await, ["finance", "Legal"]);
    let created = env.world.uow.events_of(EventKind::LabelCreated).await;
    assert_eq!(created.len(), 2);
    let e = &created[0];
    assert!(e.audited && e.node.is_none() && e.drive.is_none());
    assert_eq!(e.payload["label"], label.id.to_string());
    assert_eq!(e.payload["name"], "finance");
    assert_eq!(e.payload["color"], "#2e7d32");
}

#[tokio::test]
async fn a_name_taken_ignoring_case_is_a_conflict() {
    let env = env().await;
    env.finance().await;
    let err = env.create(&env.ctx("bob"), "Finance").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);
    assert_eq!(env.page(&env.ctx("bob")).await, ["finance"]);
}

#[tokio::test]
async fn a_guest_cannot_create_labels_and_the_denial_is_recorded() {
    let env = env().await;
    let err = env.create(&env.guest(), "finance").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let denials = env.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].payload["operation"], "labels.create");
    assert_eq!(env.page(&env.ctx("bob")).await.len(), 0);
}

#[tokio::test]
async fn invalid_names_and_colors_are_refused() {
    let env = env().await;
    for (name, color) in [("two words", "#000000"), ("ok", "green"), ("", "#000000")] {
        let cmd = NewLabel {
            name: name.into(),
            color: color.into(),
        };
        let err = create_label(&env.world.services, &env.ctx("alice"), cmd)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{name:?} {color:?}");
    }
}

#[tokio::test]
async fn creating_needs_the_write_scope_and_listing_the_read_scope() {
    let env = env().await;
    let mut ctx = env.ctx("alice");
    ctx.scopes = [Scope::Read].into();
    let err = env.create(&ctx, "finance").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
    ctx.scopes.clear();
    let err = list_labels(&env.world.services, &ctx, &PageRequest::first(5))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
}

#[tokio::test]
async fn an_admin_renames_and_recolors_and_each_change_is_recorded() {
    let env = env().await;
    let label = env.finance().await;
    let changes = LabelChanges {
        name: Some("Finance".into()),
        color: Some("#000000".into()),
    };
    let updated = update_label(&env.world.services, &env.admin(), label.id, changes)
        .await
        .unwrap();
    assert_eq!(
        (updated.name.as_str(), updated.color.as_str()),
        ("Finance", "#000000")
    );
    assert_eq!(updated.created_by, label.created_by);
    assert_eq!(env.page(&env.ctx("bob")).await, ["Finance"]);
    let events = env.world.uow.events_of(EventKind::LabelUpdated).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["name"]["old"], "finance");
    assert_eq!(events[0].payload["name"]["new"], "Finance");
    assert_eq!(events[0].payload["color"]["new"], "#000000");

    // The same values again change nothing and record nothing.
    let same = LabelChanges {
        color: Some("#000000".into()),
        ..LabelChanges::default()
    };
    update_label(&env.world.services, &env.admin(), label.id, same)
        .await
        .unwrap();
    assert_eq!(
        env.world.uow.events_of(EventKind::LabelUpdated).await.len(),
        1
    );
}

#[tokio::test]
async fn a_rename_onto_another_labels_name_is_a_conflict() {
    let env = env().await;
    env.finance().await;
    let legal = env.create(&env.ctx("alice"), "legal").await.unwrap();
    let changes = LabelChanges {
        name: Some("FINANCE".into()),
        ..LabelChanges::default()
    };
    let err = update_label(&env.world.services, &env.admin(), legal.id, changes)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);
}

#[tokio::test]
async fn members_do_not_rename_recolor_or_delete_labels() {
    let env = env().await;
    let label = env.finance().await;
    let mut member = env.ctx("alice");
    let recolor = LabelChanges {
        color: Some("#000000".into()),
        ..LabelChanges::default()
    };
    // Without the admin scope, then with it but without the admin role.
    for scope_granted in [false, true] {
        if scope_granted {
            member.scopes.insert(Scope::Admin);
        }
        let expected = if scope_granted {
            ErrorCode::Forbidden
        } else {
            ErrorCode::InsufficientScope
        };
        let s = &env.world.services;
        let err = update_label(s, &member, label.id, recolor.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code(), expected);
        let err = delete_label(s, &member, label.id).await.unwrap_err();
        assert_eq!(err.code(), expected);
    }
    assert_eq!(env.page(&member).await, ["finance"]);
    let denials = env.world.uow.events_of(EventKind::AuthzDenied).await;
    let ops: Vec<_> = denials.iter().map(|e| &e.payload["operation"]).collect();
    assert_eq!(ops, ["labels.update", "labels.delete"]);
}

#[tokio::test]
async fn an_unknown_label_is_not_found() {
    let env = env().await;
    let s = &env.world.services;
    let err = update_label(s, &env.admin(), unknown(), LabelChanges::default())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = delete_label(s, &env.admin(), unknown()).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn another_tenants_label_is_not_found() {
    let env = env().await;
    let label = env.finance().await;
    let mut outsider = env.admin();
    outsider.tenant = env.world.other_tenant();
    let s = &env.world.services;
    let err = delete_label(s, &outsider, label.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(env.page(&outsider).await.len(), 0);
    let err = env
        .attach("alice", env.file.id, unknown())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn deleting_a_label_detaches_it_with_one_event_per_node() {
    let env = env().await;
    let finance = env.finance().await;
    let legal = env.create(&env.ctx("alice"), "legal").await.unwrap();
    for node in [env.file.id, env.folder.id] {
        env.attach("alice", node, finance.id).await.unwrap();
    }
    env.attach("alice", env.file.id, legal.id).await.unwrap();
    let before = env.label_events().await.len();

    delete_label(&env.world.services, &env.admin(), finance.id)
        .await
        .unwrap();

    assert_eq!(env.labels_on(env.file.id).await, ["legal"]);
    assert_eq!(env.labels_on(env.folder.id).await.len(), 0);
    assert_eq!(env.page(&env.ctx("bob")).await, ["legal"]);
    let deleted = env.world.uow.events_of(EventKind::LabelDeleted).await;
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].payload["nodes"], 2);
    let events = env.label_events().await;
    let detached = &events[before..];
    let mut nodes: Vec<_> = detached.iter().map(|e| e.node.unwrap()).collect();
    nodes.sort_unstable();
    let mut expected = vec![env.file.id, env.folder.id];
    expected.sort_unstable();
    assert_eq!(nodes, expected);
    for e in detached {
        assert_eq!(e.drive, Some(env.root.drive));
        assert_eq!(e.payload["label"], finance.id.to_string());
        assert_eq!(e.payload["change"], "detached");
        assert_eq!(e.payload["reason"], "label_deleted");
        assert_eq!(e.actor.as_ref().unwrap().as_str(), "root");
    }
}

/// A quarantined node loses the label like any other and gets its `detached` event: the
/// change feed hides it until the quarantine is released, after which readers learn of it.
#[tokio::test]
async fn deleting_a_label_writes_the_event_of_a_quarantined_node_too() {
    let env = env().await;
    let finance = env.finance().await;
    for node in [env.file.id, env.folder.id] {
        env.attach("alice", node, finance.id).await.unwrap();
    }
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(env.world.tenant(), env.file.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let before = env.label_events().await.len();

    delete_label(&env.world.services, &env.admin(), finance.id)
        .await
        .unwrap();

    assert_eq!(env.labels_on(env.file.id).await.len(), 0);
    let events = env.label_events().await;
    let detached = &events[before..];
    let mut nodes: Vec<_> = detached.iter().map(|e| e.node.unwrap()).collect();
    nodes.sort_unstable();
    let mut expected = vec![env.file.id, env.folder.id];
    expected.sort_unstable();
    assert_eq!(nodes, expected);
    assert!(detached.iter().all(|e| e.drive == Some(env.root.drive)));
    let deleted = env.world.uow.events_of(EventKind::LabelDeleted).await;
    assert_eq!(deleted[0].payload["nodes"], detached.len());
}

// --- labels on nodes --------------------------------------------------------------------------

#[tokio::test]
async fn an_editor_attaches_and_detaches_with_one_event_each() {
    let env = env().await;
    let label = env.finance().await;
    env.attach("eve", env.file.id, label.id).await.unwrap();
    env.attach("eve", env.file.id, label.id).await.unwrap();
    assert_eq!(env.labels_on(env.file.id).await, ["finance"]);

    env.detach("eve", env.file.id, label.id).await.unwrap();
    env.detach("eve", env.file.id, label.id).await.unwrap();
    assert_eq!(env.labels_on(env.file.id).await.len(), 0);

    let events = env.label_events().await;
    let changes: Vec<_> = events.iter().map(|e| &e.payload["change"]).collect();
    assert_eq!(changes, ["attached", "detached"], "repeats record nothing");
    for e in &events {
        assert_eq!(e.node, Some(env.file.id));
        assert_eq!(e.drive, Some(env.file.drive));
        assert_eq!(e.actor.as_ref().unwrap().as_str(), "eve");
        assert_eq!(e.payload["label"], label.id.to_string());
        assert!(!e.audited);
        assert_eq!(e.payload.len(), 3, "names the label only: {:?}", e.payload);
    }
}

#[tokio::test]
async fn labels_attach_to_folders_too() {
    let env = env().await;
    let label = env.finance().await;
    env.attach("alice", env.folder.id, label.id).await.unwrap();
    assert_eq!(env.labels_on(env.folder.id).await, ["finance"]);
}

#[tokio::test]
async fn a_viewer_cannot_label_and_a_stranger_does_not_see_the_file() {
    let env = env().await;
    let label = env.finance().await;
    let err = env.attach("vic", env.file.id, label.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = env.detach("vic", env.file.id, label.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = env
        .attach("mallory", env.file.id, label.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(env.labels_on(env.file.id).await.len(), 0);
    let denials = env.world.uow.events_of(EventKind::AuthzDenied).await;
    let ops: Vec<_> = denials.iter().map(|e| &e.payload["operation"]).collect();
    assert_eq!(ops, ["labels.attach", "labels.detach", "labels.attach"]);
}

#[tokio::test]
async fn an_unknown_label_or_node_is_not_found() {
    let env = env().await;
    let label = env.finance().await;
    let err = env
        .attach("alice", env.file.id, unknown())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = env
        .detach("alice", env.file.id, unknown())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let missing = NodeId::from_uuid(Uuid::from_u128(0xF00D));
    let err = env.attach("alice", missing, label.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(env.label_events().await.len(), 0);
}

#[tokio::test]
async fn labeling_needs_the_write_scope() {
    let env = env().await;
    let label = env.finance().await;
    let mut ctx = env.ctx("alice");
    ctx.scopes = [Scope::Read].into();
    let s = &env.world.services;
    let err = attach_label(s, &ctx, env.file.id, label.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
}

#[tokio::test]
async fn a_copy_carries_the_labels_of_every_copied_node() {
    let env = env().await;
    let label = env.finance().await;
    env.attach("alice", env.folder.id, label.id).await.unwrap();
    env.attach("alice", env.file.id, label.id).await.unwrap();
    let cmd = CopyNode {
        source: env.folder.id,
        parent: Some(env.root.id),
        name: Some("A copy".into()),
    };
    let alice = env.ctx("alice");
    let copy = tree::copy_node(&env.world.services, &alice, cmd)
        .await
        .unwrap()
        .node;
    assert_eq!(env.labels_on(copy.id).await, ["finance"]);
    let state = env.world.uow.state().await;
    let children: Vec<NodeId> = state
        .tree
        .nodes
        .values()
        .filter(|n| n.parent == Some(copy.id))
        .map(|n| n.id)
        .collect();
    assert_eq!(children.len(), 1);
    assert_eq!(env.labels_on(children[0]).await, ["finance"]);
    assert_eq!(env.labels_on(env.file.id).await, ["finance"], "kept");
}

#[tokio::test]
async fn labels_survive_new_versions_renames_and_moves() {
    let env = env().await;
    let label = env.finance().await;
    env.attach("alice", env.file.id, label.id).await.unwrap();
    let alice = env.ctx("alice");
    let target = UploadTarget::NewVersion { file: env.file.id };
    upload_to(&env.world, &alice, target, b"v2").await;
    let mut edit = UpdateNode::new(env.file.id);
    edit.name = Some("renamed.txt".into());
    edit.parent = Some(env.root.id);
    tree::update_node(&env.world.services, &alice, edit, |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(env.labels_on(env.file.id).await, ["finance"]);
}

#[tokio::test]
async fn labels_survive_version_restores_and_the_trash() {
    let env = env().await;
    let label = env.finance().await;
    let alice = env.ctx("alice");
    let first = upload_bytes(&env.world, &alice, env.folder.id, "plan.txt", b"v1").await;
    let file = first.node.id;
    env.attach("alice", file, label.id).await.unwrap();
    env.attach("alice", env.folder.id, label.id).await.unwrap();
    upload_to(&env.world, &alice, UploadTarget::NewVersion { file }, b"v2").await;
    let target = VersionRef {
        file,
        version: first.version.id,
    };
    restore_version(&env.world.services, &alice, target)
        .await
        .unwrap();
    assert_eq!(
        env.labels_on(file).await,
        ["finance"],
        "after a version restore"
    );

    let s = &env.world.services;
    tree::trash_node(s, &alice, env.folder.id).await.unwrap();
    assert_eq!(env.labels_on(file).await, ["finance"], "in the trash");
    tree::restore_node(s, &alice, env.folder.id).await.unwrap();
    assert_eq!(env.labels_on(file).await, ["finance"], "restored");
    assert_eq!(env.labels_on(env.folder.id).await, ["finance"]);
}
