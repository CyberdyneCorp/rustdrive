//! The tus resume cache: keys follow the local file and the destination, and resume points
//! come from the real `/v1/uploads` routes over fakes (offset after an interruption, a
//! terminated upload forgotten).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[allow(
    dead_code,
    reason = "this binary serves the router only; the document helpers are unused"
)]
mod support;

use std::path::Path;
use std::time::Duration;

use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_client::resume::{ResumeCache, ResumeKey, ResumePoint};
use rustdrive_client::{Client, NewUpload, UploadTarget};
use uuid::Uuid;

const MEMBER: &str = "member-token";

/// A member's client and the root folder of their personal drive.
async fn member_client() -> (Client, Uuid) {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    let base = support::serve(world.services, auth).await;
    (
        Client::new(&base).unwrap().with_token(MEMBER),
        root.id.as_uuid(),
    )
}

fn new_file(parent_id: Uuid, name: &str) -> UploadTarget {
    UploadTarget::NewFile {
        parent_id,
        name: name.into(),
    }
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn keys_change_with_the_content_and_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.bin");
    write(&path, b"first");
    let target = new_file(Uuid::from_u128(1), "a.bin");
    let key = ResumeKey::for_file("https://drive.example/", &path, &target).unwrap();
    assert_eq!(key.server, "https://drive.example");
    assert_eq!(key.size, 5);
    assert_eq!(key.path, path.canonicalize().unwrap());

    let elsewhere = ResumeKey::for_file(
        "https://drive.example",
        &path,
        &new_file(Uuid::from_u128(2), "a.bin"),
    )
    .unwrap();
    assert_ne!(key, elsewhere, "another destination is another upload");

    write(&path, b"other");
    let edited = ResumeKey::for_file("https://drive.example", &path, &target).unwrap();
    assert_ne!(key.sha256, edited.sha256, "same size, new content");
    assert_ne!(key, edited);
}

#[test]
fn the_cache_remembers_forgets_and_prunes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.bin");
    write(&file, b"abc");
    let cache = ResumeCache::new(dir.path().join("cache").join("uploads.json"));
    let a = ResumeKey::for_file("https://d", &file, &new_file(Uuid::nil(), "a")).unwrap();
    let b = ResumeKey::for_file("https://d", &file, &new_file(Uuid::nil(), "b")).unwrap();

    assert_eq!(cache.get(&a).unwrap(), None);
    cache.insert(&a, Uuid::from_u128(1)).unwrap();
    cache.insert(&b, Uuid::from_u128(2)).unwrap();
    cache.insert(&a, Uuid::from_u128(3)).unwrap();
    assert_eq!(cache.get(&a).unwrap(), Some(Uuid::from_u128(3)), "replaced");
    assert_eq!(cache.get(&b).unwrap(), Some(Uuid::from_u128(2)));

    cache.remove(&a).unwrap();
    assert_eq!(cache.get(&a).unwrap(), None);
    // Ages count whole seconds: a prune of age zero keeps an entry only within the second it
    // was created, which a slow runner can cross between the insert and the prune.
    assert_eq!(
        cache.prune_older_than(Duration::from_secs(3_600)).unwrap(),
        0
    );
    std::thread::sleep(Duration::from_millis(1_100));
    assert_eq!(cache.prune_older_than(Duration::ZERO).unwrap(), 1);
    assert_eq!(cache.get(&b).unwrap(), None);
}

#[test]
fn a_damaged_cache_reads_as_empty_and_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.bin");
    write(&file, b"abc");
    let path = dir.path().join("uploads.json");
    write(&path, b"{\"uploads\": [tru");
    let cache = ResumeCache::new(&path);
    let key = ResumeKey::for_file("https://d", &file, &new_file(Uuid::nil(), "a")).unwrap();
    assert_eq!(cache.get(&key).unwrap(), None);
    cache.insert(&key, Uuid::from_u128(1)).unwrap();
    assert_eq!(cache.get(&key).unwrap(), Some(Uuid::from_u128(1)));
}

#[tokio::test]
async fn an_interrupted_upload_resumes_from_the_server_offset() {
    let (client, root) = member_client().await;
    let chunk = usize::try_from(
        client
            .upload_options()
            .await
            .unwrap()
            .chunk_multiple
            .unwrap(),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let content: Vec<u8> = (0..chunk + 10)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    write(&path, &content);
    let target = new_file(root, "big.bin");
    let key = ResumeKey::for_file("http://server", &path, &target).unwrap();
    let cache = ResumeCache::new(dir.path().join("uploads.json"));
    assert_eq!(cache.resume_point(&client, &key).await.unwrap(), None);

    // The first run creates the upload, records it, sends one chunk and is interrupted.
    let upload = NewUpload {
        target,
        length: key.size,
        mime_type: None,
    };
    let upload_id = client.create_upload(&upload).await.unwrap();
    cache.insert(&key, upload_id).unwrap();
    client
        .append_chunk(upload_id, 0, content[..chunk].to_vec())
        .await
        .unwrap();

    // The rerun finds it and continues where the server stopped.
    let point = cache.resume_point(&client, &key).await.unwrap();
    assert_eq!(
        point,
        Some(ResumePoint {
            upload_id,
            offset: chunk as u64
        })
    );
    let ack = client
        .append_chunk(upload_id, chunk as u64, content[chunk..].to_vec())
        .await
        .unwrap();
    assert!(ack.file_id.is_some(), "the upload completed");
    cache.remove(&key).unwrap();
    assert_eq!(cache.resume_point(&client, &key).await.unwrap(), None);
}

#[tokio::test]
async fn an_upload_the_server_no_longer_has_is_forgotten() {
    let (client, root) = member_client().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    write(&path, b"hello");
    let target = new_file(root, "a.txt");
    let key = ResumeKey::for_file("http://server", &path, &target).unwrap();
    let cache = ResumeCache::new(dir.path().join("uploads.json"));

    let upload_id = client
        .create_upload(&NewUpload {
            target,
            length: 5,
            mime_type: None,
        })
        .await
        .unwrap();
    cache.insert(&key, upload_id).unwrap();
    client.terminate_upload(upload_id).await.unwrap();

    assert_eq!(cache.resume_point(&client, &key).await.unwrap(), None);
    assert_eq!(cache.get(&key).unwrap(), None, "the stale entry is removed");
}

#[tokio::test]
async fn an_upload_of_another_length_is_not_resumed() {
    let (client, root) = member_client().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    write(&path, b"hello");
    let target = new_file(root, "a.txt");
    let key = ResumeKey::for_file("http://server", &path, &target).unwrap();
    let cache = ResumeCache::new(dir.path().join("uploads.json"));
    let upload_id = client
        .create_upload(&NewUpload {
            target,
            length: 6,
            mime_type: None,
        })
        .await
        .unwrap();
    cache.insert(&key, upload_id).unwrap();

    assert_eq!(cache.resume_point(&client, &key).await.unwrap(), None);
    assert_eq!(cache.get(&key).unwrap(), None);
}
