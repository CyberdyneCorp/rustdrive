//! S3 writes over the fakes.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use rustdrive_domain::{EventKind, MetadataWriter, Node, NodeKind, UploadTarget};

use super::*;
use crate::content::{ContentKeys, MIN_PART_SIZE};
use crate::credentials::{CredentialScope, Principal};
use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeSingletonLock, FakeWorld};
use crate::jobs::SingletonTask;
use crate::ports::blob_store::ByteStream;
use crate::ports::multipart_repo::OrphanedPart;
use crate::ports::{BlobStore, SingletonLock};
use crate::usecases::Services;
use crate::usecases::download::{locate, open};
use crate::usecases::metadata::{WriteMetadata, get_metadata, write_metadata};
use crate::usecases::upload::testing::provision_keys;
use crate::usecases::upload::{ReuseContent, StreamUpload, reuse_content, stream_upload};

const WEEK: Duration = Duration::from_hours(168);

struct Env {
    world: FakeWorld,
    root: Node,
    alice: Principal,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let alice = world.principal("alice", CredentialScope::UNRESTRICTED);
    Env { world, root, alice }
}

/// The same fakes behind a second process: its own key cache, so nothing in memory is shared.
fn second_node(world: &FakeWorld) -> Services {
    Services {
        keys: ContentKeys::new(world.kms.clone()),
        ..world.services.clone()
    }
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i % 251).unwrap().wrapping_add(seed))
        .collect()
}

fn body(data: &[u8]) -> ByteStream {
    let pieces: Vec<_> = data
        .chunks(64 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures::stream::iter(pieces))
}

async fn create(env: &Env, key: &str, metadata: ObjectMetadata) -> UploadRef {
    let cmd = NewMultipart {
        root: env.root.clone(),
        key: key.into(),
        mime_type: Some("text/plain".into()),
        metadata,
        expiry: WEEK,
    };
    let upload = create_multipart(&env.world.services, &env.alice, cmd)
        .await
        .unwrap();
    UploadRef {
        upload: upload.id,
        root: env.root.id,
        key: key.into(),
    }
}

async fn part(
    s: &Services,
    env: &Env,
    upload: &UploadRef,
    number: u16,
    data: &[u8],
) -> RequestedPart {
    let cmd = NewPart {
        upload: upload.clone(),
        number,
        body: body(data),
    };
    let stored = upload_part(s, &env.alice, cmd).await.unwrap();
    RequestedPart {
        number,
        etag: format!("\"{}\"", stored.etag),
    }
}

async fn complete(
    s: &Services,
    env: &Env,
    upload: &UploadRef,
    parts: Vec<RequestedPart>,
) -> Result<crate::usecases::upload::Uploaded, CompleteError> {
    let cmd = CompleteMultipart {
        upload: upload.clone(),
        parts,
    };
    complete_multipart(s, &env.alice, cmd).await
}

async fn content(env: &Env, node: &Node) -> Vec<u8> {
    let file = locate(&env.world.services, &env.alice.ctx, node.id, None)
        .await
        .unwrap();
    let opened = open(&env.world.services, &file, None).await.unwrap();
    let chunks: Vec<Bytes> = opened.body.try_collect().await.unwrap();
    chunks.concat()
}

async fn tick_expiry(world: &FakeWorld) {
    let task = MultipartExpiry::new(world.uow.clone(), world.blobs.clone(), world.clock.clone());
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

/// Staged part objects still in the blob store.
async fn staged_parts(world: &FakeWorld) -> Vec<String> {
    let state = world.uow.state().await;
    let mut keys: Vec<String> = state
        .s3_multipart
        .parts
        .values()
        .map(|p| p.staging_key.clone())
        .chain(
            state
                .s3_multipart
                .orphans
                .iter()
                .map(|o| o.staging_key.clone()),
        )
        .filter(|k| world.blobs.object(k).is_some())
        .collect();
    keys.sort();
    keys
}

fn code(err: &CompleteError) -> Option<ErrorCode> {
    match err {
        CompleteError::App(e) => Some(e.code()),
        CompleteError::Parts(_) => None,
    }
}

#[tokio::test]
async fn parts_sent_out_of_order_through_two_nodes_and_resent_assemble_in_order() {
    let mut env = env().await;
    // Over the simple limit, so completion drives the streaming resumable path.
    env.world.services.settings.simple_upload_max_bytes = 1024 * 1024;
    let other = second_node(&env.world);
    let upload = create(&env, "docs/report.txt", ObjectMetadata::default()).await;
    let one = pattern(MIN_PART_SIZE, 1);
    let two = pattern(MIN_PART_SIZE, 2);
    let three = pattern(1000, 3);

    let p3 = part(&other, &env, &upload, 3, &three).await;
    let earlier = part(
        &env.world.services,
        &env,
        &upload,
        1,
        &pattern(MIN_PART_SIZE, 9),
    )
    .await;
    let p2 = part(&other, &env, &upload, 2, &two).await;
    let p1 = part(&env.world.services, &env, &upload, 1, &one).await;
    assert_ne!(earlier.etag, p1.etag, "a resent part has a new ETag");
    assert_eq!(
        staged_parts(&env.world).await.len(),
        3,
        "the replaced object is gone"
    );

    let err = complete(&other, &env, &upload, vec![earlier, p2.clone(), p3.clone()])
        .await
        .unwrap_err();
    assert!(
        matches!(err, CompleteError::Parts(PartsError::InvalidPart)),
        "{err:?}"
    );

    let done = complete(&other, &env, &upload, vec![p1, p2, p3])
        .await
        .unwrap();
    assert_eq!(done.node.name.as_str(), "report.txt");
    assert_eq!(done.node.mime_type.as_deref(), Some("text/plain"));
    assert_eq!(content(&env, &done.node).await, [one, two, three].concat());
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        2,
        "docs/ and the file"
    );
    let state = env.world.uow.state().await;
    assert!(state.s3_multipart.uploads.is_empty());
    assert!(state.s3_multipart.parts.is_empty());
    drop(state);
    assert_eq!(staged_parts(&env.world).await, Vec::<String>::new());

    tick_expiry(&env.world).await;
    assert!(env.world.uow.state().await.s3_multipart.orphans.is_empty());
}

#[tokio::test]
async fn a_small_completion_is_a_simple_upload_with_metadata() {
    let env = env().await;
    let metadata = ObjectMetadata {
        meta: BTreeMap::from([("colour".into(), "blue".into())]),
        tags: BTreeMap::from([("team".into(), "red".into())]),
    };
    let upload = create(&env, "a.txt", metadata.clone()).await;
    let p1 = part(&env.world.services, &env, &upload, 1, b"hello").await;
    let done = complete(&env.world.services, &env, &upload, vec![p1])
        .await
        .unwrap();

    assert_eq!(content(&env, &done.node).await, b"hello");
    let stored = object_metadata(&env.world.services, &env.alice, done.node.id)
        .await
        .unwrap();
    assert_eq!(stored, metadata);
    let tags = get_metadata(
        &env.world.services,
        &env.alice.ctx,
        done.node.id,
        TAGS_NAMESPACE,
    )
    .await
    .unwrap();
    assert_eq!(tags.doc.as_map()["team"], "red", "REST reads the tags");
}

#[tokio::test]
async fn completion_checks_the_parts_it_is_given() {
    let env = env().await;
    let upload = create(&env, "a.bin", ObjectMetadata::default()).await;
    let s = &env.world.services;
    let p1 = part(s, &env, &upload, 1, b"small").await;
    let p2 = part(s, &env, &upload, 2, b"last").await;

    let cases = [
        (vec![], PartsError::Empty),
        (vec![p2.clone(), p1.clone()], PartsError::InvalidPartOrder),
        (vec![p1.clone(), p2.clone()], PartsError::EntityTooSmall),
        (
            vec![RequestedPart {
                number: 4,
                etag: p1.etag.clone(),
            }],
            PartsError::InvalidPart,
        ),
    ];
    for (parts, expected) in cases {
        let err = complete(s, &env, &upload, parts).await.unwrap_err();
        assert!(
            matches!(err, CompleteError::Parts(e) if e == expected),
            "{err:?}"
        );
    }
    // Nothing was consumed: the upload still completes.
    complete(s, &env, &upload, vec![p2]).await.unwrap();
}

#[tokio::test]
async fn abort_leaves_no_node_version_or_staged_object() {
    let env = env().await;
    let upload = create(&env, "gone/a.txt", ObjectMetadata::default()).await;
    let s = &env.world.services;
    part(s, &env, &upload, 1, b"one").await;
    part(s, &env, &upload, 2, b"two").await;

    abort_multipart(s, &env.alice, &upload).await.unwrap();
    let state = env.world.uow.state().await;
    assert!(state.s3_multipart.uploads.is_empty());
    assert!(state.s3_multipart.parts.is_empty());
    assert!(state.versions.versions.is_empty());
    assert!(
        state
            .tree
            .nodes
            .values()
            .all(|n| n.kind != NodeKind::File && n.name.as_str() != "gone"),
        "no file, and no folder was created for the key"
    );
    drop(state);
    assert_eq!(staged_parts(&env.world).await, Vec::<String>::new());

    let err = abort_multipart(s, &env.alice, &upload).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = complete(s, &env, &upload, vec![]).await.unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::NotFound));
}

#[tokio::test]
async fn expiry_forgets_expired_uploads_and_sweeps_orphaned_objects() {
    let env = env().await;
    let s = &env.world.services;
    let old = create(&env, "old.txt", ObjectMetadata::default()).await;
    part(s, &env, &old, 1, b"old").await;
    env.world.clock.advance(WEEK + Duration::from_secs(1));
    let fresh = create(&env, "fresh.txt", ObjectMetadata::default()).await;
    part(s, &env, &fresh, 1, b"fresh").await;
    // A part whose row went with its bucket's root (the database cascade).
    let orphan = "staging/orphaned".to_owned();
    env.world.blobs.put(&orphan, body(b"x"), 1).await.unwrap();
    env.world
        .uow
        .shared_state()
        .lock()
        .await
        .s3_multipart
        .orphans
        .insert(OrphanedPart {
            tenant: env.world.tenant(),
            staging_key: orphan.clone(),
        });

    tick_expiry(&env.world).await;

    let state = env.world.uow.state().await;
    let left: Vec<_> = state
        .s3_multipart
        .uploads
        .values()
        .map(|u| u.key.clone())
        .collect();
    assert_eq!(left, ["fresh.txt"]);
    assert!(state.s3_multipart.orphans.is_empty());
    drop(state);
    assert!(env.world.blobs.object(&orphan).is_none());
    assert_eq!(
        staged_parts(&env.world).await.len(),
        1,
        "the fresh upload's part"
    );
}

#[tokio::test]
async fn uploads_are_their_creators_own() {
    let env = env().await;
    let upload = create(&env, "a.txt", ObjectMetadata::default()).await;
    let bob = env.world.principal("bob", CredentialScope::UNRESTRICTED);
    let s = &env.world.services;

    let err = abort_multipart(s, &bob, &upload).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let elsewhere = UploadRef {
        key: "b.txt".into(),
        ..upload.clone()
    };
    let err = abort_multipart(s, &env.alice, &elsewhere)
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::NotFound,
        "the key is part of the upload's name"
    );
    let listing = UploadListing {
        prefix: String::new(),
        key_marker: None,
        id_marker: None,
        max: 10,
    };
    let listed = list_uploads(s, &bob, &env.root, &listing).await;
    assert!(listed.map_or(true, |l| l.uploads.is_empty()));
}

#[tokio::test]
async fn uploads_list_by_key_from_the_markers() {
    let env = env().await;
    let s = &env.world.services;
    let a = create(&env, "a.txt", ObjectMetadata::default()).await;
    let b1 = create(&env, "b.txt", ObjectMetadata::default()).await;
    let b2 = create(&env, "b.txt", ObjectMetadata::default()).await;
    create(&env, "c/d.txt", ObjectMetadata::default()).await;
    let (b_first, b_second) = if b1.upload < b2.upload {
        (b1, b2)
    } else {
        (b2, b1)
    };

    let mut listing = UploadListing {
        prefix: String::new(),
        key_marker: None,
        id_marker: None,
        max: 2,
    };
    let page = list_uploads(s, &env.alice, &env.root, &listing)
        .await
        .unwrap();
    let ids: Vec<_> = page.uploads.iter().map(|u| u.id).collect();
    assert_eq!(ids, [a.upload, b_first.upload]);
    assert!(page.truncated);

    listing.key_marker = Some("b.txt".into());
    listing.id_marker = Some(b_first.upload);
    let page = list_uploads(s, &env.alice, &env.root, &listing)
        .await
        .unwrap();
    let keys: Vec<_> = page
        .uploads
        .iter()
        .map(|u| (u.key.as_str(), u.id))
        .collect();
    assert_eq!(keys, [("b.txt", b_second.upload), ("c/d.txt", keys[1].1)]);

    listing = UploadListing {
        prefix: "c/".into(),
        key_marker: None,
        id_marker: None,
        max: 10,
    };
    let page = list_uploads(s, &env.alice, &env.root, &listing)
        .await
        .unwrap();
    assert_eq!(page.uploads.len(), 1);
    assert!(!page.truncated);
}

#[tokio::test]
async fn parts_list_in_pages() {
    let env = env().await;
    let s = &env.world.services;
    let upload = create(&env, "a.txt", ObjectMetadata::default()).await;
    for number in [3, 1, 2] {
        part(s, &env, &upload, number, b"x").await;
    }
    let page = list_parts(s, &env.alice, &upload, 0, 2).await.unwrap();
    let numbers: Vec<_> = page.parts.iter().map(|p| p.number).collect();
    assert_eq!(numbers, [1, 2]);
    assert_eq!(page.next_marker, Some(2));
    let page = list_parts(s, &env.alice, &upload, 2, 2).await.unwrap();
    assert_eq!(page.parts.len(), 1);
    assert_eq!(page.next_marker, None);
}

#[tokio::test]
async fn bad_part_numbers_and_read_only_credentials_are_refused() {
    let env = env().await;
    let s = &env.world.services;
    let upload = create(&env, "a.txt", ObjectMetadata::default()).await;
    for number in [0, MAX_PART_NUMBER + 1] {
        let cmd = NewPart {
            upload: upload.clone(),
            number,
            body: body(b"x"),
        };
        let err = upload_part(s, &env.alice, cmd).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);
    }

    let reader = env.world.principal(
        "alice",
        CredentialScope {
            read_only: true,
            root: None,
        },
    );
    let cmd = NewPart {
        upload: upload.clone(),
        number: 1,
        body: body(b"x"),
    };
    let err = upload_part(s, &reader, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
    let cmd = NewMultipart {
        root: env.root.clone(),
        key: "b.txt".into(),
        mime_type: None,
        metadata: ObjectMetadata::default(),
        expiry: WEEK,
    };
    let err = create_multipart(s, &reader, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
}

async fn put(env: &Env, key: &str, data: &[u8]) -> crate::usecases::upload::Uploaded {
    let s = &env.world.services;
    let target = write_target(s, &env.alice, &env.root, key, "s3.put_object")
        .await
        .unwrap();
    let cmd = StreamUpload {
        target,
        mime_type: "application/octet-stream".into(),
        len: data.len() as u64,
        body: body(data),
    };
    stream_upload(s, &env.alice.ctx, cmd).await.unwrap()
}

#[tokio::test]
async fn keys_create_missing_folders_and_overwrite_files() {
    let env = env().await;
    let first = put(&env, "x/y/z.txt", b"one").await;
    let second = put(&env, "x/y/z.txt", b"two").await;
    assert_eq!(first.node.id, second.node.id);
    assert_eq!(second.version.number, 2);
    assert_ne!(object_etag(&first.version), object_etag(&second.version));
    assert_eq!(content(&env, &second.node).await, b"two");

    let s = &env.world.services;
    let err = write_target(s, &env.alice, &env.root, "x/y", "s3.put_object")
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::NameConflict,
        "a folder is not overwritten"
    );
    let folder = ensure_folder(s, &env.alice, &env.root, "x/w/", "s3.put_object")
        .await
        .unwrap();
    assert_eq!(folder.kind, NodeKind::Folder);
    let again = ensure_folder(s, &env.alice, &env.root, "x/w/", "s3.put_object")
        .await
        .unwrap();
    assert_eq!(folder_etag(&folder), folder_etag(&again));
}

#[tokio::test]
async fn delete_trashes_files_and_empty_folder_markers_only() {
    let env = env().await;
    let s = &env.world.services;
    put(&env, "a/b.txt", b"b").await;
    ensure_folder(s, &env.alice, &env.root, "empty/", "s3.put_object")
        .await
        .unwrap();
    let op = "s3.delete_object";

    let cases = [
        ("missing.txt", Deleted::Nothing),
        ("a", Deleted::Nothing),
        ("a/", Deleted::Nothing),
        ("a/b.txt", Deleted::Trashed),
        ("a/b.txt", Deleted::Nothing),
        ("empty/", Deleted::Trashed),
    ];
    for (key, expected) in cases {
        let got = delete_key(s, &env.alice, &env.root, key, op).await.unwrap();
        assert_eq!(got, expected, "{key}");
    }
    assert_eq!(
        env.world.uow.events_of(EventKind::FileTrashed).await.len(),
        2
    );
}

#[tokio::test]
async fn tags_are_written_by_s3_and_only_read_by_rest() {
    let env = env().await;
    let s = &env.world.services;
    let file = put(&env, "a.txt", b"a").await.node;
    let tags = BTreeMap::from([("k".to_owned(), "v".to_owned())]);
    put_tags(s, &env.alice, file.id, tags.clone())
        .await
        .unwrap();
    assert_eq!(
        object_metadata(s, &env.alice, file.id).await.unwrap().tags,
        tags
    );

    let rest = WriteMetadata {
        node: file.id,
        namespace: TAGS_NAMESPACE.into(),
        writer: MetadataWriter::User,
        change: crate::usecases::metadata::Change::Replace(serde_json::json!({"k": "w"})),
    };
    let err = write_metadata(s, &env.alice.ctx, rest, |_| Ok(()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);

    put_tags(s, &env.alice, file.id, BTreeMap::new())
        .await
        .unwrap();
    let err = get_metadata(s, &env.alice.ctx, file.id, TAGS_NAMESPACE)
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::NotFound,
        "empty tags delete the document"
    );
    // Deleting tags that are not there is fine.
    put_tags(s, &env.alice, file.id, BTreeMap::new())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_replacing_write_drops_metadata_it_does_not_carry() {
    let env = env().await;
    let s = &env.world.services;
    let file = put(&env, "a.txt", b"a").await.node;
    let first = ObjectMetadata {
        meta: BTreeMap::from([("a".into(), "1".into())]),
        tags: BTreeMap::from([("t".into(), "1".into())]),
    };
    apply_metadata(s, &env.alice, file.id, false, &first)
        .await
        .unwrap();
    let second = ObjectMetadata {
        meta: BTreeMap::from([("b".into(), "2".into())]),
        tags: BTreeMap::new(),
    };
    apply_metadata(s, &env.alice, file.id, true, &second)
        .await
        .unwrap();
    assert_eq!(
        object_metadata(s, &env.alice, file.id).await.unwrap(),
        second
    );
}

#[tokio::test]
async fn an_unreadable_object_has_no_metadata() {
    let env = env().await;
    let file = put(&env, "a.txt", b"a").await.node;
    let bob = env.world.principal("bob", CredentialScope::UNRESTRICTED);
    let err: AppError = object_metadata(&env.world.services, &bob, file.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_copy_reuses_the_source_blob_as_a_new_version() {
    let env = env().await;
    let s = &env.world.services;
    let source = put(&env, "a.txt", b"shared bytes").await;
    let existing = put(&env, "b.txt", b"old").await;
    let created_before = env.world.uow.events_of(EventKind::FileCreated).await.len();

    let target = write_target(s, &env.alice, &env.root, "b.txt", "s3.copy_object")
        .await
        .unwrap();
    let cmd = ReuseContent {
        source: source.node.id,
        target,
    };
    let copied = reuse_content(s, &env.alice.ctx, cmd).await.unwrap();
    assert_eq!(copied.node.id, existing.node.id);
    assert_eq!(copied.version.number, 2);
    assert_eq!(
        copied.version.blob, source.version.blob,
        "no bytes are copied"
    );
    assert_eq!(content(&env, &copied.node).await, b"shared bytes");
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        created_before
    );
    assert_eq!(
        env.world
            .uow
            .events_of(EventKind::VersionCreated)
            .await
            .len(),
        1,
        "as for a REST upload of a new version"
    );

    let bob = env.world.ctx("bob");
    let cmd = ReuseContent {
        source: source.node.id,
        target: UploadTarget::NewVersion {
            file: existing.node.id,
        },
    };
    let err = reuse_content(s, &bob, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "an unreadable source");
}
