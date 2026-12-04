//! The application's content pipeline against a real S3 store (`RUSTDRIVE_CONFORMANCE_*`,
//! skipped when unset): multipart staging with real 5 MiB parts, ciphertext at rest, and
//! segment-aligned range reads.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use rustdrive_application::content::{
    RangeSpec, StagingWriter, encrypt_to_staging, promote_staged, read_range,
};
use rustdrive_application::{BlobStore, ByteStream};
use rustdrive_crypto::{CipherKind, Dek, Header, Layout};
use rustdrive_domain::{Blob, BlobState, Cipher, KekVersion, TenantId, Timestamp};

const MARKER: &[u8] = b"plaintext marker that must never reach the store / ";

fn plaintext(len: usize) -> Vec<u8> {
    MARKER.iter().copied().cycle().take(len).collect()
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}/{nanos}-{}", std::process::id())
}

fn body(data: &[u8]) -> ByteStream {
    let chunks: Vec<_> = data
        .chunks(256 * 1024)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    Box::pin(futures::stream::iter(chunks))
}

fn blob_row(key: &str, size: u64, header: &Header) -> Blob {
    Blob {
        id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        tenant: TenantId::from_uuid("00000000-0000-0000-0000-00000000000a".parse().unwrap()),
        locator: None,
        object_key: key.to_owned(),
        size,
        refcount: 1,
        wrapped_dek: Some(Vec::new()),
        kek_version: KekVersion(1),
        cipher: Cipher::XChaCha20Poly1305,
        segment_size: header.segment_size(),
        confidential: true,
        state: BlobState::Active,
        created_at: Timestamp::UNIX_EPOCH,
    }
}

async fn read(
    store: &dyn BlobStore,
    blob: &Blob,
    dek: &Dek,
    range: std::ops::Range<u64>,
) -> Vec<u8> {
    let mut stream = read_range(store, blob, dek, range).await.unwrap();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.unwrap());
    }
    out
}

async fn raw(store: &dyn BlobStore, key: &str) -> Vec<u8> {
    let mut stream = store.get(key).await.unwrap();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.unwrap());
    }
    out
}

#[tokio::test]
async fn stored_objects_are_ciphertext_and_ranges_decrypt() {
    let Some(store) = common::store_from_env().await else {
        return;
    };
    let data = plaintext(12 << 20); // three parts of at least 5 MiB
    let dek = Dek::generate().unwrap();
    let header = Header::generate(CipherKind::XChaCha20Poly1305, 1).unwrap();
    let staging = unique("staging/test");
    let key = unique("t/test");

    let store: Arc<dyn BlobStore> = store.into();
    let staged = encrypt_to_staging(
        store.clone(),
        staging.clone(),
        &dek,
        header.clone(),
        body(&data),
        u64::MAX,
    )
    .await
    .unwrap();
    promote_staged(&*store, &staged, &key).await.unwrap();
    assert!(
        store.head(&staging).await.is_err(),
        "staging object removed"
    );

    let stored = raw(&*store, &key).await;
    assert_eq!(
        stored.len() as u64,
        Layout::of(&header).ciphertext_len(data.len() as u64)
    );
    assert_eq!(stored.len() as u64, staged.ciphertext_len);
    assert_eq!(&stored[..4], b"RDBL");
    assert!(
        !stored.windows(MARKER.len()).any(|w| w == MARKER),
        "the store holds plaintext"
    );

    let blob = blob_row(&key, data.len() as u64, &header);
    let len = data.len() as u64;
    let mib = 1u64 << 20;
    for range in [0..len, mib - 10..mib + 10, 5 * mib - 1..7 * mib + 1] {
        let got = read(&*store, &blob, &dek, range.clone()).await;
        assert_eq!(
            got,
            data[usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap()],
            "{range:?}"
        );
    }
    let suffix = RangeSpec::Suffix { len: 100 }.resolve(len).unwrap();
    assert_eq!(
        read(&*store, &blob, &dek, suffix).await,
        data[data.len() - 100..]
    );
    let err = read_range(&*store, &blob, &dek, len..len + 1)
        .await
        .err()
        .unwrap();
    assert_eq!(
        err.code(),
        rustdrive_application::ErrorCode::RangeNotSatisfiable
    );

    store.delete(&key).await.unwrap();
}

#[tokio::test]
async fn a_checkpointed_staging_upload_completes_on_a_second_writer() {
    let Some(store) = common::store_from_env().await else {
        return;
    };
    let data = plaintext((5 << 20) + 1234);
    let dek = Dek::generate().unwrap();
    let header = Header::generate(CipherKind::Aes256Gcm, 1).unwrap();
    let key = unique("staging/tus");

    let store: Arc<dyn BlobStore> = store.into();
    let mut first = StagingWriter::start(store.clone(), key.clone(), &dek, header.clone())
        .await
        .unwrap();
    first.write(&data[..5 << 20]).await.unwrap();
    let saved = first.checkpoint().await.unwrap();

    let mut second = StagingWriter::resume(store.clone(), key.clone(), saved, &dek).unwrap();
    second.write(&data[5 << 20..]).await.unwrap();
    second.finish().await.unwrap();

    let stored = raw(&*store, &key).await;
    assert_eq!(rustdrive_crypto::decrypt(&dek, &stored).unwrap(), data);
    store.delete(&key).await.unwrap();
}
