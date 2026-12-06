use rustdrive_domain::{EventKind, Node, Role, Scope};
use time::Duration;

use super::*;
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::ports::StoredSecret;
use crate::uow::UnitOfWork;
use crate::usecases::download::testing::{provision_keys, seed_file};
use crate::usecases::tree::{CreateFolder, create_folder, trash_node};

struct Setup {
    world: FakeWorld,
    folder: Node,
    file: Node,
}

/// Alice's drive with folder `Projects` holding `notes.txt`; tenant keys provisioned.
async fn setup() -> Setup {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let folder = create_folder(
        &world.services,
        &world.ctx("alice"),
        CreateFolder {
            parent: root.id,
            name: "Projects".into(),
        },
    )
    .await
    .unwrap();
    let file = seed_file(&world, &folder, "notes.txt", &[b"notes"], 1024)
        .await
        .node;
    Setup {
        world,
        folder,
        file,
    }
}

fn new_key(kind: CredentialKind) -> NewAccessKey {
    NewAccessKey {
        kind,
        label: "laptop rclone".into(),
        read_only: false,
        root: None,
        expires_at: None,
    }
}

async fn create(w: &FakeWorld, ctx: &RequestContext, cmd: NewAccessKey) -> CreatedAccessKey {
    create_access_key(&w.services, ctx, cmd).await.unwrap()
}

async fn stored(w: &FakeWorld, key: &KeyId) -> Option<StoredCredential> {
    let mut tx = w.uow.begin().await.unwrap();
    tx.credentials()
        .find_active(key, w.clock.now())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_s3_key_is_returned_once_and_stored_sealed() {
    let Setup { world, .. } = setup().await;
    let alice = world.ctx("alice");
    let created = create(&world, &alice, new_key(CredentialKind::S3)).await;
    assert_eq!(created.secret.expose().len(), 40);
    assert_eq!(created.credential.subject, alice.subject);

    let row = stored(&world, &created.credential.key_id).await.unwrap();
    let StoredSecret::Sealed { ciphertext, .. } = &row.secret else {
        panic!("sealed: {:?}", row.secret);
    };
    let plain = created.secret.expose().as_bytes();
    assert!(!ciphertext.windows(plain.len()).any(|w| w == plain));

    let page = list_access_keys(&world.services, &alice, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items, std::slice::from_ref(&created.credential));

    let events = world.uow.events_of(EventKind::AccessKeyCreated).await;
    assert_eq!(events.len(), 1);
    let fields = serde_json::to_string(&events[0].payload).unwrap();
    assert!(fields.contains(created.credential.key_id.as_str()));
    assert!(!fields.contains(created.secret.expose()), "{fields}");
}

#[tokio::test]
async fn an_app_password_is_stored_as_an_argon2id_hash() {
    let Setup { world, .. } = setup().await;
    let created = create(&world, &world.ctx("alice"), new_key(CredentialKind::Webdav)).await;
    assert_eq!(created.secret.expose().len(), 32);
    let row = stored(&world, &created.credential.key_id).await.unwrap();
    let StoredSecret::PasswordHash(phc) = &row.secret else {
        panic!("hashed");
    };
    assert!(phc.starts_with("$argon2id$"));
    assert!(!phc.contains(created.secret.expose()));
}

#[tokio::test]
async fn guests_and_tokens_without_write_cannot_create() {
    let Setup { world, .. } = setup().await;
    let mut guest = world.ctx("gina");
    guest.roles = [Role::Guest].into();
    let err = create_access_key(&world.services, &guest, new_key(CredentialKind::S3))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 1);

    let mut read_only = world.ctx("alice");
    read_only.scopes = [Scope::Read].into();
    let err = create_access_key(&world.services, &read_only, new_key(CredentialKind::S3))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
    let created = world.uow.events_of(EventKind::AccessKeyCreated).await;
    assert_eq!(created.len(), 0);
}

#[tokio::test]
async fn labels_and_expiries_are_checked() {
    let Setup { world, .. } = setup().await;
    let alice = world.ctx("alice");
    let mut cmd = new_key(CredentialKind::S3);
    cmd.label = "a\nb".into();
    let err = create_access_key(&world.services, &alice, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);

    let mut cmd = new_key(CredentialKind::S3);
    cmd.expires_at = Some(world.clock.now());
    let err = create_access_key(&world.services, &alice, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);

    let mut cmd = new_key(CredentialKind::S3);
    cmd.expires_at = Some(world.clock.now() + Duration::days(1));
    let created = create(&world, &alice, cmd).await;
    assert!(created.credential.expires_at.is_some());
}

#[tokio::test]
async fn a_scope_root_must_be_a_readable_live_folder() {
    let Setup {
        world,
        folder,
        file,
    } = setup().await;
    let (alice, bob) = (world.ctx("alice"), world.ctx("bob"));
    let rooted = |root| NewAccessKey {
        root: Some(root),
        ..new_key(CredentialKind::S3)
    };
    let created = create(&world, &alice, rooted(folder.id)).await;
    assert_eq!(created.credential.root, Some(folder.id));

    let err = create_access_key(&world.services, &bob, rooted(folder.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "unreadable: 404, not 403");
    let unknown = NodeId::from_uuid(uuid::Uuid::from_u128(0xDEAD));
    let err = create_access_key(&world.services, &alice, rooted(unknown))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let err = create_access_key(&world.services, &alice, rooted(file.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest, "a file");
    trash_node(&world.services, &alice, folder.id)
        .await
        .unwrap();
    let err = create_access_key(&world.services, &alice, rooted(folder.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest, "in the trash");
    let page = list_access_keys(&world.services, &bob, &PageRequest::first(10))
        .await
        .unwrap();
    assert!(page.items.is_empty(), "nothing created for bob");
}

#[tokio::test]
async fn listing_shows_only_the_callers_own_keys() {
    let Setup { world, .. } = setup().await;
    let (alice, bob) = (world.ctx("alice"), world.ctx("bob"));
    let first = create(&world, &alice, new_key(CredentialKind::S3)).await;
    world.clock.advance(std::time::Duration::from_secs(1));
    let second = create(&world, &alice, new_key(CredentialKind::Webdav)).await;
    create(&world, &bob, new_key(CredentialKind::S3)).await;
    let page = list_access_keys(&world.services, &alice, &PageRequest::first(10))
        .await
        .unwrap();
    let ids: Vec<_> = page.items.iter().map(|c| c.key_id.clone()).collect();
    assert_eq!(ids, [second.credential.key_id, first.credential.key_id]);
}

#[tokio::test]
async fn the_owner_revokes_and_others_get_404() {
    let Setup { world, .. } = setup().await;
    let (alice, bob) = (world.ctx("alice"), world.ctx("bob"));
    let key = create(&world, &alice, new_key(CredentialKind::S3))
        .await
        .credential
        .key_id;
    let err = revoke_access_key(&world.services, &bob, key.as_str())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let mut other_tenant = world.admin_ctx("root");
    other_tenant.tenant = world.other_tenant();
    let err = revoke_access_key(&world.services, &other_tenant, key.as_str())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert!(stored(&world, &key).await.is_some(), "still active");

    revoke_access_key(&world.services, &alice, key.as_str())
        .await
        .unwrap();
    assert!(stored(&world, &key).await.is_none());
    let events = world.uow.events_of(EventKind::AccessKeyRevoked).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["owner"], "alice");
    let again = revoke_access_key(&world.services, &alice, key.as_str())
        .await
        .unwrap_err();
    assert_eq!(again.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_tenant_admin_revokes_with_the_admin_scope_only() {
    let Setup { world, .. } = setup().await;
    let alice = world.ctx("alice");
    let key = create(&world, &alice, new_key(CredentialKind::Webdav))
        .await
        .credential
        .key_id;
    let mut admin_without_scope = world.admin_ctx("root");
    admin_without_scope.scopes = [Scope::Read, Scope::Write].into();
    let err = revoke_access_key(&world.services, &admin_without_scope, key.as_str())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    revoke_access_key(&world.services, &world.admin_ctx("root"), key.as_str())
        .await
        .unwrap();
    assert!(stored(&world, &key).await.is_none());
}

#[tokio::test]
async fn a_malformed_key_id_is_400() {
    let Setup { world, .. } = setup().await;
    let err = revoke_access_key(&world.services, &world.ctx("alice"), "AKIA-not-ours")
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}
