use rustdrive_domain::{EventKind, NewNode, Node, NodeId, NodeKind, NodeName, Protocol, SubjectId};

use super::*;
use crate::credentials::CredentialScope;
use crate::fakes::FakeWorld;
use crate::ports::{Clock, IdGen};
use crate::uow::UnitOfWork;
use crate::usecases::object_paths::resolve_bucket;

async fn add(world: &FakeWorld, parent: &Node, name: &str, kind: NodeKind) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("root"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

/// The admin `root` organizes the shared drive `Finance` with folder `Invoices`.
async fn finance(world: &FakeWorld) -> Node {
    let (_, root) = world.shared_drive("Finance", "root").await;
    add(world, &root, "Invoices", NodeKind::Folder).await
}

fn names(page: &Page<BucketAlias>) -> Vec<&str> {
    page.items.iter().map(|a| a.name.as_str()).collect()
}

#[tokio::test]
async fn an_admin_creates_lists_and_deletes_aliases_with_audited_events() {
    let world = FakeWorld::new();
    let invoices = finance(&world).await;
    let admin = world.admin_ctx("root");
    let s = &world.services;
    let alias = create_bucket_alias(s, &admin, "invoices", invoices.id).await;
    let alias = alias.unwrap();
    assert_eq!((alias.name.as_str(), alias.node), ("invoices", invoices.id));
    create_bucket_alias(s, &admin, "bills", invoices.id)
        .await
        .unwrap();
    let page = list_bucket_aliases(s, &admin, &PageRequest::first(10)).await;
    assert_eq!(names(&page.unwrap()), ["bills", "invoices"]);

    let principal = world.principal("root", CredentialScope::UNRESTRICTED);
    let bucket = resolve_bucket(s, &principal, "invoices", Protocol::S3).await;
    assert_eq!(bucket.unwrap().root.id, invoices.id);

    delete_bucket_alias(s, &admin, "invoices").await.unwrap();
    let page = list_bucket_aliases(s, &admin, &PageRequest::first(10)).await;
    assert_eq!(names(&page.unwrap()), ["bills"]);
    let created = world.uow.events_of(EventKind::BucketAliasCreated).await;
    let deleted = world.uow.events_of(EventKind::BucketAliasDeleted).await;
    assert_eq!((created.len(), deleted.len()), (2, 1));
    assert_eq!(deleted[0].payload["name"], "invoices");
    assert_eq!(deleted[0].node, Some(invoices.id));
    assert!(deleted[0].audited, "alias changes are audited");
}

#[tokio::test]
async fn names_taken_by_a_drive_personal_or_another_alias_are_409() {
    let world = FakeWorld::new();
    let invoices = finance(&world).await;
    let admin = world.admin_ctx("root");
    let s = &world.services;
    create_bucket_alias(s, &admin, "invoices", invoices.id)
        .await
        .unwrap();
    for name in ["finance", "personal", "invoices"] {
        let err = create_bucket_alias(s, &admin, name, invoices.id).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::NameConflict, "{name}");
    }
    let err = create_bucket_alias(s, &admin, "Bad_Name", invoices.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn the_folder_must_be_readable_and_a_live_folder() {
    let world = FakeWorld::new();
    let invoices = finance(&world).await;
    let file = add(&world, &invoices, "jan.pdf", NodeKind::File).await;
    let (_, bobs) = world.personal_drive("bob").await;
    let s = &world.services;
    let admin = world.admin_ctx("root");
    let err = create_bucket_alias(s, &admin, "bobs", bobs.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound, "unreadable");
    let missing = NodeId::from_uuid(world.ids.next());
    let err = create_bucket_alias(s, &admin, "nothing", missing).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    let err = create_bucket_alias(s, &admin, "a-file", file.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
    crate::usecases::tree::trash_node(s, &world.ctx("root"), invoices.id)
        .await
        .unwrap();
    let err = create_bucket_alias(s, &admin, "trashed", invoices.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
    let created = world.uow.events_of(EventKind::BucketAliasCreated).await;
    assert_eq!(created.len(), 0);
}

#[tokio::test]
async fn only_admins_with_the_admin_scope_manage_aliases() {
    let world = FakeWorld::new();
    let invoices = finance(&world).await;
    let s = &world.services;
    let member = RequestContext {
        scopes: Scope::ALL.into_iter().collect(),
        ..world.ctx("root")
    };
    let err = create_bucket_alias(s, &member, "invoices", invoices.id).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let err = list_bucket_aliases(s, &member, &PageRequest::first(10)).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let denied = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denied.len(), 2, "role denials are recorded");
    assert_eq!(denied[0].payload["operation"], "bucket_aliases.create");

    let no_scope = RequestContext {
        scopes: [Scope::Read, Scope::Write].into_iter().collect(),
        ..world.admin_ctx("root")
    };
    let err = delete_bucket_alias(s, &no_scope, "invoices").await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InsufficientScope);
}

#[tokio::test]
async fn deleting_an_unknown_alias_is_404() {
    let world = FakeWorld::new();
    let admin = world.admin_ctx("root");
    for name in ["nothing", "Bad_Name"] {
        let err = delete_bucket_alias(&world.services, &admin, name).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound, "{name}");
    }
}
