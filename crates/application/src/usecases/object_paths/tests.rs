use rustdrive_domain::{
    Access, BucketAlias, DriveSlug, EventKind, NewNode, Node, NodeId, NodeKind, NodeName, Protocol,
    SubjectId,
};

use super::*;
use crate::credentials::{CredentialScope, Principal};
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::ports::{Clock, IdGen};
use crate::uow::UnitOfWork;

async fn add(world: &FakeWorld, parent: &Node, name: &str, kind: NodeKind) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

fn alice(world: &FakeWorld) -> Principal {
    world.principal("alice", CredentialScope::UNRESTRICTED)
}

fn scoped(world: &FakeWorld, who: &str, read_only: bool, root: Option<NodeId>) -> Principal {
    world.principal(who, CredentialScope { read_only, root })
}

async fn denials(world: &FakeWorld) -> usize {
    world.uow.events_of(EventKind::AuthzDenied).await.len()
}

async fn bucket_err(world: &FakeWorld, p: &Principal, name: &str, protocol: Protocol) -> ErrorCode {
    let err = resolve_bucket(&world.services, p, name, protocol).await;
    err.unwrap_err().code()
}

#[tokio::test]
async fn personal_names_the_callers_own_drive_and_slugs_name_shared_drives() {
    let world = FakeWorld::new();
    let (mine, _) = world.personal_drive("alice").await;
    let (team, _) = world.shared_drive("Team Docs", "alice").await;
    let p = alice(&world);
    let bucket = resolve_bucket(&world.services, &p, "personal", Protocol::S3).await;
    assert_eq!(bucket.unwrap().kind, BucketKind::Drive(mine));
    let bucket = resolve_bucket(&world.services, &p, "team-docs", Protocol::Dav).await;
    let bucket = bucket.unwrap();
    assert_eq!(bucket.name.as_str(), "team-docs");
    assert_eq!(bucket.root.id, team.root);
}

#[tokio::test]
async fn other_personal_drives_unknown_and_malformed_names_are_no_bucket() {
    let world = FakeWorld::new();
    world.personal_drive("alice").await;
    let (bobs, _) = world.personal_drive("bob").await;
    let p = alice(&world);
    for name in [bobs.slug.as_str(), "nothing-here", "Bad_Name", "ab"] {
        assert_eq!(
            bucket_err(&world, &p, name, Protocol::S3).await,
            ErrorCode::NotFound,
            "{name}"
        );
    }
}

#[tokio::test]
async fn an_unreadable_shared_drive_is_404_and_recorded() {
    let world = FakeWorld::new();
    world.shared_drive("Finance", "alice").await;
    let bob = world.principal("bob", CredentialScope::UNRESTRICTED);
    assert_eq!(
        bucket_err(&world, &bob, "finance", Protocol::S3).await,
        ErrorCode::NotFound
    );
    assert_eq!(denials(&world).await, 1);
}

#[tokio::test]
async fn aliases_are_s3_only() {
    let world = FakeWorld::new();
    let (_, root) = world.shared_drive("Finance", "alice").await;
    let invoices = add(&world, &root, "Invoices", NodeKind::Folder).await;
    let alias = BucketAlias {
        tenant: world.tenant(),
        name: DriveSlug::parse("invoices").unwrap(),
        node: invoices.id,
        created_by: SubjectId::new("alice"),
        created_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    assert!(tx.bucket_aliases().insert(&alias).await.unwrap());
    tx.commit().await.unwrap();
    let p = alice(&world);
    let bucket = resolve_bucket(&world.services, &p, "invoices", Protocol::S3).await;
    assert_eq!(bucket.unwrap().root.id, invoices.id);
    assert_eq!(
        bucket_err(&world, &p, "invoices", Protocol::Dav).await,
        ErrorCode::NotFound
    );
    let names: Vec<String> = list_buckets(&world.services, &p, Protocol::S3)
        .await
        .unwrap()
        .iter()
        .map(|b| b.name.to_string())
        .collect();
    assert_eq!(names, ["finance", "invoices"]);
}

#[tokio::test]
async fn listing_names_the_personal_drive_personal_and_skips_others() {
    let world = FakeWorld::new();
    world.personal_drive("alice").await;
    world.personal_drive("bob").await;
    world.shared_drive("Team Docs", "alice").await;
    world.shared_drive("Bobs Team", "bob").await;
    let names: Vec<String> = list_buckets(&world.services, &alice(&world), Protocol::Dav)
        .await
        .unwrap()
        .iter()
        .map(|b| b.name.to_string())
        .collect();
    assert_eq!(names, ["personal", "team-docs"]);
}

#[tokio::test]
async fn a_folder_scoped_credential_sees_only_buckets_overlapping_its_folder() {
    let world = FakeWorld::new();
    let (_, mine) = world.personal_drive("alice").await;
    world.shared_drive("Team Docs", "alice").await;
    let projects = add(&world, &mine, "Projects", NodeKind::Folder).await;
    let p = scoped(&world, "alice", false, Some(projects.id));
    let buckets = list_buckets(&world.services, &p, Protocol::S3)
        .await
        .unwrap();
    let names: Vec<&str> = buckets.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["personal"]);
    assert_eq!(
        bucket_err(&world, &p, "team-docs", Protocol::S3).await,
        ErrorCode::NotFound
    );
    assert_eq!(
        denials(&world).await,
        1,
        "the out-of-scope probe is recorded"
    );
    let root = scope_root(&world.services, &p).await.unwrap();
    assert_eq!(root.map(|n| n.id), Some(projects.id));
    assert_eq!(
        scope_root(&world.services, &alice(&world)).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn paths_resolve_to_nodes_or_to_what_is_missing() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let reports = add(&world, &root, "reports", NodeKind::Folder).await;
    let file = add(&world, &reports, "q1.pdf", NodeKind::File).await;
    let s = &world.services;
    assert_eq!(
        resolve_path(s, &root, "reports/q1.pdf").await.unwrap(),
        Resolved::Found(file.clone())
    );
    assert_eq!(
        resolve_path(s, &root, "/reports/").await.unwrap(),
        Resolved::Found(reports.clone())
    );
    assert_eq!(
        resolve_path(s, &root, "").await.unwrap(),
        Resolved::Found(root.clone())
    );
    let missing = resolve_path(s, &root, "reports/2026/jan.pdf")
        .await
        .unwrap();
    let names = vec![
        NodeName::parse("2026").unwrap(),
        NodeName::parse("jan.pdf").unwrap(),
    ];
    assert_eq!(
        missing,
        Resolved::Missing {
            parent: reports,
            missing: names
        }
    );
    let err = resolve_path(s, &root, "reports/q1.pdf/x")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = resolve_path(s, &root, "a//b").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    let err = resolve_path(s, &root, "nope").await.unwrap().into_node();
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn trashed_nodes_are_not_on_any_path() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let file = add(&world, &root, "old.txt", NodeKind::File).await;
    crate::usecases::tree::trash_node(&world.services, &world.ctx("alice"), file.id)
        .await
        .unwrap();
    let resolved = resolve_path(&world.services, &root, "old.txt")
        .await
        .unwrap();
    assert!(matches!(resolved, Resolved::Missing { .. }));
}

#[tokio::test]
async fn a_read_only_credential_reads_but_never_writes() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let file = add(&world, &root, "a.txt", NodeKind::File).await;
    let p = scoped(&world, "alice", true, None);
    let s = &world.services;
    let read = authorize(s, &p, &file, Access::Read, "s3.get_object").await;
    assert_eq!(read.unwrap(), Access::Manage);
    let err = authorize(s, &p, &file, Access::Write, "s3.put_object").await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let denied = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].payload["operation"], "s3.put_object");
}

#[tokio::test]
async fn outside_the_credentials_folder_is_404_even_for_the_owner() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let projects = add(&world, &root, "Projects", NodeKind::Folder).await;
    let inside = add(&world, &projects, "plan.md", NodeKind::File).await;
    let outside = add(&world, &root, "diary.md", NodeKind::File).await;
    let p = scoped(&world, "alice", false, Some(projects.id));
    let s = &world.services;
    assert!(
        authorize(s, &p, &inside, Access::Write, "dav.put")
            .await
            .is_ok()
    );
    let err = authorize(s, &p, &outside, Access::Read, "dav.get").await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    assert_eq!(denials(&world).await, 1);
}

#[tokio::test]
async fn the_users_own_access_still_decides() {
    let world = FakeWorld::new();
    let (_, root) = world.personal_drive("alice").await;
    let file = add(&world, &root, "a.txt", NodeKind::File).await;
    let bob = world.principal("bob", CredentialScope::UNRESTRICTED);
    let err = authorize(&world.services, &bob, &file, Access::Read, "s3.get_object").await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
}
