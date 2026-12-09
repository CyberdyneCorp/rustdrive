//! Blob GC against a real S3 backend (phase 7, streams.md S9): the sweep deletes a collected
//! blob's object, and reconciliation walks the tenant's prefixes page by page in the backend's
//! listing order, deletes old orphans, reports a missing object and keeps everything named.
//! The rows are the in-memory fakes; `postgres/tests/blob_gc.rs` covers them on PostgreSQL.
//!
//! Needs `RUSTDRIVE_CONFORMANCE_ENDPOINT` (RustFS in CI); skipped otherwise, unless
//! `RUSTDRIVE_REQUIRE_CONFORMANCE` is set.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

#[allow(dead_code, reason = "this suite uses only the settings")]
mod common;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::content::gc::{
    BlobGc, BlobReconcile, GcDeps, GcMode, GcSettings, NoHolds, ReconcileReport,
};
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::ports::Clock;
use rustdrive_application::{BlobStore, ByteStream, UnitOfWork};
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion};
use rustdrive_rustfs::S3BlobStore;

const DAY: Duration = Duration::from_hours(24);

/// A fake world whose tenant has a short id of its own, so runs sharing a bucket never list
/// each other's objects.
async fn world() -> (FakeWorld, String) {
    let world = FakeWorld::new();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let short = format!("gc{unique:x}p{}", std::process::id());
    let state = world.uow.shared_state();
    let mut state = state.lock().await;
    let tenant = state.tenants.tenants.get_mut(&world.tenant()).unwrap();
    tenant.short_id.clone_from(&short);
    drop(state);
    (world, short)
}

fn blob_id(n: u32) -> BlobId {
    format!("00000000-0000-7000-8000-{n:012x}").parse().unwrap()
}

/// A blob row with `refcount` references.
async fn seed(world: &FakeWorld, n: u32, key: &str, refcount: u64) -> Blob {
    let blob = Blob {
        id: blob_id(n),
        tenant: world.tenant(),
        locator: None,
        object_key: key.to_owned(),
        size: 100,
        refcount: 0,
        wrapped_dek: Some(vec![7; 40]),
        kek_version: KekVersion::FIRST,
        cipher: Cipher::default(),
        segment_size: 65_536,
        confidential: true,
        state: BlobState::Active,
        created_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.blobs().insert_or_get(&blob).await.unwrap();
    if refcount > 0 {
        let delta = i64::try_from(refcount).unwrap();
        tx.blobs()
            .add_refs(blob.tenant, blob.id, delta)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    blob
}

async fn put(store: &S3BlobStore, key: &str) {
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"x"))]));
    store.put(key, body, 1).await.unwrap();
}

fn deps(world: &FakeWorld, store: &Arc<S3BlobStore>, mode: GcMode) -> GcDeps {
    GcDeps {
        uow: world.uow.clone(),
        store: store.clone(),
        clock: world.clock.clone(),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode,
            // Small pages, so the walk crosses page boundaries of the real listing.
            batch: std::num::NonZeroU16::new(2).unwrap(),
            ..GcSettings::default()
        },
    }
}

async fn reconcile(world: &FakeWorld, store: &Arc<S3BlobStore>) -> ReconcileReport {
    let pass = BlobReconcile::new(deps(world, store, GcMode::Enforce));
    pass.run_once().await.unwrap()
}

async fn exists(store: &S3BlobStore, key: &str) -> bool {
    store.head(key).await.is_ok()
}

#[tokio::test]
async fn gc_and_reconciliation_against_the_backend() {
    let Some(settings) = rustdrive_blob_conformance::require_store(common::settings_from_env())
    else {
        return;
    };
    let store = Arc::new(S3BlobStore::new(&settings).unwrap());
    store.ensure_bucket().await.unwrap();
    let (world, short) = world().await;
    let live: Vec<String> = (1..=5).map(|n| format!("t/{short}/live{n}")).collect();
    for (n, key) in (1..).zip(&live) {
        seed(&world, n, key, 1).await;
        put(&store, key).await;
    }
    let missing = seed(&world, 9, &format!("t/{short}/live3a"), 1).await;
    let collected = seed(&world, 10, &format!("t/{short}/old"), 1).await;
    put(&store, &collected.object_key).await;
    let orphans = [
        format!("t/{short}/stray"),
        format!("staging/{short}/abandoned"),
    ];
    for key in &orphans {
        put(&store, key).await;
    }

    let mut tx = world.uow.begin().await.unwrap();
    tx.blobs()
        .add_refs(world.tenant(), collected.id, -1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world.clock.advance(8 * DAY);
    let report = BlobGc::new(deps(&world, &store, GcMode::Enforce))
        .run_once()
        .await
        .unwrap();
    assert_eq!(report.deleted_objects, 1);
    assert!(!exists(&store, &collected.object_key).await);

    let first = reconcile(&world, &store).await;
    assert_eq!((first.orphans_seen, first.orphans_deleted), (2, 0));
    let reported: Vec<BlobId> = first.missing.iter().map(|m| m.blob).collect();
    assert_eq!(reported, vec![missing.id], "found across page boundaries");

    world.clock.advance(8 * DAY);
    let late = reconcile(&world, &store).await;

    assert_eq!(late.orphans_deleted, 2);
    for key in &orphans {
        assert!(!exists(&store, key).await, "{key}");
    }
    for key in &live {
        assert!(exists(&store, key).await, "{key}");
        store.delete(key).await.unwrap();
    }
}
