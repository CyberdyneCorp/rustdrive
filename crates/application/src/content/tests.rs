//! End-to-end tests of the content pipeline against the in-memory fakes.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use rustdrive_domain::{
    Blob, BlobId, Cipher, KekState, KekVersion, OrgId, Tenant, TenantId, TenantKek,
};
use uuid::Uuid;

use super::*;
use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeBlobStore, FakeKms, FakeWorld};
use crate::ports::blob_store::ByteStream;
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::{BlobStore, Kms};
use crate::uow::UnitOfWork;

const MASTER: &str = "master";

/// Counts KMS unwraps, to observe the key cache.
#[derive(Debug, Default)]
struct CountingKms {
    unwraps: AtomicUsize,
}

impl CountingKms {
    fn unwraps(&self) -> usize {
        self.unwraps.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Kms for CountingKms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        FakeKms.wrap(key, plaintext).await
    }
    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        self.unwraps.fetch_add(1, Ordering::SeqCst);
        FakeKms.unwrap(key, wrapped).await
    }
    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        FakeKms.random(len).await
    }
    async fn sign(&self, key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        FakeKms.sign(key, message).await
    }
    async fn public_key(&self, key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        FakeKms.public_key(key).await
    }
}

async fn wrapped(fill: u8) -> Vec<u8> {
    FakeKms
        .wrap(&KmsKeyId(MASTER.into()), &KeyMaterial::new(vec![fill; 32]))
        .await
        .unwrap()
}

fn kek_row(tenant: TenantId, version: u32, wrapped: Vec<u8>, world: &FakeWorld) -> TenantKek {
    TenantKek {
        tenant,
        version: KekVersion(version),
        wrapped: Some(wrapped),
        kms_key_id: MASTER.into(),
        state: KekState::Active,
        created_at: crate::ports::Clock::now(&*world.clock),
    }
}

/// A tenant whose secrets and KEK v1 are wrapped by the fake KMS. `n` varies every secret.
async fn provision(world: &FakeWorld, n: u8, cipher: Cipher) -> TenantId {
    let id = TenantId::from_uuid(Uuid::from_u128(0x100 + u128::from(n)));
    let tenant = Tenant {
        id,
        org: OrgId::new(format!("org-{n}")),
        name: format!("Org {n}"),
        short_id: format!("s{n}"),
        cipher,
        kms_key_id: MASTER.into(),
        convergence_secret_wrapped: wrapped(n.wrapping_mul(4)).await,
        locator_secret_wrapped: wrapped(n.wrapping_mul(4) + 1).await,
        object_secret_wrapped: wrapped(n.wrapping_mul(4) + 2).await,
        quota_bytes: None,
        created_at: crate::ports::Clock::now(&*world.clock),
    };
    let kek = kek_row(id, 1, wrapped(n.wrapping_mul(4) + 3).await, world);
    let mut tx = world.uow.begin().await.unwrap();
    tx.tenants().insert_if_absent(&tenant).await.unwrap();
    tx.tenants().insert_kek(&kek).await.unwrap();
    tx.commit().await.unwrap();
    id
}

async fn write_keys(world: &FakeWorld, keys: &ContentKeys, tenant: TenantId) -> WriteKeys {
    let mut tx = world.uow.begin().await.unwrap();
    keys.for_writing(tx.tenants(), tenant).await.unwrap()
}

fn body(chunks: Vec<Vec<u8>>) -> ByteStream {
    Box::pin(futures::stream::iter(
        chunks.into_iter().map(|c| Ok(Bytes::from(c))),
    ))
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

/// Small segments keep multi-segment content small.
fn small_header(keys: &WriteKeys) -> Header {
    keys.header().unwrap().with_segment_size(16).unwrap()
}

/// Encrypts `data` under a fresh random DEK into `key`, returning the blob row (not stored).
async fn stage(
    store: &Arc<FakeBlobStore>,
    keys: &WriteKeys,
    header: Header,
    data: &[u8],
) -> (Blob, Dek) {
    let dek = WriteKeys::random_dek().unwrap();
    let key = keys.random_object_key().unwrap();
    let staged = encrypt_to_staging(
        store.clone(),
        key.clone(),
        &dek,
        header,
        body(vec![data.to_vec()]),
        u64::MAX,
    )
    .await
    .unwrap();
    let blob = keys.blob(
        BlobId::from_uuid(Uuid::now_v7()),
        &staged,
        key,
        keys.wrap_dek(&dek).unwrap(),
        None,
        time::OffsetDateTime::UNIX_EPOCH,
    );
    (blob, dek)
}

async fn read_all(
    store: &dyn BlobStore,
    blob: &Blob,
    dek: &Dek,
    range: std::ops::Range<u64>,
) -> Result<Vec<u8>, AppError> {
    let mut stream = read_range(store, blob, dek, range).await?;
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}

// --- stored bytes, round trip, dedup -------------------------------------------------------

#[tokio::test]
async fn simple_upload_stores_ciphertext_and_dedups_by_locator() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let keys = &world.services.keys;
    let data = b"quarterly report: revenue up, costs down. ".repeat(40_000); // ~1.7 MiB
    let store = &*world.blobs;

    let mut ids = Vec::new();
    for _ in 0..2 {
        let write = write_keys(&world, keys, tenant).await;
        let hash = ContentHash::of(&data);
        let dek = write.convergent_dek(&hash);
        let staging = write.random_staging_key().unwrap();
        let staged = encrypt_to_staging(
            world.blobs.clone(),
            staging.clone(),
            &dek,
            write.header().unwrap(),
            body(data.chunks(100_000).map(<[u8]>::to_vec).collect()),
            32 << 20,
        )
        .await
        .unwrap();
        assert_eq!(
            (staged.hash, staged.plaintext_len),
            (hash, data.len() as u64)
        );
        let object_key = write.object_key(&hash);
        let locator = write.locator(&hash);
        let mut tx = world.uow.begin().await.unwrap();
        let existing = tx.blobs().find_by_locator(tenant, &locator).await.unwrap();
        if existing.is_some() {
            discard_staged(store, &staging).await.unwrap();
        } else {
            promote_staged(store, &staged, &object_key).await.unwrap();
        }
        let row = write.blob(
            BlobId::from_uuid(Uuid::now_v7()),
            &staged,
            object_key,
            write.wrap_dek(&dek).unwrap(),
            Some(locator),
            time::OffsetDateTime::UNIX_EPOCH,
        );
        let stored = tx.blobs().insert_or_get(&row).await.unwrap();
        tx.blobs().add_refs(tenant, stored.id, 1).await.unwrap();
        tx.commit().await.unwrap();
        ids.push(stored.id);
    }

    assert_eq!(ids[0], ids[1], "same content in one tenant is one blob");
    let state = world.uow.state().await;
    let blob = state.blobs.blobs[&ids[0]].clone();
    assert_eq!(blob.refcount, 2);
    assert!(!blob.confidential);
    assert_eq!(
        world.blobs.keys(),
        vec![blob.object_key.clone()],
        "staging is gone"
    );

    let raw = world.blobs.object(&blob.object_key).unwrap();
    assert_eq!(&raw[..4], b"RDBL");
    let sentence = b"quarterly report: revenue up, costs down. ";
    assert!(
        !raw.windows(sentence.len()).any(|w| w == sentence),
        "stored bytes contain plaintext"
    );

    let mut tx = world.uow.begin().await.unwrap();
    let dek = keys.dek_for_blob(tx.tenants(), &blob).await.unwrap();
    drop(tx);
    assert_eq!(
        read_all(store, &blob, &dek, 0..blob.size).await.unwrap(),
        data
    );
}

/// A convergent blob row for `data` (not stored).
fn convergent_row(write: &WriteKeys, data: &[u8], size: u64) -> Blob {
    let hash = ContentHash::of(data);
    let staged = StagedBlob {
        key: write.random_staging_key().unwrap(),
        hash,
        plaintext_len: size,
        ciphertext_len: size,
        segment_size: 1 << 20,
    };
    write.blob(
        BlobId::from_uuid(Uuid::now_v7()),
        &staged,
        write.object_key(&hash),
        write.wrap_dek(&write.convergent_dek(&hash)).unwrap(),
        Some(write.locator(&hash)),
        time::OffsetDateTime::UNIX_EPOCH,
    )
}

/// Regression: a shredded blob kept its locator, so the same content uploaded again deduped
/// onto it and could never be downloaded (`content_destroyed`).
#[tokio::test]
async fn content_uploaded_again_after_a_shred_is_a_new_blob() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let mut tx = world.uow.begin().await.unwrap();
    let first = tx
        .blobs()
        .insert_or_get(&convergent_row(&write, b"doc", 3))
        .await
        .unwrap();
    tx.blobs().destroy(tenant, first.id).await.unwrap();
    let locator = first.locator.clone().unwrap();
    assert_eq!(
        tx.blobs().find_by_locator(tenant, &locator).await.unwrap(),
        None
    );

    let again = convergent_row(&write, b"doc", 3);
    let stored = tx.blobs().insert_or_get(&again).await.unwrap();
    assert_eq!(stored.id, again.id);
    assert_eq!(stored.state, rustdrive_domain::BlobState::Active);
    // The new blob is readable.
    world
        .services
        .keys
        .dek_for_blob(tx.tenants(), &stored)
        .await
        .unwrap();
}

/// Regression: a live blob under a shredded KEK must not take part in dedup either.
#[tokio::test]
async fn blobs_under_a_destroyed_kek_never_dedup() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let mut tx = world.uow.begin().await.unwrap();
    let old = tx
        .blobs()
        .insert_or_get(&convergent_row(&write, b"doc", 3))
        .await
        .unwrap();
    tx.tenants()
        .set_kek_state(tenant, KekVersion(1), KekState::Destroyed)
        .await
        .unwrap();
    let locator = old.locator.clone().unwrap();
    assert_eq!(
        tx.blobs().find_by_locator(tenant, &locator).await.unwrap(),
        None
    );

    let fresh = convergent_row(&write, b"doc", 3);
    assert_eq!(tx.blobs().insert_or_get(&fresh).await.unwrap().id, fresh.id);
    let retired = tx.blobs().get(tenant, old.id).await.unwrap().unwrap();
    assert_eq!(retired.state, rustdrive_domain::BlobState::Destroyed);
    assert_eq!(retired.locator, None);
}

#[tokio::test]
async fn tenants_get_different_locators_object_keys_and_deks() {
    let world = FakeWorld::new();
    let a = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let b = provision(&world, 2, Cipher::XChaCha20Poly1305).await;
    let keys = &world.services.keys;
    let (ka, kb) = (
        write_keys(&world, keys, a).await,
        write_keys(&world, keys, b).await,
    );
    let hash = ContentHash::of(b"same bytes");

    assert_ne!(ka.locator(&hash), kb.locator(&hash));
    assert_ne!(ka.object_key(&hash), kb.object_key(&hash));
    assert_ne!(
        ka.convergent_dek(&hash).expose_secret(),
        kb.convergent_dek(&hash).expose_secret()
    );
    // A8: the locator and the object name are different HMACs.
    let hex = ka.locator(&hash).0.iter().fold(String::new(), |mut s, b| {
        let _ = std::fmt::Write::write_fmt(&mut s, format_args!("{b:02x}"));
        s
    });
    assert!(!ka.object_key(&hash).contains(&hex));
    assert!(ka.object_key(&hash).starts_with("t/s1/"));
    assert!(ka.staging_key("u1").starts_with("staging/s1/"));
}

#[tokio::test]
async fn aes_tenants_write_aes_blobs() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 3, Cipher::Aes256Gcm).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let data = pattern(100);
    let (blob, dek) = stage(&world.blobs, &write, small_header(&write), &data).await;
    assert_eq!(blob.cipher, Cipher::Aes256Gcm);
    let raw = world.blobs.object(&blob.object_key).unwrap();
    assert_eq!(raw[5], 2, "header names AES-256-GCM");
    assert_eq!(
        read_all(&*world.blobs, &blob, &dek, 0..100).await.unwrap(),
        data
    );
}

// --- ranges ---------------------------------------------------------------------------------

#[test]
fn range_specs_resolve_like_http() {
    let cases = [
        (
            RangeSpec::FromTo {
                start: 0,
                end_inclusive: 9,
            },
            100,
            Ok(0..10),
        ),
        (
            RangeSpec::FromTo {
                start: 90,
                end_inclusive: 500,
            },
            100,
            Ok(90..100),
        ),
        (
            RangeSpec::FromTo {
                start: 100,
                end_inclusive: 200,
            },
            100,
            Err(ErrorCode::RangeNotSatisfiable),
        ),
        (
            RangeSpec::FromTo {
                start: 5,
                end_inclusive: 4,
            },
            100,
            Err(ErrorCode::InvalidRequest),
        ),
        (RangeSpec::From { start: 99 }, 100, Ok(99..100)),
        (
            RangeSpec::From { start: 100 },
            100,
            Err(ErrorCode::RangeNotSatisfiable),
        ),
        (RangeSpec::Suffix { len: 10 }, 100, Ok(90..100)),
        (RangeSpec::Suffix { len: 1000 }, 100, Ok(0..100)),
        (
            RangeSpec::Suffix { len: 0 },
            100,
            Err(ErrorCode::RangeNotSatisfiable),
        ),
        (
            RangeSpec::Suffix { len: 5 },
            0,
            Err(ErrorCode::RangeNotSatisfiable),
        ),
        (
            RangeSpec::From { start: 0 },
            0,
            Err(ErrorCode::RangeNotSatisfiable),
        ),
        (
            RangeSpec::FromTo {
                start: 0,
                end_inclusive: u64::MAX,
            },
            100,
            Ok(0..100),
        ),
    ];
    for (spec, size, expected) in cases {
        let got = spec.resolve(size).map_err(|e| e.code());
        assert_eq!(got, expected, "{spec:?} of {size}");
    }
}

#[test]
fn read_plans_map_ranges_to_segments() {
    let header = rustdrive_crypto::Header::generate(rustdrive_crypto::CipherKind::Aes256Gcm, 1)
        .unwrap()
        .with_segment_size(16)
        .unwrap();
    let layout = Layout::of(&header);
    let h = layout.header_len();
    // Cross-segment: bytes 10..40 of 40 touch segments 0, 1 and 2 (the final, 8 bytes).
    let span = read_plan(&layout, 10..40, 40).unwrap();
    assert_eq!(span.segments, 0..3);
    assert_eq!(span.ciphertext, h..layout.ciphertext_len(40));
    assert_eq!((span.skip, span.len), (10, 30));
    // Suffix of the last 8 bytes: only the final segment.
    let span = read_plan(&layout, Layout::suffix(8, 40), 40).unwrap();
    assert_eq!(span.segments, 2..3);
    // A segment-aligned 32-byte file: the final segment is empty and not needed for 16..32.
    let span = read_plan(&layout, 16..32, 32).unwrap();
    assert_eq!(span.segments, 1..2);
    // Empty content still reads its (empty) final segment.
    let span = read_plan(&layout, 0..0, 0).unwrap();
    assert_eq!((span.segments, span.len), (0..1, 0));
    assert_eq!(span.ciphertext, h..h + 16);
    // Past the end: 416.
    let err = read_plan(&layout, 40..41, 40).unwrap_err();
    assert_eq!(err.code(), ErrorCode::RangeNotSatisfiable);
}

#[tokio::test]
async fn ranges_decrypt_only_what_they_cover() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let data = pattern(100);
    let (blob, dek) = stage(&world.blobs, &write, small_header(&write), &data).await;
    let store = &*world.blobs;

    for range in [
        0..100,
        0..1,
        15..17,
        16..32,
        10..90,
        99..100,
        96..100,
        31..33,
    ] {
        let got = read_all(store, &blob, &dek, range.clone()).await.unwrap();
        assert_eq!(
            got,
            data[usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap()],
            "{range:?}"
        );
    }
    let suffix = RangeSpec::Suffix { len: 7 }.resolve(blob.size).unwrap();
    assert_eq!(
        read_all(store, &blob, &dek, suffix).await.unwrap(),
        data[93..]
    );
    let err = read_range(store, &blob, &dek, 100..101)
        .await
        .err()
        .unwrap();
    assert_eq!(err.code(), ErrorCode::RangeNotSatisfiable);
}

#[tokio::test]
async fn empty_content_round_trips() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let (blob, dek) = stage(&world.blobs, &write, write.header().unwrap(), b"").await;
    assert_eq!(blob.size, 0);
    assert_eq!(
        read_all(&*world.blobs, &blob, &dek, 0..0).await.unwrap(),
        Vec::<u8>::new()
    );
    let wrong = WriteKeys::random_dek().unwrap();
    let err = read_all(&*world.blobs, &blob, &wrong, 0..0)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
}

// --- integrity ------------------------------------------------------------------------------

async fn replace_object(store: &FakeBlobStore, key: &str, bytes: Vec<u8>) {
    let len = bytes.len() as u64;
    store.put(key, body(vec![bytes]), len).await.unwrap();
}

#[tokio::test]
async fn a_corrupted_segment_aborts_the_stream_after_the_good_ones() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let data = pattern(100);
    let (blob, dek) = stage(&world.blobs, &write, small_header(&write), &data).await;
    let mut raw = world.blobs.object(&blob.object_key).unwrap().to_vec();
    let header_len = raw.len() - (100 + 7 * 16);
    raw[header_len + 32 + 2 * 16 + 3] ^= 1; // a byte of segment 2
    replace_object(&world.blobs, &blob.object_key, raw).await;

    let mut stream = read_range(&*world.blobs, &blob, &dek, 0..100)
        .await
        .unwrap();
    let mut good = Vec::new();
    let err = loop {
        match stream.next().await.unwrap() {
            Ok(chunk) => good.extend_from_slice(&chunk),
            Err(err) => break err,
        }
    };
    assert_eq!(err.code(), ErrorCode::Integrity);
    assert_eq!(good, data[..32], "only verified segments were released");
    assert!(stream.next().await.is_none(), "nothing follows the error");

    // A range that avoids the corrupted segment still reads.
    let ok = read_all(&*world.blobs, &blob, &dek, 50..60).await.unwrap();
    assert_eq!(ok, data[50..60]);
}

#[tokio::test]
async fn truncation_header_mismatch_and_wrong_keys_are_integrity_errors() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let data = pattern(100);
    let (blob, dek) = stage(&world.blobs, &write, small_header(&write), &data).await;
    let store = &*world.blobs;

    let wrong = WriteKeys::random_dek().unwrap();
    let err = read_all(store, &blob, &wrong, 0..10).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);

    let other_size = Blob {
        segment_size: 32,
        ..blob.clone()
    };
    let err = read_all(store, &other_size, &dek, 0..10).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);

    let raw = world.blobs.object(&blob.object_key).unwrap().to_vec();
    replace_object(store, &blob.object_key, raw[..raw.len() - 5].to_vec()).await;
    let err = read_all(store, &blob, &dek, 90..100).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
}

// --- keys, cache, rotation, shredding -------------------------------------------------------

#[tokio::test]
async fn keys_are_cached_and_rotation_is_seen_immediately() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let kms = Arc::new(CountingKms::default());
    let keys = ContentKeys::new(kms.clone());

    let v1 = write_keys(&world, &keys, tenant).await;
    assert_eq!(kms.unwraps(), 4, "three secrets and one KEK");
    let _ = write_keys(&world, &keys, tenant).await;
    assert_eq!(kms.unwraps(), 4, "served from the cache");
    let (blob, dek) = stage(&world.blobs, &v1, small_header(&v1), b"before rotation").await;

    // Rotate (as another node would): v2 becomes active, v1 retires.
    let mut tx = world.uow.begin().await.unwrap();
    let v2_row = kek_row(tenant, 2, wrapped(0xEE).await, &world);
    tx.tenants()
        .set_kek_state(tenant, KekVersion(1), KekState::Retired)
        .await
        .unwrap();
    tx.tenants().insert_kek(&v2_row).await.unwrap();
    tx.commit().await.unwrap();

    let v2 = write_keys(&world, &keys, tenant).await;
    assert_eq!(
        v2.kek_version(),
        KekVersion(2),
        "the active KEK is never cached"
    );
    assert_eq!(kms.unwraps(), 5, "only the new KEK was unwrapped");

    // Old blobs still read; a re-wrap moves them to v2 without touching content.
    let mut tx = world.uow.begin().await.unwrap();
    let unwrapped = keys.dek_for_blob(tx.tenants(), &blob).await.unwrap();
    assert_eq!(unwrapped.expose_secret(), dek.expose_secret());
    let rewrapped = keys
        .rewrap_dek(
            tx.tenants(),
            tenant,
            blob.wrapped_dek.as_deref().unwrap(),
            KekVersion(1),
            KekVersion(2),
        )
        .await
        .unwrap();
    let moved = Blob {
        wrapped_dek: Some(rewrapped.clone()),
        kek_version: KekVersion(2),
        ..blob.clone()
    };
    let again = keys.dek_for_blob(tx.tenants(), &moved).await.unwrap();
    assert_eq!(again.expose_secret(), dek.expose_secret());
    // The wrap is bound to its KEK version: v2 bytes do not open as v1.
    let err = keys
        .unwrap_dek(tx.tenants(), tenant, KekVersion(1), &rewrapped)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
    drop(tx);

    keys.invalidate(tenant);
    let _ = write_keys(&world, &keys, tenant).await;
    assert_eq!(
        kms.unwraps(),
        5 + 4,
        "invalidation drops every key of the tenant"
    );
}

#[tokio::test]
async fn shredded_keys_and_blobs_are_content_destroyed_even_when_cached() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let keys = &world.services.keys;
    let write = write_keys(&world, keys, tenant).await;
    let (blob, _) = stage(&world.blobs, &write, small_header(&write), b"secret").await;

    let destroyed = Blob {
        wrapped_dek: None,
        state: rustdrive_domain::BlobState::Destroyed,
        ..blob.clone()
    };
    let mut tx = world.uow.begin().await.unwrap();
    let err = keys
        .dek_for_blob(tx.tenants(), &destroyed)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
    keys.dek_for_blob(tx.tenants(), &blob).await.unwrap(); // KEK v1 is now cached
    tx.tenants()
        .set_kek_state(tenant, KekVersion(1), KekState::Destroyed)
        .await
        .unwrap();
    let err = keys.dek_for_blob(tx.tenants(), &blob).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn a_zero_ttl_disables_the_cache_and_a_wrong_kms_key_fails() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let kms = Arc::new(CountingKms::default());
    let keys = ContentKeys::new(kms.clone()).with_ttl(Duration::ZERO);
    let _ = write_keys(&world, &keys, tenant).await;
    let _ = write_keys(&world, &keys, tenant).await;
    assert_eq!(kms.unwraps(), 8);

    let mut row = kek_row(tenant, 9, wrapped(1).await, &world);
    row.kms_key_id = "another-master".into();
    let err = keys.kek(&row).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
}

#[tokio::test]
async fn unknown_tenants_and_missing_keks_fail() {
    let world = FakeWorld::new();
    let keys = &world.services.keys;
    let mut tx = world.uow.begin().await.unwrap();
    let err = keys
        .for_writing(tx.tenants(), world.other_tenant())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    drop(tx);
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let mut tx = world.uow.begin().await.unwrap();
    let err = keys
        .unwrap_dek(tx.tenants(), tenant, KekVersion(7), &[1, 1])
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal);
}

// --- staging writer -------------------------------------------------------------------------

#[tokio::test]
async fn a_checkpointed_upload_resumes_on_another_writer() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let store = &world.blobs;
    let dek = WriteKeys::random_dek().unwrap();
    let key = write.staging_key("upload-1");
    let data = pattern(300);

    let mut first = StagingWriter::start(store.clone(), key.clone(), &dek, small_header(&write))
        .await
        .unwrap()
        .with_min_part_size(64);
    first.write(&data[..128]).await.unwrap();
    let saved = first.checkpoint().await.unwrap();
    assert_eq!(saved.plaintext_len, 128);

    let wrong = WriteKeys::random_dek().unwrap();
    let err = StagingWriter::resume(store.clone(), key.clone(), saved.clone(), &wrong).unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
    let skewed = StagingCheckpoint {
        plaintext_len: 64,
        ..saved.clone()
    };
    let err = StagingWriter::resume(store.clone(), key.clone(), skewed, &dek).unwrap_err();
    assert_eq!(err.code(), ErrorCode::OffsetMismatch);

    let mut second = StagingWriter::resume(store.clone(), key.clone(), saved, &dek)
        .unwrap()
        .with_min_part_size(64);
    second.write(&data[128..]).await.unwrap();
    assert_eq!(second.plaintext_len(), 300);
    let staged = second.finish().await.unwrap();
    assert_eq!(staged.hash, ContentHash::of(&data));
    let raw = world.blobs.object(&key).unwrap();
    assert_eq!(staged.ciphertext_len, raw.len() as u64);
    assert_eq!(rustdrive_crypto::decrypt(&dek, &raw).unwrap(), data);
}

#[tokio::test]
async fn checkpoints_need_a_segment_boundary_and_a_full_part() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let dek = WriteKeys::random_dek().unwrap();
    let start = || async {
        StagingWriter::start(
            world.blobs.clone(),
            write.staging_key("u"),
            &dek,
            small_header(&write),
        )
        .await
        .unwrap()
        .with_min_part_size(256)
    };
    let mut unaligned = start().await;
    unaligned.write(&pattern(70)).await.unwrap();
    assert_eq!(
        unaligned.checkpoint().await.unwrap_err().code(),
        ErrorCode::InvalidRequest
    );

    let mut short = start().await;
    short.write(&pattern(64)).await.unwrap();
    assert_eq!(
        short.checkpoint().await.unwrap_err().code(),
        ErrorCode::InvalidRequest
    );
}

#[tokio::test]
async fn oversized_bodies_are_rejected_and_their_parts_released() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let dek = WriteKeys::random_dek().unwrap();
    let err = encrypt_to_staging(
        world.blobs.clone(),
        write.staging_key("big"),
        &dek,
        write.header().unwrap(),
        body(vec![pattern(10), pattern(10)]),
        15,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    assert_eq!(world.blobs.keys(), Vec::<String>::new());
    // The multipart upload was aborted: completing it now fails.
    let leftover = world
        .blobs
        .complete_multipart(
            &write.staging_key("big"),
            &crate::ports::blob_store::UploadId("upload-1".into()),
            vec![],
        )
        .await;
    assert!(leftover.is_err());
}

/// A store that keeps no bytes, only what a memory bound needs: part sizes. It can fail
/// completion, and counts aborted multipart uploads.
#[derive(Debug, Default)]
struct PartSizes {
    sizes: std::sync::Mutex<Vec<u64>>,
    fail_complete: std::sync::atomic::AtomicBool,
    aborted: AtomicUsize,
}

impl PartSizes {
    fn aborted(&self) -> usize {
        self.aborted.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl BlobStore for PartSizes {
    async fn put(&self, _: &str, _: ByteStream, _: u64) -> Result<(), crate::BlobError> {
        unimplemented!()
    }
    async fn get(&self, _: &str) -> Result<ByteStream, crate::BlobError> {
        unimplemented!()
    }
    async fn get_range(
        &self,
        _: &str,
        _: crate::ByteRange,
    ) -> Result<ByteStream, crate::BlobError> {
        unimplemented!()
    }
    async fn head(&self, _: &str) -> Result<crate::ObjectInfo, crate::BlobError> {
        unimplemented!()
    }
    async fn delete(&self, _: &str) -> Result<(), crate::BlobError> {
        Ok(())
    }
    async fn list_prefix(
        &self,
        _: &str,
        _: Option<String>,
        _: u16,
    ) -> Result<crate::ListPage, crate::BlobError> {
        unimplemented!()
    }
    async fn copy(&self, _: &str, _: &str) -> Result<(), crate::BlobError> {
        unimplemented!()
    }
    async fn create_multipart(&self, _: &str) -> Result<crate::UploadId, crate::BlobError> {
        Ok(crate::UploadId("m".into()))
    }
    async fn upload_part(
        &self,
        _: &str,
        _: &crate::UploadId,
        number: u16,
        _: ByteStream,
        len: u64,
    ) -> Result<crate::CompletedPart, crate::BlobError> {
        self.sizes.lock().unwrap().push(len);
        Ok(crate::CompletedPart {
            number,
            etag: String::new(),
        })
    }
    async fn complete_multipart(
        &self,
        _: &str,
        _: &crate::UploadId,
        _: Vec<crate::CompletedPart>,
    ) -> Result<(), crate::BlobError> {
        if self.fail_complete.load(Ordering::SeqCst) {
            return Err(crate::BlobError::Transport("complete failed".into()));
        }
        Ok(())
    }
    async fn abort_multipart(&self, _: &str, _: &crate::UploadId) -> Result<(), crate::BlobError> {
        self.aborted.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn a_large_stream_is_staged_in_bounded_memory_with_valid_parts() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let store = Arc::new(PartSizes::default());
    let dek = WriteKeys::random_dek().unwrap();
    // 40 MiB arriving as one huge chunk: the writer must still slice it.
    let total = 40 << 20;
    let mut writer = StagingWriter::start(
        store.clone(),
        write.staging_key("big"),
        &dek,
        write.header().unwrap(),
    )
    .await
    .unwrap();
    writer.write(&vec![7u8; total]).await.unwrap();
    let peak = writer.peak_buffered();
    let staged = writer.finish().await.unwrap();

    let segment = (1 << 20) + 16;
    assert!(peak <= 2 * MIN_PART_SIZE + segment, "peak {peak}");
    let sizes = store.sizes.lock().unwrap().clone();
    let (last, full) = sizes.split_last().unwrap();
    assert!(full.iter().all(|&s| s >= MIN_PART_SIZE as u64), "{sizes:?}");
    assert!(*last > 0);
    assert_eq!(sizes.iter().sum::<u64>(), staged.ciphertext_len);
    assert_eq!(staged.plaintext_len, total as u64);
}

/// Lets spawned background tasks (the drop guard's abort) run.
async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

/// Regression: a failed completion left the multipart upload's parts in the bucket for good.
#[tokio::test]
async fn a_failed_finish_aborts_the_multipart_upload() {
    let store = Arc::new(PartSizes::default());
    store.fail_complete.store(true, Ordering::SeqCst);
    let dek = WriteKeys::random_dek().unwrap();
    let header = Header::generate(rustdrive_crypto::CipherKind::Aes256Gcm, 1).unwrap();
    let err = encrypt_to_staging(
        store.clone(),
        "staging/s/x".into(),
        &dek,
        header,
        body(vec![pattern(100)]),
        u64::MAX,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(store.aborted(), 1);
    settle().await;
    assert_eq!(store.aborted(), 1, "aborted once, not again on drop");
}

/// Regression: a cancelled request (the future dropped mid-stream) left its parts behind.
#[tokio::test]
async fn dropping_a_started_writer_aborts_its_multipart_upload() {
    let store = Arc::new(PartSizes::default());
    let dek = WriteKeys::random_dek().unwrap();
    let header = Header::generate(rustdrive_crypto::CipherKind::Aes256Gcm, 1).unwrap();
    let pending = futures::stream::pending::<Result<Bytes, crate::BlobError>>();
    let upload = encrypt_to_staging(
        store.clone(),
        "staging/s/x".into(),
        &dek,
        header,
        Box::pin(futures::stream::iter([Ok(Bytes::from(pattern(10)))]).chain(pending)),
        u64::MAX,
    );
    let cancelled = tokio::time::timeout(Duration::from_millis(20), upload).await;
    assert!(cancelled.is_err(), "the body never ends");
    settle().await;
    assert_eq!(store.aborted(), 1);
}

#[tokio::test]
async fn checkpointed_and_resumed_writers_keep_their_parts_when_dropped() {
    let store = Arc::new(PartSizes::default());
    let dek = WriteKeys::random_dek().unwrap();
    let header = Header::generate(rustdrive_crypto::CipherKind::Aes256Gcm, 1)
        .unwrap()
        .with_segment_size(16)
        .unwrap();
    let mut first = StagingWriter::start(store.clone(), "staging/s/u".into(), &dek, header)
        .await
        .unwrap()
        .with_min_part_size(64);
    first.write(&pattern(128)).await.unwrap();
    let saved = first.checkpoint().await.unwrap();
    let second = StagingWriter::resume(store.clone(), "staging/s/u".into(), saved, &dek).unwrap();
    drop(second);
    settle().await;
    assert_eq!(store.aborted(), 0, "the resumable upload still owns them");
}

#[tokio::test]
async fn objects_above_the_single_copy_limit_are_promoted_in_parts() {
    let world = FakeWorld::new();
    let tenant = provision(&world, 1, Cipher::XChaCha20Poly1305).await;
    let write = write_keys(&world, &world.services.keys, tenant).await;
    let dek = WriteKeys::random_dek().unwrap();
    let data = pattern(1000);
    let staged = encrypt_to_staging(
        world.blobs.clone(),
        write.staging_key("large"),
        &dek,
        small_header(&write),
        body(vec![data.clone()]),
        u64::MAX,
    )
    .await
    .unwrap();
    let staged_bytes = world.blobs.object(&staged.key).unwrap();

    // At the limit: one copy. Above it: ranged parts of at least 300 bytes.
    let limit = staged.ciphertext_len;
    let store: &dyn BlobStore = &*world.blobs;
    super::staging::promote_with(store, &staged, "t/s1/at", limit, 300)
        .await
        .unwrap();
    assert_eq!(world.blobs.object("t/s1/at").unwrap(), staged_bytes);
    world
        .blobs
        .put(&staged.key, body(vec![staged_bytes.to_vec()]), limit)
        .await
        .unwrap();
    super::staging::promote_with(store, &staged, "t/s1/above", limit - 1, 300)
        .await
        .unwrap();

    assert_eq!(
        world.blobs.calls().copies,
        1,
        "no single copy above the limit"
    );
    let promoted = world.blobs.object("t/s1/above").unwrap();
    assert_eq!(promoted, staged_bytes);
    assert_eq!(rustdrive_crypto::decrypt(&dek, &promoted).unwrap(), data);
    assert_eq!(world.blobs.object(&staged.key), None, "staging removed");
}
