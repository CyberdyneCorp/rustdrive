//! One function per conformance case. Each panics with a descriptive message on failure.

use rustdrive_application::{BlobError, BlobStore, ByteRange, CompletedPart};

use crate::data::{collect, once, pattern, pattern_stream, verify_pattern};
use crate::unique_prefix;

const MIB: u64 = 1024 * 1024;

async fn put_pattern(store: &dyn BlobStore, key: &str, len: u64) {
    store
        .put(key, pattern_stream(0, len), len)
        .await
        .unwrap_or_else(|e| panic!("put {key}: {e}"));
}

fn assert_not_found<T: std::fmt::Debug>(result: Result<T, BlobError>, what: &str) {
    match result {
        Err(BlobError::NotFound) => {}
        other => panic!("{what}: expected NotFound, got {other:?}"),
    }
}

/// Put then get returns identical bytes (10 MiB, streamed).
pub async fn round_trip(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("round_trip"));
    put_pattern(store, &key, 10 * MIB).await;
    let body = store.get(&key).await.expect("get");
    assert_eq!(verify_pattern(body, 0).await, Ok(10 * MIB));
    assert_eq!(store.head(&key).await.expect("head").size, 10 * MIB);
    store.delete(&key).await.expect("delete");
}

/// Get and head of a missing key return a typed not-found result.
pub async fn missing_object(store: &dyn BlobStore) {
    let key = format!("{}absent", unique_prefix("missing_object"));
    assert_not_found(store.get(&key).await.map(|_| ()), "get");
    assert_not_found(store.head(&key).await, "head");
}

/// A range in the middle returns exactly those bytes.
pub async fn range_middle(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("range_middle"));
    put_pattern(store, &key, 5 * MIB).await;
    let range = ByteRange::new(MIB, 2 * MIB - 1).expect("range");
    let body = store.get_range(&key, range).await.expect("get_range");
    assert_eq!(verify_pattern(body, MIB).await, Ok(MIB));
    store.delete(&key).await.expect("delete");
}

/// A range starting past the end is not satisfiable.
pub async fn range_past_end(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("range_past_end"));
    put_pattern(store, &key, 5 * MIB).await;
    let range = ByteRange::new(6 * MIB, 7 * MIB).expect("range");
    match store.get_range(&key, range).await {
        Err(BlobError::RangeNotSatisfiable) => {}
        Err(e) => panic!("expected RangeNotSatisfiable, got {e}"),
        Ok(_) => panic!("expected RangeNotSatisfiable, got a body"),
    }
    store.delete(&key).await.expect("delete");
}

/// A range that runs past the end is truncated to the object's end.
pub async fn range_truncated_at_end(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("range_truncated_at_end"));
    put_pattern(store, &key, 1000).await;
    let range = ByteRange::new(900, 5000).expect("range");
    let body = store.get_range(&key, range).await.expect("get_range");
    assert_eq!(verify_pattern(body, 900).await, Ok(100));
    store.delete(&key).await.expect("delete");
}

/// Deleting twice succeeds; the key is gone afterwards.
pub async fn delete_is_idempotent(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("delete_is_idempotent"));
    put_pattern(store, &key, 10).await;
    store.delete(&key).await.expect("first delete");
    store.delete(&key).await.expect("second delete");
    assert_not_found(store.head(&key).await, "head after delete");
}

/// Listing returns only keys under the prefix, in key order, across pages.
pub async fn list_prefix_pages_in_key_order(store: &dyn BlobStore) {
    let prefix = unique_prefix("list_prefix");
    let names = ["a", "b", "c", "d", "e"];
    for name in names {
        put_pattern(store, &format!("{prefix}{name}"), 3).await;
    }
    put_pattern(store, &format!("{prefix}-outside"), 3).await;
    let mut seen = Vec::new();
    let mut next = None;
    loop {
        let page = store
            .list_prefix(&prefix, next, 2)
            .await
            .expect("list_prefix");
        assert!(page.objects.len() <= 2, "page larger than the limit");
        seen.extend(page.objects.into_iter().map(|o| o.key));
        next = page.next;
        if next.is_none() {
            break;
        }
    }
    let mut expected: Vec<String> = names.iter().map(|n| format!("{prefix}{n}")).collect();
    expected.insert(0, format!("{prefix}-outside"));
    expected.sort();
    assert_eq!(seen, expected);
    for key in expected {
        store.delete(&key).await.expect("delete");
    }
}

/// Server-side copy, then deleting the source, leaves the destination intact.
pub async fn copy_staging_to_content(store: &dyn BlobStore) {
    let prefix = unique_prefix("copy");
    let (staging, content) = (format!("{prefix}staging"), format!("{prefix}content"));
    put_pattern(store, &staging, MIB + 17).await;
    store.copy(&staging, &content).await.expect("copy");
    store.delete(&staging).await.expect("delete staging");
    let body = store.get(&content).await.expect("get content");
    assert_eq!(verify_pattern(body, 0).await, Ok(MIB + 17));
    assert_not_found(store.head(&staging).await, "head staging");
    store.delete(&content).await.expect("delete content");
}

/// Uploads `total` bytes in parts of `part` bytes and returns the completed parts.
async fn upload_parts(
    store: &dyn BlobStore,
    key: &str,
    upload: &rustdrive_application::UploadId,
    total: u64,
    part: u64,
) -> Vec<CompletedPart> {
    let mut parts = Vec::new();
    let mut offset = 0;
    let mut number = 1u16;
    while offset < total {
        let len = part.min(total - offset);
        let done = store
            .upload_part(key, upload, number, pattern_stream(offset, len), len)
            .await
            .unwrap_or_else(|e| panic!("upload part {number}: {e}"));
        parts.push(done);
        offset += len;
        number += 1;
    }
    parts
}

/// A completed multipart upload reads back as one object.
pub async fn multipart_round_trip(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("multipart_round_trip"));
    let upload = store.create_multipart(&key).await.expect("create");
    let parts = upload_parts(store, &key, &upload, 12 * MIB + 5, 5 * MIB).await;
    store
        .complete_multipart(&key, &upload, parts)
        .await
        .expect("complete");
    let body = store.get(&key).await.expect("get");
    assert_eq!(verify_pattern(body, 0).await, Ok(12 * MIB + 5));
    store.delete(&key).await.expect("delete");
}

/// Uploaded parts stay invisible until the upload is completed.
pub async fn multipart_incomplete_is_invisible(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("multipart_incomplete"));
    let upload = store.create_multipart(&key).await.expect("create");
    upload_parts(store, &key, &upload, 10 * MIB, 5 * MIB).await;
    assert_not_found(store.head(&key).await, "head before complete");
    let listed = store
        .list_prefix(&key, None, 10)
        .await
        .expect("list_prefix");
    assert!(listed.objects.is_empty(), "incomplete upload was listed");
    store.abort_multipart(&key, &upload).await.expect("abort");
}

/// After an abort, completing fails and the key stays absent.
pub async fn multipart_abort(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("multipart_abort"));
    let upload = store.create_multipart(&key).await.expect("create");
    let parts = upload_parts(store, &key, &upload, 5 * MIB, 5 * MIB).await;
    store.abort_multipart(&key, &upload).await.expect("abort");
    assert!(
        store
            .complete_multipart(&key, &upload, parts)
            .await
            .is_err(),
        "complete after abort succeeded"
    );
    assert_not_found(store.head(&key).await, "head after abort");
}

/// A second put under the same key replaces the first.
pub async fn put_replaces_existing(store: &dyn BlobStore) {
    let key = format!("{}object", unique_prefix("put_replaces_existing"));
    store
        .put(&key, once(b"first".to_vec()), 5)
        .await
        .expect("put 1");
    store
        .put(&key, once(b"second!".to_vec()), 7)
        .await
        .expect("put 2");
    let body = collect(store.get(&key).await.expect("get"))
        .await
        .expect("collect");
    assert_eq!(body, b"second!");
    store.delete(&key).await.expect("delete");
}

/// Streams a large multipart upload and reads it back, without buffering either side.
/// The caller measures memory around this call (see the adapter's conformance test).
pub async fn large_multipart(store: &dyn BlobStore, total: u64, part: u64) {
    let key = format!("{}object", unique_prefix("large_multipart"));
    let upload = store.create_multipart(&key).await.expect("create");
    let parts = upload_parts(store, &key, &upload, total, part).await;
    store
        .complete_multipart(&key, &upload, parts)
        .await
        .expect("complete");
    let body = store.get(&key).await.expect("get");
    assert_eq!(verify_pattern(body, 0).await, Ok(total));
    store.delete(&key).await.expect("delete");
}

/// Sanity check of the pattern helpers, so a broken generator cannot hide store bugs.
pub fn pattern_is_deterministic() {
    assert_eq!(pattern(1000, 64), pattern(1000, 64));
    assert_ne!(pattern(0, 64), pattern(64, 64));
}
