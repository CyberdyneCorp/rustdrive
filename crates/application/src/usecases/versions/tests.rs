//! Version use cases over the in-memory fakes. Files and versions are seeded through the
//! repositories, as an upload commit would write them.

use rustdrive_domain::{
    Access, Blob, BlobId, BlobState, Cipher, DriveRole, EventKind, KekVersion, NewNode, Node,
    NodeId, NodeKind, NodeName, Scope, SubjectId, Trash, Version, VersionId,
};
use uuid::Uuid;

use super::*;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::ports::page::PageRequest;
use crate::uow::UnitOfWork;

/// A file with its versions, oldest first.
struct File {
    node: Node,
    versions: Vec<Version>,
}

impl File {
    fn at(&self, number: usize) -> VersionRef {
        VersionRef {
            file: self.node.id,
            version: self.versions[number - 1].id,
        }
    }
}

fn next_id(world: &FakeWorld) -> Uuid {
    crate::ports::IdGen::next(&*world.ids)
}

/// Seeds `name` under `parent` with `count` versions, each over its own blob (refcount 1);
/// the newest is current.
async fn seed_file(world: &FakeWorld, parent: &Node, name: &str, count: u32) -> File {
    let at = world.clock.now();
    let new = NewNode {
        id: NodeId::from_uuid(next_id(world)),
        kind: NodeKind::File,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at,
    };
    let mut node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    let mut versions = Vec::new();
    for number in 1..=count {
        let blob = seed_blob(world, tx.as_mut(), u64::from(number) * 100).await;
        let version = Version {
            id: VersionId::from_uuid(next_id(world)),
            tenant: world.tenant(),
            node: node.id,
            number,
            blob,
            size: u64::from(number) * 100,
            mime_type: format!("text/v{number}"),
            label: None,
            keep_forever: false,
            created_by: SubjectId::new("alice"),
            created_at: at,
        };
        tx.versions().insert(&version).await.unwrap();
        versions.push(version);
    }
    if let Some(last) = versions.last() {
        node.current_version = Some(last.id);
        node.size = last.size;
        node.mime_type = Some(last.mime_type.clone());
    }
    tx.tree().update(&node).await.unwrap();
    tx.commit().await.unwrap();
    File { node, versions }
}

async fn seed_blob(world: &FakeWorld, tx: &mut dyn Tx, size: u64) -> BlobId {
    let id = BlobId::from_uuid(next_id(world));
    let blob = Blob {
        id,
        tenant: world.tenant(),
        locator: None,
        object_key: format!("t/x/{id}"),
        size,
        refcount: 1,
        wrapped_dek: Some(vec![1; 40]),
        kek_version: KekVersion(1),
        cipher: Cipher::XChaCha20Poly1305,
        segment_size: 1 << 20,
        confidential: true,
        state: BlobState::Active,
        created_at: world.clock.now(),
    };
    tx.blobs().insert_or_get(&blob).await.unwrap();
    id
}

async fn refcount(world: &FakeWorld, blob: BlobId) -> u64 {
    world.uow.state().await.blobs.blobs[&blob].refcount
}

async fn stored_node(world: &FakeWorld, id: NodeId) -> Node {
    world.uow.state().await.tree.nodes[&id].clone()
}

/// Alice's personal drive holding `report.txt` with `count` versions.
async fn alice_file(count: u32) -> (FakeWorld, File) {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let file = seed_file(&world, &root, "report.txt", count).await;
    (world, file)
}

fn numbers(views: &[VersionView]) -> Vec<u32> {
    views.iter().map(|v| v.version.number).collect()
}

mod list_and_get {
    use super::*;

    #[tokio::test]
    async fn lists_newest_first_and_flags_the_current_version() {
        let (world, file) = alice_file(3).await;
        let page = list_versions(
            &world.services,
            &world.ctx("alice"),
            file.node.id,
            &PageRequest::first(100),
        )
        .await
        .unwrap();

        assert_eq!(numbers(&page.items), [3, 2, 1]);
        let current: Vec<bool> = page.items.iter().map(|v| v.current).collect();
        assert_eq!(current, [true, false, false]);
        assert_eq!(page.next, None);
    }

    #[tokio::test]
    async fn pages_through_the_versions() {
        let (world, file) = alice_file(3).await;
        let ctx = world.ctx("alice");
        let first = list_versions(&world.services, &ctx, file.node.id, &PageRequest::first(2))
            .await
            .unwrap();
        assert_eq!(numbers(&first.items), [3, 2]);

        let after = PageRequest::after(first.next.unwrap(), 2);
        let second = list_versions(&world.services, &ctx, file.node.id, &after)
            .await
            .unwrap();
        assert_eq!(numbers(&second.items), [1]);
        assert_eq!(second.next, None);
    }

    #[tokio::test]
    async fn without_access_the_file_is_not_found_and_the_denial_recorded() {
        let (world, file) = alice_file(1).await;
        let err = list_versions(
            &world.services,
            &world.ctx("mallory"),
            file.node.id,
            &PageRequest::first(10),
        )
        .await
        .unwrap_err();

        assert_eq!(err.code(), ErrorCode::NotFound);
        let denials = world.uow.events_of(EventKind::AuthzDenied).await;
        assert_eq!(denials.len(), 1);
        assert_eq!(denials[0].payload["target"], file.node.id.to_string());
    }

    #[tokio::test]
    async fn another_tenants_file_is_not_found() {
        let (world, file) = alice_file(1).await;
        let mut ctx = world.ctx("alice");
        ctx.tenant = world.other_tenant();

        let err = get_version(&world.services, &ctx, file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn a_folder_has_no_versions() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let err = list_versions(
            &world.services,
            &world.ctx("alice"),
            root.id,
            &PageRequest::first(10),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn gets_one_version() {
        let (world, file) = alice_file(2).await;
        let view = get_version(&world.services, &world.ctx("alice"), file.at(1))
            .await
            .unwrap();
        assert_eq!(view.version, file.versions[0]);
        assert!(!view.current);
    }

    #[tokio::test]
    async fn a_version_of_another_file_is_not_found() {
        let (world, a) = alice_file(1).await;
        let root = world.uow.state().await.tree.nodes[&a.node.parent.unwrap()].clone();
        let b = seed_file(&world, &root, "other.txt", 1).await;
        let mixed = VersionRef {
            file: a.node.id,
            version: b.versions[0].id,
        };

        let err = get_version(&world.services, &world.ctx("alice"), mixed)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn read_scope_suffices() {
        let (world, file) = alice_file(1).await;
        let mut ctx = world.ctx("alice");
        ctx.scopes.remove(&Scope::Write);
        get_version(&world.services, &ctx, file.at(1))
            .await
            .unwrap();
    }
}

mod update {
    use super::*;

    fn label(text: &str) -> UpdateVersion {
        UpdateVersion {
            label: Some(text.to_owned()),
            keep_forever: None,
        }
    }

    #[tokio::test]
    async fn labels_a_version_and_records_the_change() {
        let (world, file) = alice_file(3).await;
        let ctx = world.ctx("alice");

        let view = update_version(&world.services, &ctx, file.at(2), label("signed"))
            .await
            .unwrap();

        assert_eq!(view.version.label.as_deref(), Some("signed"));
        let listed = list_versions(&world.services, &ctx, file.node.id, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(listed.items[1].version.label.as_deref(), Some("signed"));
        let events = world.uow.events_of(EventKind::VersionUpdated).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].node, Some(file.node.id));
        assert_eq!(events[0].payload["number"], 2);
        assert_eq!(events[0].payload["label"]["new"], "signed");
        assert!(events[0].payload.get("keep_forever").is_none());
    }

    #[tokio::test]
    async fn keeps_forever_and_an_empty_label_clears() {
        let (world, file) = alice_file(1).await;
        let ctx = world.ctx("alice");
        update_version(&world.services, &ctx, file.at(1), label("draft"))
            .await
            .unwrap();

        let change = UpdateVersion {
            label: Some(String::new()),
            keep_forever: Some(true),
        };
        let view = update_version(&world.services, &ctx, file.at(1), change)
            .await
            .unwrap();

        assert_eq!(view.version.label, None);
        assert!(view.version.keep_forever && view.current);
        let stored = &world.uow.state().await.versions.versions[&file.versions[0].id];
        assert_eq!((stored.label.clone(), stored.keep_forever), (None, true));
    }

    #[tokio::test]
    async fn a_change_that_changes_nothing_records_nothing() {
        let (world, file) = alice_file(1).await;
        let view = update_version(
            &world.services,
            &world.ctx("alice"),
            file.at(1),
            UpdateVersion::default(),
        )
        .await
        .unwrap();
        assert_eq!(view.version, file.versions[0]);
        assert_eq!(
            world.uow.events_of(EventKind::VersionUpdated).await.len(),
            0
        );
    }

    #[tokio::test]
    async fn invalid_labels_are_rejected() {
        let (world, file) = alice_file(1).await;
        let ctx = world.ctx("alice");
        for bad in ["x".repeat(MAX_LABEL_LEN + 1), "a\nb".to_owned()] {
            let err = update_version(&world.services, &ctx, file.at(1), label(&bad))
                .await
                .unwrap_err();
            assert_eq!(err.code(), ErrorCode::InvalidRequest);
        }
        let longest = "é".repeat(MAX_LABEL_LEN);
        update_version(&world.services, &ctx, file.at(1), label(&longest))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_reader_is_forbidden_and_an_outsider_gets_not_found() {
        let (world, file) = alice_file(1).await;
        world
            .authz
            .grant_drive("bob", file.node.drive, Access::Read);

        let err = update_version(&world.services, &world.ctx("bob"), file.at(1), label("x"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = update_version(&world.services, &world.ctx("eve"), file.at(1), label("x"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn read_scope_alone_is_insufficient() {
        let (world, file) = alice_file(1).await;
        let mut ctx = world.ctx("alice");
        ctx.scopes.remove(&Scope::Write);
        let err = update_version(&world.services, &ctx, file.at(1), label("x"))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InsufficientScope);
    }
}

mod restore {
    use super::*;

    #[tokio::test]
    async fn restoring_version_one_of_three_makes_a_fourth_current_version() {
        let (world, file) = alice_file(3).await;
        let ctx = world.ctx("alice");
        world.clock.advance(std::time::Duration::from_secs(60));

        let view = restore_version(&world.services, &ctx, file.at(1))
            .await
            .unwrap();

        let old = &file.versions[0];
        let new = &view.version;
        assert!(view.current);
        assert_eq!(new.number, 4);
        assert_eq!((new.blob, new.size), (old.blob, old.size));
        assert_eq!(new.mime_type, old.mime_type);
        assert_eq!((new.label.clone(), new.keep_forever), (None, false));
        assert_eq!(new.created_at, world.clock.now());
        assert_eq!(refcount(&world, old.blob).await, 2);

        let node = stored_node(&world, file.node.id).await;
        assert_eq!(node.current_version, Some(new.id));
        assert_eq!(node.size, old.size);
        assert_eq!(node.mime_type.as_deref(), Some(old.mime_type.as_str()));
        assert_eq!(node.revision, file.node.revision + 1);

        let listed = list_versions(&world.services, &ctx, file.node.id, &PageRequest::first(10))
            .await
            .unwrap();
        assert_eq!(numbers(&listed.items), [4, 3, 2, 1]);
        let events = world.uow.events_of(EventKind::VersionCreated).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].node, Some(file.node.id));
        assert_eq!(events[0].payload["version"], new.id.to_string());
        assert_eq!(events[0].payload["restored_from"], old.id.to_string());
    }

    #[tokio::test]
    async fn a_shared_drive_member_may_restore() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "alice").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let file = seed_file(&world, &root, "plan.txt", 2).await;

        let view = restore_version(&world.services, &world.ctx("bob"), file.at(1))
            .await
            .unwrap();
        assert_eq!(view.version.created_by.as_str(), "bob");
    }

    #[tokio::test]
    async fn a_reader_is_forbidden_and_an_outsider_gets_not_found() {
        let (world, file) = alice_file(2).await;
        world
            .authz
            .grant_drive("bob", file.node.drive, Access::Read);

        let err = restore_version(&world.services, &world.ctx("bob"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        let err = restore_version(&world.services, &world.ctx("eve"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(world.uow.state().await.versions.versions.len(), 2);
    }

    #[tokio::test]
    async fn a_trashed_file_is_a_conflict() {
        let (world, file) = alice_file(2).await;
        trash(&world, &file).await;

        let err = restore_version(&world.services, &world.ctx("alice"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
    }

    #[tokio::test]
    async fn shredded_content_cannot_be_restored() {
        let (world, file) = alice_file(2).await;
        let mut tx = world.uow.begin().await.unwrap();
        tx.blobs()
            .destroy(world.tenant(), file.versions[0].blob)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let err = restore_version(&world.services, &world.ctx("alice"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::ContentDestroyed);
        assert_eq!(
            world.uow.events_of(EventKind::VersionCreated).await.len(),
            0
        );
    }

    #[tokio::test]
    async fn a_failed_commit_leaves_no_version_and_no_event() {
        let (world, file) = alice_file(2).await;
        world.uow.fail_next_commit();

        let err = restore_version(&world.services, &world.ctx("alice"), file.at(1))
            .await
            .unwrap_err();

        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert_eq!(world.uow.state().await.versions.versions.len(), 2);
        assert_eq!(refcount(&world, file.versions[0].blob).await, 1);
        assert_eq!(
            world.uow.events_of(EventKind::VersionCreated).await.len(),
            0
        );
    }
}

mod delete {
    use super::*;

    #[tokio::test]
    async fn deleting_the_current_version_is_a_conflict() {
        let (world, file) = alice_file(2).await;
        let err = delete_version(&world.services, &world.ctx("alice"), file.at(2))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
        assert_eq!(world.uow.state().await.versions.versions.len(), 2);
        assert_eq!(refcount(&world, file.versions[1].blob).await, 1);
    }

    #[tokio::test]
    async fn deletes_an_old_version_and_releases_its_blob() {
        let (world, file) = alice_file(3).await;
        let ctx = world.ctx("alice");
        update_version(
            &world.services,
            &ctx,
            file.at(1),
            UpdateVersion {
                label: None,
                keep_forever: Some(true),
            },
        )
        .await
        .unwrap();

        delete_version(&world.services, &ctx, file.at(1))
            .await
            .unwrap();

        let old = &file.versions[0];
        assert_eq!(refcount(&world, old.blob).await, 0);
        assert!(
            world.uow.state().await.blobs.blobs.contains_key(&old.blob),
            "phase 1 never deletes blobs"
        );
        let err = get_version(&world.services, &ctx, file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        let events = world.uow.events_of(EventKind::VersionDeleted).await;
        assert_eq!(events.len(), 1);
        assert!(events[0].audited);
        assert_eq!(events[0].payload["version"], old.id.to_string());
    }

    #[tokio::test]
    async fn a_writer_without_manage_access_is_forbidden() {
        let world = FakeWorld::new();
        let (drive, root) = world.shared_drive("Team", "alice").await;
        world.add_member(drive.id, "bob", DriveRole::Member).await;
        let file = seed_file(&world, &root, "plan.txt", 2).await;

        let err = delete_version(&world.services, &world.ctx("bob"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        delete_version(&world.services, &world.ctx("alice"), file.at(1))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_outsider_gets_not_found() {
        let (world, file) = alice_file(2).await;
        let err = delete_version(&world.services, &world.ctx("eve"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        assert_eq!(world.uow.state().await.versions.versions.len(), 2);
    }

    #[tokio::test]
    async fn a_trashed_file_is_a_conflict() {
        let (world, file) = alice_file(2).await;
        trash(&world, &file).await;
        let err = delete_version(&world.services, &world.ctx("alice"), file.at(1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
    }
}

/// Puts the file in the trash directly in the fake state (the trash use case is another
/// stream's).
async fn trash(world: &FakeWorld, file: &File) {
    let shared = world.uow.shared_state();
    let mut state = shared.lock().await;
    let node = state.tree.nodes.get_mut(&file.node.id).unwrap();
    node.trash = Some(Trash {
        at: world.clock.now(),
        by: SubjectId::new("alice"),
        root: node.id,
    });
}
