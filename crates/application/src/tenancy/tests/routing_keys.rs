//! The use cases reserve and release routing keys (T7) on fakes: a key is in the catalog once
//! its row is committed and gone once the row stops answering. (A failed shard transaction
//! giving its key back is `RoutingKeys`' own test, and `routing_keys.rs` of the binary's.)

use std::sync::Arc;

use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, RoutingKeyKind, Shard, ShardId,
};
use rustdrive_domain::{CredentialKind, LinkRole, Node, OrgId, UploadLimits};

use crate::fakes::FakeWorld;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::ports::tenant_directory::TenantDirectory;
use crate::tenancy::{RoutingKeys, token_key};
use crate::usecases::access_keys::{NewAccessKey, create_access_key, revoke_access_key};
use crate::usecases::file_requests::{
    NewFileRequest, RequestChanges, create_request, delete_request, update_request,
};
use crate::usecases::links::{CreateLink, create_link, revoke_link};
use crate::usecases::tree::{CreateFolder, create_folder};

/// A world whose tenant is placed in a fake catalog its use cases reserve keys in.
async fn world() -> (FakeWorld, Arc<FakeTenantDirectory>, Node) {
    let mut world = FakeWorld::new();
    let directory = Arc::new(FakeTenantDirectory::new(world.ids.clone()));
    directory.add_shard(Shard::open(ShardId::single()));
    directory.put_placement(Placement {
        tenant: world.tenant(),
        org: OrgId::new("acme"),
        short_id: "acme".into(),
        shard: ShardId::single(),
        epoch: PlacementEpoch::FIRST,
        state: PlacementState::Active,
    });
    world.services.routes = RoutingKeys::catalog(directory.clone());
    let (_, root) = world.personal_drive("alice").await;
    let cmd = CreateFolder {
        parent: root.id,
        name: "docs".into(),
    };
    let docs = create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap();
    (world, directory, docs)
}

fn request(folder: &Node) -> NewFileRequest {
    NewFileRequest {
        folder: folder.id,
        title: "Receipts".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: None,
    }
}

async fn routed(directory: &FakeTenantDirectory, kind: RoutingKeyKind, key: &str) -> usize {
    usize::from(directory.route(kind, key).await.unwrap().is_some())
}

#[tokio::test]
async fn links_are_routed_until_revoked() {
    let (world, directory, docs) = world().await;
    let alice = world.ctx("alice");
    let cmd = CreateLink {
        node: docs.id,
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    };
    let link = create_link(&world.services, &alice, cmd)
        .await
        .unwrap()
        .link;
    let key = token_key(&link.token_hash);
    let kind = RoutingKeyKind::ShareLink;
    assert_eq!(
        directory.route(kind, &key).await.unwrap(),
        Some(world.tenant())
    );
    revoke_link(&world.services, &alice, link.id).await.unwrap();
    assert_eq!(directory.route(kind, &key).await.unwrap(), None);
}

#[tokio::test]
async fn file_requests_are_routed_until_closed_or_deleted() {
    let (world, directory, docs) = world().await;
    let alice = world.ctx("alice");
    let kind = RoutingKeyKind::FileRequest;
    let s = &world.services;
    let closed = create_request(s, &alice, request(&docs)).await.unwrap();
    let deleted = create_request(s, &alice, request(&docs)).await.unwrap();
    let keys = [&closed, &deleted].map(|c| token_key(&c.request.token_hash));
    for key in &keys {
        assert_eq!(routed(&directory, kind, key).await, 1);
    }
    let close = RequestChanges {
        closed: Some(true),
        ..RequestChanges::default()
    };
    update_request(s, &alice, closed.request.id, close)
        .await
        .unwrap();
    delete_request(s, &alice, deleted.request.id).await.unwrap();
    for key in &keys {
        assert_eq!(routed(&directory, kind, key).await, 0);
    }
}

#[tokio::test]
async fn access_keys_are_routed_until_revoked() {
    let (world, directory, _) = world().await;
    crate::usecases::upload::testing::provision_keys(&world).await;
    let alice = world.ctx("alice");
    let cmd = NewAccessKey {
        kind: CredentialKind::S3,
        label: "laptop".into(),
        read_only: false,
        root: None,
        expires_at: None,
    };
    let created = create_access_key(&world.services, &alice, cmd)
        .await
        .unwrap();
    let key = created.credential.key_id.as_str();
    let kind = RoutingKeyKind::AccessKey;
    assert_eq!(routed(&directory, kind, key).await, 1);
    revoke_access_key(&world.services, &alice, key)
        .await
        .unwrap();
    assert_eq!(routed(&directory, kind, key).await, 0);
}
