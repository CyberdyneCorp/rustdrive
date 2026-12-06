//! Upload use cases end to end over the fakes.

use std::time::Duration;

use bytes::Bytes;
use rustdrive_domain::{
    Blob, Drive, DriveId, DriveKind, EventKind, NewNode, Node, NodeId, NodeKind, NodeName,
    SubjectId, TenantId, UploadId, UploadState, UploadTarget,
};
use uuid::Uuid;

use super::testing::{provision_keys, provision_tenant_keys, upload_bytes, upload_to};
use super::*;
use crate::content::ContentKeys;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeSingletonLock, FakeWorld, test_tenant};
use crate::jobs::SingletonTask;
use crate::ports::SingletonLock;
use crate::ports::blob_store::ByteStream;
use crate::uow::UnitOfWork;
use crate::usecases::tree::{CreateFolder, create_folder};

const MIB: usize = 1024 * 1024;
const CHUNK: usize = 5 * MIB;

struct Env {
    world: FakeWorld,
    root: Node,
    ctx: RequestContext,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");
    Env { world, root, ctx }
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i % 251).unwrap().wrapping_add(seed))
        .collect()
}

/// `data` in 64 KiB pieces, as a network body arrives.
fn body(data: &[u8]) -> ByteStream {
    let pieces: Vec<_> = data
        .chunks(64 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures::stream::iter(pieces))
}

async fn blob_of(world: &FakeWorld, node: &Node) -> Blob {
    let state = world.uow.state().await;
    let version = &state.versions.versions[&node.current_version.unwrap()];
    state.blobs.blobs[&version.blob].clone()
}

/// The plaintext of `node`'s current version, decrypted from the stored object.
async fn read_file(world: &FakeWorld, node: &Node) -> Vec<u8> {
    let blob = blob_of(world, node).await;
    let mut tx = world.uow.begin().await.unwrap();
    let dek = world
        .services
        .keys
        .dek_for_blob(tx.tenants(), &blob)
        .await
        .unwrap();
    drop(tx);
    let raw = world
        .blobs
        .object(&blob.object_key)
        .expect("the blob is stored");
    rustdrive_crypto::decrypt(&dek, &raw).unwrap()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn staging_keys(world: &FakeWorld) -> Vec<String> {
    world
        .blobs
        .keys()
        .into_iter()
        .filter(|k| k.starts_with("staging/"))
        .collect()
}

async fn subfolder(env: &Env, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.into(),
    };
    create_folder(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap()
}

// --- simple upload ----------------------------------------------------------------------------

#[tokio::test]
async fn a_simple_upload_round_trips_and_stores_only_ciphertext() {
    let env = env().await;
    env.world
        .bind_hook("audit", rustdrive_domain::HookTrigger::PreCommit)
        .await;
    let data = b"quarterly report: revenue up. ".repeat(40_000); // ~1.2 MiB
    let cmd = SimpleUpload {
        target: target_from(Some(env.root.id), Some("report.txt".into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: body(&data),
    };

    let up = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap();

    assert_eq!(up.node.parent, Some(env.root.id));
    assert_eq!(up.node.kind, NodeKind::File);
    assert_eq!(up.node.size, data.len() as u64);
    assert_eq!(up.node.mime_type.as_deref(), Some("text/plain"));
    assert_eq!(up.node.current_version, Some(up.version.id));
    assert_eq!((up.version.number, up.version.size), (1, data.len() as u64));
    assert!(!up.starred);
    assert_eq!(read_file(&env.world, &up.node).await, data);

    let blob = blob_of(&env.world, &up.node).await;
    assert_eq!(blob.refcount, 1);
    assert!(blob.locator.is_some() && !blob.confidential);
    let raw = env.world.blobs.object(&blob.object_key).unwrap();
    assert!(
        !contains(&raw, b"quarterly report"),
        "plaintext reached storage"
    );
    assert_eq!(
        env.world.blobs.keys(),
        vec![blob.object_key.clone()],
        "staging is gone"
    );

    let events = env.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].node, Some(up.node.id));
    assert_eq!(events[0].payload["size"], data.len());
    assert_eq!(events[0].payload["version"], up.version.id.to_string());
    let runs = env.world.hooks.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].file.name, "report.txt");
    assert_eq!(runs[0].file.path, "/report.txt");
    assert_eq!(
        (runs[0].file.node_id, runs[0].file.version_id),
        (up.node.id, up.version.id),
        "the hook saw the IDs the commit used"
    );
}

#[tokio::test]
async fn the_same_content_in_two_folders_is_one_blob_with_two_references() {
    let env = env().await;
    let other = subfolder(&env, env.root.id, "Other").await;
    let data = pattern(3 * MIB, 1);
    let first = upload_bytes(&env.world, &env.ctx, env.root.id, "a.bin", &data).await;
    let written = env.world.blobs.calls().bytes_written;

    let second = upload_bytes(&env.world, &env.ctx, other.id, "b.bin", &data).await;

    assert_ne!(first.node.id, second.node.id);
    assert_eq!(first.version.blob, second.version.blob);
    assert_eq!(blob_of(&env.world, &second.node).await.refcount, 2);
    assert_eq!(
        env.world.blobs.calls().bytes_written,
        written,
        "known content is not written again"
    );
    assert_eq!(read_file(&env.world, &second.node).await, data);
}

/// A second tenant with its own keys and a personal drive for `subject`.
async fn other_tenant(world: &FakeWorld, subject: &str) -> (RequestContext, Node) {
    let tenant = TenantId::from_uuid(Uuid::from_u128(0xB));
    let at = crate::ports::Clock::now(&*world.clock);
    let mut row = test_tenant(tenant, at);
    row.short_id = "t1".into();
    let drive = DriveId::from_uuid(Uuid::from_u128(0xB0));
    let root = Node::root(
        tenant,
        drive,
        NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(0xB1)),
            kind: NodeKind::Folder,
            name: NodeName::parse("My Drive").unwrap(),
            created_by: SubjectId::new(subject),
            at,
        },
    );
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        state.tenants.tenants.insert(tenant, row);
        state.drives.drives.insert(
            drive,
            Drive {
                id: drive,
                tenant,
                kind: DriveKind::Personal {
                    owner: SubjectId::new(subject),
                },
                name: "My Drive".into(),
                slug: rustdrive_domain::DriveSlug::personal(drive),
                root: root.id,
                created_by: SubjectId::new(subject),
                created_at: at,
            },
        );
        state.tree.nodes.insert(root.id, root.clone());
    }
    provision_tenant_keys(world, tenant).await;
    let mut ctx = world.ctx(subject);
    ctx.tenant = tenant;
    (ctx, root)
}

#[tokio::test]
async fn tenants_never_share_blobs() {
    let env = env().await;
    let (bob, bob_root) = other_tenant(&env.world, "bob").await;
    let data = pattern(MIB, 2);
    let ours = upload_bytes(&env.world, &env.ctx, env.root.id, "a", &data).await;
    let theirs = upload_bytes(&env.world, &bob, bob_root.id, "a", &data).await;

    let (a, b) = (
        blob_of(&env.world, &ours.node).await,
        blob_of(&env.world, &theirs.node).await,
    );
    assert_ne!(a.id, b.id);
    assert_ne!(a.locator, b.locator);
    assert_ne!(a.object_key, b.object_key);
    assert_eq!((a.refcount, b.refcount), (1, 1));
    assert_eq!(read_file(&env.world, &theirs.node).await, data);
}

#[tokio::test]
async fn content_below_a_confidential_folder_never_dedups() {
    let env = env().await;
    let data = pattern(MIB, 3);
    let plain = upload_bytes(&env.world, &env.ctx, env.root.id, "a", &data).await;
    let secret = subfolder(&env, env.root.id, "Secret").await;
    let nested = subfolder(&env, secret.id, "Deeper").await;
    set_confidential(&env.world.services, &env.ctx, secret.id, true)
        .await
        .unwrap();

    let direct = upload_bytes(&env.world, &env.ctx, secret.id, "a", &data).await;
    let deeper = upload_bytes(&env.world, &env.ctx, nested.id, "a", &data).await;

    let blobs = [
        blob_of(&env.world, &plain.node).await,
        blob_of(&env.world, &direct.node).await,
        blob_of(&env.world, &deeper.node).await,
    ];
    assert_ne!(blobs[0].id, blobs[1].id);
    assert_ne!(blobs[1].id, blobs[2].id);
    for blob in &blobs[1..] {
        assert!(blob.confidential && blob.locator.is_none());
        assert_eq!(blob.refcount, 1);
    }
    assert_eq!(blobs[0].refcount, 1);
    assert_eq!(read_file(&env.world, &deeper.node).await, data);
}

#[tokio::test]
async fn a_new_version_replaces_the_current_one() {
    let env = env().await;
    let first = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"one").await;
    let target = target_from(None, None, Some(first.node.id)).unwrap();

    let second = upload_to(&env.world, &env.ctx, target, b"two!").await;

    assert_eq!(second.node.id, first.node.id);
    assert_eq!(second.version.number, 2);
    assert_eq!(second.node.size, 4);
    assert_eq!(second.node.revision, first.node.revision + 1);
    assert_eq!(read_file(&env.world, &second.node).await, b"two!");
    let state = env.world.uow.state().await;
    assert_eq!(state.tree.nodes[&first.node.id], second.node);
    let events = env.world.uow.events_of(EventKind::VersionCreated).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["number"], 2);
}

#[tokio::test]
async fn a_body_above_the_limit_is_413_and_stores_nothing() {
    let mut env = env().await;
    env.world.services.settings.simple_upload_max_bytes = 1000;
    let cmd = SimpleUpload {
        target: target_from(Some(env.root.id), Some("big".into()), None).unwrap(),
        mime_type: "application/octet-stream".into(),
        body: body(&pattern(1001, 0)),
    };

    let err = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert!(err.detail().contains("/v1/uploads"), "{}", err.detail());
    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        0
    );
}

#[tokio::test]
async fn a_taken_name_is_a_conflict_and_leaves_nothing_behind() {
    let env = env().await;
    upload_bytes(&env.world, &env.ctx, env.root.id, "a", b"first").await;
    let keys_before = env.world.blobs.keys();
    let cmd = SimpleUpload {
        target: target_from(Some(env.root.id), Some("a".into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: body(b"second"),
    };

    let err = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::NameConflict);
    assert_eq!(env.world.blobs.keys(), keys_before);
}

/// Spec "Failure before commit": a failed transaction leaves no visible file and no event,
/// and the client can retry.
#[tokio::test]
async fn a_failed_commit_leaves_no_file_no_event_and_can_be_retried() {
    let env = env().await;
    env.world.uow.fail_next_commit();
    let cmd = |data: &[u8]| SimpleUpload {
        target: target_from(Some(env.root.id), Some("a".into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: body(data),
    };

    let err = simple_upload(&env.world.services, &env.ctx, cmd(b"hello"))
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = env.world.uow.state().await;
    assert!(state.versions.versions.is_empty());
    assert!(state.blobs.blobs.is_empty());
    assert_eq!(state.tree.nodes.len(), 1, "only the drive root");
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        0
    );
    assert_eq!(staging_keys(&env.world), Vec::<String>::new());

    let up = simple_upload(&env.world.services, &env.ctx, cmd(b"hello"))
        .await
        .unwrap();
    assert_eq!(read_file(&env.world, &up.node).await, b"hello");
}

#[tokio::test]
async fn a_rejecting_pre_commit_hook_makes_nothing_visible() {
    let env = env().await;
    env.world
        .bind_hook("scanner", rustdrive_domain::HookTrigger::PreCommit)
        .await;
    env.world.hooks.reject_with("infected\u{7}");
    let cmd = SimpleUpload {
        target: target_from(Some(env.root.id), Some("a".into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: body(b"eicar"),
    };

    let err = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(
        err.extra(),
        Some(&crate::error::ProblemExtra::Reason("infected".into())),
        "control characters are removed"
    );
    let state = env.world.uow.state().await;
    assert!(state.versions.versions.is_empty());
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        0
    );
}

#[tokio::test]
async fn callers_without_write_access_are_refused() {
    let env = env().await;
    let drive = env.root.drive;
    env.world
        .authz
        .grant_drive("reader", drive, rustdrive_domain::Access::Read);

    for (subject, code) in [
        ("mallory", ErrorCode::NotFound),
        ("reader", ErrorCode::Forbidden),
    ] {
        let cmd = SimpleUpload {
            target: target_from(Some(env.root.id), Some("a".into()), None).unwrap(),
            mime_type: "text/plain".into(),
            body: body(b"x"),
        };
        let err = simple_upload(&env.world.services, &env.world.ctx(subject), cmd)
            .await
            .unwrap_err();
        assert_eq!(err.code(), code, "{subject}");
    }
    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
}

// --- resumable upload -------------------------------------------------------------------------

fn create(target: UploadTarget, length: usize) -> CreateUpload {
    CreateUpload {
        target,
        length: length as u64,
        mime_type: "application/octet-stream".into(),
    }
}

fn new_file(parent: NodeId, name: &str) -> UploadTarget {
    target_from(Some(parent), Some(name.into()), None).unwrap()
}

fn chunk(upload: UploadId, data: &[u8], range: std::ops::Range<usize>) -> Chunk {
    Chunk {
        upload,
        offset: range.start as u64,
        len: range.len() as u64,
        body: body(&data[range]),
    }
}

async fn append(
    s: &crate::Services,
    ctx: &RequestContext,
    id: UploadId,
    data: &[u8],
    range: std::ops::Range<usize>,
) -> Result<Progress, AppError> {
    append_chunk(s, ctx, chunk(id, data, range)).await
}

async fn file_node(world: &FakeWorld, id: NodeId) -> Node {
    world.uow.state().await.tree.nodes[&id].clone()
}

/// Another API node: the same database and blob store, its own key cache.
fn second_node(world: &FakeWorld) -> crate::Services {
    let mut services = world.services.clone();
    services.keys = ContentKeys::new(world.kms.clone());
    services
}

#[tokio::test]
async fn a_resumable_upload_continues_on_another_node_and_round_trips() {
    let env = env().await;
    let data = pattern(2 * CHUNK + 1234, 4);
    let node_a = &env.world.services;
    let node_b = second_node(&env.world);
    let created = create_upload(
        node_a,
        &env.ctx,
        create(new_file(env.root.id, "big.bin"), data.len()),
    )
    .await
    .unwrap();
    assert_eq!((created.offset, created.file), (0, None));

    let after_first = append(node_a, &env.ctx, created.id, &data, 0..CHUNK)
        .await
        .unwrap();
    assert_eq!(after_first.offset, CHUNK as u64);

    // Node A goes away; node B reports the stored offset and takes the rest.
    let progress = upload_progress(&node_b, &env.ctx, created.id)
        .await
        .unwrap();
    assert_eq!(progress.offset, CHUNK as u64);
    append(&node_b, &env.ctx, created.id, &data, CHUNK..2 * CHUNK)
        .await
        .unwrap();
    let done = append(&node_b, &env.ctx, created.id, &data, 2 * CHUNK..data.len())
        .await
        .unwrap();

    let file = done.file.expect("the final chunk commits the file");
    assert_eq!(done.offset, data.len() as u64);
    let node = file_node(&env.world, file).await;
    assert_eq!(node.name.as_str(), "big.bin");
    assert_eq!(node.size, data.len() as u64);
    assert_eq!(read_file(&env.world, &node).await, data);
    let blob = blob_of(&env.world, &node).await;
    assert!(blob.locator.is_some(), "tus content dedups by locator");
    assert_eq!(blob.refcount, 1);
    let raw = env.world.blobs.object(&blob.object_key).unwrap();
    assert!(!contains(&raw, &data[1000..1100]));
    assert!(staging_keys(&env.world).is_empty(), "staging is gone");
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        1
    );

    // HEAD after completion names the file.
    let head = upload_progress(node_a, &env.ctx, created.id).await.unwrap();
    assert_eq!((head.offset, head.file), (data.len() as u64, Some(file)));
}

#[tokio::test]
async fn the_sealed_state_holds_no_plaintext_hash_in_the_clear() {
    let env = env().await;
    let data = pattern(CHUNK + 10, 5);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();

    let stored = env.world.uow.state().await.uploads.uploads[&up.id].clone();
    let mut hasher = rustdrive_crypto::ResumableSha256::new();
    hasher.update(&data[..CHUNK]);
    let midstate = hasher.checkpoint().unwrap();
    assert_ne!(stored.sealed_state, Vec::<u8>::new());
    assert!(!contains(&stored.sealed_state, &midstate[1..33]));
    assert!(stored.multipart_id.is_some());
    assert_eq!(stored.parts.len(), 1);
}

#[tokio::test]
async fn a_chunk_at_the_wrong_offset_is_409_and_keeps_the_offset() {
    let env = env().await;
    let data = pattern(2 * CHUNK, 6);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();

    let err = append(s, &env.ctx, up.id, &data, 0..CHUNK)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::OffsetMismatch);
    let progress = upload_progress(s, &env.ctx, up.id).await.unwrap();
    assert_eq!(progress.offset, CHUNK as u64);
    let done = append(s, &env.ctx, up.id, &data, CHUNK..2 * CHUNK)
        .await
        .unwrap();
    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, data);
}

#[tokio::test]
async fn chunks_that_are_not_multiples_of_5_mib_are_refused_unless_last() {
    let env = env().await;
    let data = pattern(CHUNK + MIB, 7);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    let parts_before = env.world.blobs.calls().parts;

    let err = append(s, &env.ctx, up.id, &data, 0..MIB).await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_eq!(
        env.world.blobs.calls().parts,
        parts_before,
        "nothing stored"
    );
    assert_eq!(upload_progress(s, &env.ctx, up.id).await.unwrap().offset, 0);
    let err = append(s, &env.ctx, up.id, &data, 0..data.len())
        .await
        .map(|_| ());
    assert!(err.is_ok(), "one chunk of everything ends the upload");
}

#[tokio::test]
async fn a_short_final_chunk_is_accepted() {
    let env = env().await;
    let data = pattern(MIB, 8);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();

    let done = append(s, &env.ctx, up.id, &data, 0..MIB).await.unwrap();

    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, data);
}

#[tokio::test]
async fn a_chunk_past_the_length_is_413() {
    let env = env().await;
    let data = pattern(CHUNK, 9);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 10))
        .await
        .unwrap();
    let err = append(s, &env.ctx, up.id, &data, 0..CHUNK)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
}

#[tokio::test]
async fn a_body_that_differs_from_its_declared_length_is_refused() {
    let env = env().await;
    let data = pattern(150, 9);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 100))
        .await
        .unwrap();
    for sent in [&data[..50], &data[..]] {
        let chunk = Chunk {
            upload: up.id,
            offset: 0,
            len: 100,
            body: body(sent),
        };
        let err = append_chunk(s, &env.ctx, chunk).await.unwrap_err();
        assert_eq!(
            err.code(),
            ErrorCode::InvalidRequest,
            "{} bytes",
            sent.len()
        );
    }
    assert_eq!(upload_progress(s, &env.ctx, up.id).await.unwrap().offset, 0);
}

#[tokio::test]
async fn another_users_upload_is_not_found() {
    let env = env().await;
    let data = pattern(CHUNK, 10);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 2 * CHUNK))
        .await
        .unwrap();
    let mallory = env.world.ctx("mallory");
    let mut other_tenant = env.ctx.clone();
    other_tenant.tenant = env.world.other_tenant();

    for ctx in [&mallory, &other_tenant] {
        let err = append(s, ctx, up.id, &data, 0..CHUNK).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        let err = upload_progress(s, ctx, up.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        let err = terminate_upload(s, ctx, up.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
    assert_eq!(upload_progress(s, &env.ctx, up.id).await.unwrap().offset, 0);
}

#[tokio::test]
async fn creating_an_upload_checks_the_target_and_the_limit() {
    let mut env = env().await;
    let s = &env.world.services;
    let err = create_upload(
        s,
        &env.world.ctx("mallory"),
        create(new_file(env.root.id, "a"), 1),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    upload_bytes(&env.world, &env.ctx, env.root.id, "taken", b"x").await;
    let err = create_upload(s, &env.ctx, create(new_file(env.root.id, "taken"), 1))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);

    env.world.services.settings.upload_max_bytes = 10;
    let err = create_upload(
        &env.world.services,
        &env.ctx,
        create(new_file(env.root.id, "b"), 11),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert!(env.world.uow.state().await.uploads.uploads.is_empty());
}

#[tokio::test]
async fn a_zero_length_upload_commits_at_creation() {
    let env = env().await;
    let s = &env.world.services;
    let done = create_upload(s, &env.ctx, create(new_file(env.root.id, "empty"), 0))
        .await
        .unwrap();
    let node = file_node(&env.world, done.file.expect("committed")).await;
    assert_eq!(node.size, 0);
    assert_eq!(read_file(&env.world, &node).await, b"");
}

#[tokio::test]
async fn a_resumable_upload_of_known_content_reuses_its_blob() {
    let env = env().await;
    let data = pattern(CHUNK + 77, 11);
    let simple = upload_bytes(&env.world, &env.ctx, env.root.id, "a", &data).await;
    let objects = env.world.blobs.keys();
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "b"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();

    let done = append(s, &env.ctx, up.id, &data, CHUNK..data.len())
        .await
        .unwrap();

    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(blob_of(&env.world, &node).await.id, simple.version.blob);
    assert_eq!(blob_of(&env.world, &node).await.refcount, 2);
    assert_eq!(
        env.world.blobs.keys(),
        objects,
        "the staged copy is dropped"
    );
}

#[tokio::test]
async fn a_resumable_upload_into_a_confidential_folder_gets_its_own_blob() {
    let env = env().await;
    let data = pattern(100, 12);
    upload_bytes(&env.world, &env.ctx, env.root.id, "a", &data).await;
    let secret = subfolder(&env, env.root.id, "Secret").await;
    set_confidential(&env.world.services, &env.ctx, secret.id, true)
        .await
        .unwrap();
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(secret.id, "a"), data.len()))
        .await
        .unwrap();

    let done = append(s, &env.ctx, up.id, &data, 0..data.len())
        .await
        .unwrap();

    let node = file_node(&env.world, done.file.unwrap()).await;
    let blob = blob_of(&env.world, &node).await;
    assert!(blob.confidential && blob.locator.is_none());
    assert_eq!(blob.refcount, 1);
}

#[tokio::test]
async fn a_resumable_upload_adds_a_version_to_a_file() {
    let env = env().await;
    let first = upload_bytes(&env.world, &env.ctx, env.root.id, "a", b"v1").await;
    let s = &env.world.services;
    let target = target_from(None, None, Some(first.node.id)).unwrap();
    let up = create_upload(s, &env.ctx, create(target, 2)).await.unwrap();

    let done = append(s, &env.ctx, up.id, b"v2", 0..2).await.unwrap();

    assert_eq!(done.file, Some(first.node.id));
    let node = file_node(&env.world, first.node.id).await;
    assert_eq!(read_file(&env.world, &node).await, b"v2");
    assert_eq!(
        env.world
            .uow
            .events_of(EventKind::VersionCreated)
            .await
            .len(),
        1
    );
}

/// A commit that fails after every byte is stored keeps the upload `committing`; the client's
/// retry (`HEAD`) runs the commit again.
#[tokio::test]
async fn a_failed_commit_is_retried_by_the_next_head() {
    let env = env().await;
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 3))
        .await
        .unwrap();
    let blocker = upload_bytes(&env.world, &env.ctx, env.root.id, "a", b"other").await;

    let err = append(s, &env.ctx, up.id, b"abc", 0..3).await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::NameConflict);
    let stored = env.world.uow.state().await.uploads.uploads[&up.id].clone();
    assert_eq!(stored.state, UploadState::Committing);
    assert_eq!(stored.offset, 3);
    // The user moves the other file away; the retry commits.
    env.world
        .uow
        .shared_state()
        .lock()
        .await
        .tree
        .nodes
        .remove(&blocker.node.id);
    let done = upload_progress(s, &env.ctx, up.id).await.unwrap();
    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, b"abc");
    // An empty PATCH at the final offset answers the same.
    let patch = Chunk {
        upload: up.id,
        offset: 3,
        len: 0,
        body: body(b""),
    };
    assert_eq!(
        append_chunk(s, &env.ctx, patch).await.unwrap().file,
        done.file
    );
}

#[tokio::test]
async fn terminating_an_upload_releases_its_staging() {
    let env = env().await;
    let data = pattern(2 * CHUNK, 13);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();

    terminate_upload(s, &env.ctx, up.id).await.unwrap();

    let err = upload_progress(s, &env.ctx, up.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
    assert!(env.world.uow.state().await.uploads.uploads.is_empty());
}

#[tokio::test]
async fn the_expiry_singleton_removes_expired_uploads_only() {
    let env = env().await;
    let data = pattern(2 * CHUNK, 14);
    let s = &env.world.services;
    let stale = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, stale.id, &data, 0..CHUNK)
        .await
        .unwrap();
    let finished = create_upload(s, &env.ctx, create(new_file(env.root.id, "b"), 1))
        .await
        .unwrap();
    let finished = append(s, &env.ctx, finished.id, b"x", 0..1).await.unwrap();
    env.world.clock.advance(Duration::from_hours(23));
    let fresh = create_upload(s, &env.ctx, create(new_file(env.root.id, "c"), 1))
        .await
        .unwrap();
    env.world.clock.advance(Duration::from_hours(2));

    let task = UploadExpiry::new(
        env.world.uow.clone(),
        env.world.blobs.clone(),
        env.world.clock.clone(),
    );
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();

    let uploads = env.world.uow.state().await.uploads.uploads;
    assert_eq!(uploads.keys().copied().collect::<Vec<_>>(), [fresh.id]);
    assert!(staging_keys(&env.world).is_empty(), "staged parts are gone");
    let node = file_node(&env.world, finished.file.unwrap()).await;
    assert_eq!(
        read_file(&env.world, &node).await,
        b"x",
        "committed files stay"
    );
    assert_eq!(task.name(), "upload.expiry");
}

mod failures;
