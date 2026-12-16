//! Blob GC over the fakes: marking, the claim and delete steps, holds, dry run, every order of
//! a sweep and an upload of the same content, the object-key recopy in each new-blob path, and
//! reconciliation. The Postgres behaviour (trigger, locks, two connections) is covered by
//! `postgres/tests/blob_gc.rs`.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekVersion, Node, TenantId, Upload, UploadLimits,
};
use uuid::Uuid;

use super::*;
use crate::context::RequestContext;
use crate::error::ErrorCode;
use crate::fakes::{FakeBlobStore, FakeWorld};
use crate::jobs::SingletonTask;
use crate::ports::blob_store::{
    BlobError, ByteRange, ByteStream, CompletedPart, ListPage, ObjectInfo, UploadId,
};
use crate::ports::{BlobStore, Clock};
use crate::retention::testing::stopped_switch;
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::file_requests::{NewFileRequest, RequestUploadCmd, create_request};
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use crate::usecases::upload::{Chunk, CreateUpload, append_chunk, create_upload, target_from};
use crate::usecases::versions::{VersionRef, delete_version};

const DAY: Duration = Duration::from_hours(24);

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

fn deps(world: &FakeWorld, mode: GcMode) -> GcDeps {
    deps_with(world, mode, Arc::new(NoHolds))
}

fn deps_with(world: &FakeWorld, mode: GcMode, holds: Arc<dyn BlobHolds>) -> GcDeps {
    GcDeps {
        uow: world.uow.clone(),
        store: world.services.blobs.clone(),
        clock: world.clock.clone(),
        holds,
        settings: GcSettings {
            mode,
            ..GcSettings::default()
        },
    }
}

fn blob_id(n: u128) -> BlobId {
    BlobId::from_uuid(Uuid::from_u128(n))
}

/// A blob row of the seeded tenant with `refcount` references and, unless `stored` is false,
/// its object.
async fn seed(world: &FakeWorld, n: u128, key: &str, refcount: u64, stored: bool) -> Blob {
    let blob = new_blob(world, n, key, refcount);
    world
        .uow
        .shared_state()
        .lock()
        .await
        .blobs
        .blobs
        .insert(blob.id, blob.clone());
    if stored {
        put(&world.blobs, key).await;
    }
    blob
}

/// An active blob row of the seeded tenant, not stored anywhere yet.
fn new_blob(world: &FakeWorld, n: u128, key: &str, refcount: u64) -> Blob {
    Blob {
        id: blob_id(n),
        tenant: world.tenant(),
        locator: None,
        object_key: key.to_owned(),
        size: 100 + u64::try_from(n).unwrap(),
        refcount,
        wrapped_dek: Some(vec![7; 40]),
        kek_version: KekVersion::FIRST,
        cipher: Cipher::default(),
        segment_size: 65_536,
        confidential: true,
        state: BlobState::Active,
        created_at: world.clock.now(),
    }
}

async fn put(store: &FakeBlobStore, key: &str) {
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"cipher"))]));
    store.put(key, body, 6).await.unwrap();
}

/// Drops the blob's count by `by` in a committed transaction, as a version delete would.
async fn release(world: &FakeWorld, id: BlobId, by: i64) {
    let mut tx = world.uow.begin().await.unwrap();
    tx.blobs().add_refs(world.tenant(), id, -by).await.unwrap();
    tx.commit().await.unwrap();
}

async fn row(world: &FakeWorld, id: BlobId) -> Option<Blob> {
    world.uow.state().await.blobs.blobs.get(&id).cloned()
}

/// `gc_candidate_at` and `gc_revived_at`, as the fake keeps them.
#[derive(Debug, Default)]
struct Marks {
    candidate_at: Option<Timestamp>,
    revived_at: Option<Timestamp>,
}

async fn marks(world: &FakeWorld, id: BlobId) -> Marks {
    let state = world.uow.state().await;
    state
        .blobs
        .gc
        .get(&id)
        .map_or_else(Marks::default, |m| Marks {
            candidate_at: m.candidate_at,
            revived_at: m.revived_at,
        })
}

/// Every committed version's blob row exists and its object is in the store.
async fn every_version_has_its_object(world: &FakeWorld) {
    let state = world.uow.state().await;
    for version in state.versions.versions.values() {
        let blob = &state.blobs.blobs[&version.blob];
        assert!(
            world.blobs.object(&blob.object_key).is_some(),
            "version {} points at a missing object",
            version.id
        );
    }
}

// --- marking ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_drop_to_zero_marks_and_a_new_reference_revives() {
    let env = env().await;
    let blob = seed(&env.world, 1, "t/a/1", 2, true).await;
    release(&env.world, blob.id, 1).await;
    assert_eq!(marks(&env.world, blob.id).await.candidate_at, None);

    let at = env.world.clock.now();
    release(&env.world, blob.id, 1).await;
    assert_eq!(marks(&env.world, blob.id).await.candidate_at, Some(at));

    env.world.clock.advance(DAY);
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.blobs()
        .add_refs(env.world.tenant(), blob.id, 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let revived = marks(&env.world, blob.id).await;
    assert_eq!(revived.candidate_at, None);
    assert_eq!(revived.revived_at, Some(env.world.clock.now()));
}

#[tokio::test]
async fn a_blob_being_collected_gains_no_reference() {
    let env = env().await;
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(8 * DAY);
    mark::claim(&deps(&env.world, GcMode::Enforce), env.world.clock.now())
        .await
        .unwrap();

    let mut tx = env.world.uow.begin().await.unwrap();
    let err = tx
        .blobs()
        .add_refs(env.world.tenant(), blob.id, 1)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

// --- the sweep --------------------------------------------------------------------------------

#[tokio::test]
async fn an_unreferenced_blob_is_kept_within_the_grace_period_and_deleted_after_it() {
    let env = env().await;
    let gc = BlobGc::new(deps(&env.world, GcMode::Enforce));
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    let live = seed(&env.world, 2, "t/a/2", 1, true).await;
    release(&env.world, blob.id, 1).await;

    env.world.clock.advance(6 * DAY);
    assert_eq!(gc.run_once().await.unwrap(), GcReport::default());
    assert!(env.world.blobs.object("t/a/1").is_some());

    env.world.clock.advance(2 * DAY);
    let report = gc.run_once().await.unwrap();
    assert_eq!(
        (report.candidates, report.claimed, report.collected),
        (1, 1, 1)
    );
    assert_eq!(
        (report.deleted_objects, report.reclaimed_bytes),
        (1, blob.size)
    );
    assert!(env.world.blobs.object("t/a/1").is_none());
    assert_eq!(row(&env.world, blob.id).await, None);
    assert!(env.world.blobs.object("t/a/2").is_some());
    assert!(row(&env.world, live.id).await.is_some());
}

#[tokio::test]
async fn a_destroyed_unreferenced_blob_is_collected() {
    let env = env().await;
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.blobs()
        .destroy(env.world.tenant(), blob.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(8 * DAY);

    let report = BlobGc::new(deps(&env.world, GcMode::Enforce))
        .run_once()
        .await
        .unwrap();

    assert_eq!(report.deleted_objects, 1);
    assert!(env.world.blobs.object("t/a/1").is_none());
    assert_eq!(row(&env.world, blob.id).await, None);
}

#[tokio::test]
async fn an_object_an_active_blob_shares_is_kept_while_the_row_goes() {
    let env = env().await;
    let old = seed(&env.world, 1, "t/a/same", 1, true).await;
    release(&env.world, old.id, 1).await;
    env.world.clock.advance(8 * DAY);
    let gc = deps(&env.world, GcMode::Enforce);
    mark::claim(&gc, env.world.clock.now()).await.unwrap();
    // A new blob of the same content took the convergent key after the claim.
    let new = seed(&env.world, 2, "t/a/same", 1, true).await;

    let (report, seen) = sweep::collect(&gc).await.unwrap();

    assert_eq!(seen, 1);
    assert_eq!((report.collected, report.shared_objects_kept), (1, 1));
    assert_eq!(report.deleted_objects, 0);
    assert!(env.world.blobs.object("t/a/same").is_some());
    assert_eq!(row(&env.world, old.id).await, None);
    assert!(row(&env.world, new.id).await.is_some());
}

#[derive(Debug)]
struct HoldAll;

#[async_trait]
impl BlobHolds for HoldAll {
    async fn held(
        &self,
        _tx: &mut dyn Tx,
        _tenant: TenantId,
        blob_ids: &[BlobId],
    ) -> Result<HashMap<BlobId, HoldSource>, AppError> {
        Ok(blob_ids
            .iter()
            .map(|id| (*id, HoldSource::SiteSnapshot))
            .collect())
    }
}

#[tokio::test]
async fn a_held_blob_is_not_claimed() {
    let env = env().await;
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(8 * DAY);

    let gc = BlobGc::new(deps_with(&env.world, GcMode::Enforce, Arc::new(HoldAll)));
    let report = gc.run_once().await.unwrap();

    assert_eq!((report.candidates, report.held, report.claimed), (1, 1, 0));
    assert_eq!(
        row(&env.world, blob.id).await.unwrap().state,
        BlobState::Active
    );
    assert!(env.world.blobs.object("t/a/1").is_some());
}

/// Holds the given blobs.
#[derive(Debug)]
struct HoldSome(HashSet<BlobId>);

#[async_trait]
impl BlobHolds for HoldSome {
    async fn held(
        &self,
        _tx: &mut dyn Tx,
        _tenant: TenantId,
        blob_ids: &[BlobId],
    ) -> Result<HashMap<BlobId, HoldSource>, AppError> {
        Ok(blob_ids
            .iter()
            .filter(|id| self.0.contains(id))
            .map(|id| (*id, HoldSource::IpfsPin))
            .collect())
    }
}

/// Seeds `n` unreferenced blobs `1..=n` marked at the same time, past the grace period.
async fn candidates(world: &FakeWorld, n: u128) -> Vec<Blob> {
    let mut blobs = Vec::new();
    for i in 1..=n {
        let blob = seed(world, i, &format!("t/a/{i}"), 1, true).await;
        release(world, blob.id, 1).await;
        blobs.push(blob);
    }
    world.clock.advance(8 * DAY);
    blobs
}

#[tokio::test]
async fn a_full_page_of_held_blobs_is_paged_past_and_the_blob_behind_it_collected() {
    let env = env().await;
    let blobs = candidates(&env.world, 3).await;
    let holds = HoldSome([blobs[0].id, blobs[1].id].into());
    let mut deps = deps_with(&env.world, GcMode::Enforce, Arc::new(holds));
    deps.settings.batch = NonZeroU16::new(2).unwrap();

    let report = tokio::time::timeout(Duration::from_secs(5), BlobGc::new(deps).run_once())
        .await
        .expect("the run ends")
        .unwrap();

    assert_eq!((report.candidates, report.held), (3, 2));
    assert_eq!((report.claimed, report.collected), (1, 1));
    assert_eq!(row(&env.world, blobs[2].id).await, None);
    assert!(env.world.blobs.object("t/a/3").is_none());
    for held in &blobs[..2] {
        assert_eq!(
            row(&env.world, held.id).await.unwrap().state,
            BlobState::Active
        );
    }
}

#[tokio::test]
async fn a_run_that_loses_its_lock_stops_after_the_page() {
    let env = env().await;
    let blobs = candidates(&env.world, 3).await;
    let mut deps = deps(&env.world, GcMode::Enforce);
    deps.settings.batch = NonZeroU16::new(2).unwrap();
    let mut lost = Lost;

    BlobGc::new(deps).tick(&mut lost).await.unwrap();

    assert_eq!(row(&env.world, blobs[0].id).await, None);
    assert_eq!(row(&env.world, blobs[1].id).await, None);
    assert!(row(&env.world, blobs[2].id).await.is_some());
}

/// A singleton guard whose lock is already lost.
#[derive(Debug)]
struct Lost;

#[async_trait]
impl crate::ports::singleton_lock::SingletonGuard for Lost {
    async fn still_held(&mut self) -> bool {
        false
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_dry_run_reports_every_page() {
    let env = env().await;
    let blobs = candidates(&env.world, 5).await;
    let mut deps = deps(&env.world, GcMode::DryRun);
    deps.settings.batch = NonZeroU16::new(2).unwrap();

    let report = BlobGc::new(deps).run_once().await.unwrap();

    let ids: Vec<BlobId> = report.would_collect.iter().map(|b| b.id).collect();
    assert_eq!(ids, blobs.iter().map(|b| b.id).collect::<Vec<_>>());
    assert_eq!(report.candidates, 5);
    assert_eq!(
        report.would_collect_bytes(),
        blobs.iter().map(|b| b.size).sum::<u64>()
    );
    assert!(
        env.world
            .uow
            .state()
            .await
            .blobs
            .blobs
            .values()
            .all(|b| b.state == BlobState::Active)
    );
}

#[tokio::test]
async fn a_dry_run_reports_blobs_and_bytes_and_deletes_nothing() {
    let env = env().await;
    let a = seed(&env.world, 1, "t/a/1", 1, true).await;
    let b = seed(&env.world, 2, "t/a/2", 1, true).await;
    release(&env.world, a.id, 1).await;
    release(&env.world, b.id, 1).await;
    env.world.clock.advance(8 * DAY);
    let before = env.world.uow.state().await.blobs.blobs;

    let report = BlobGc::new(deps(&env.world, GcMode::DryRun))
        .run_once()
        .await
        .unwrap();

    assert!(report.dry_run);
    let ids: Vec<BlobId> = report.would_collect.iter().map(|b| b.id).collect();
    assert_eq!(ids, vec![a.id, b.id]);
    assert_eq!(report.would_collect_bytes(), a.size + b.size);
    assert_eq!((report.claimed, report.deleted_objects), (0, 0));
    assert_eq!(env.world.uow.state().await.blobs.blobs, before);
    assert_eq!(env.world.blobs.keys(), vec!["t/a/1", "t/a/2"]);
}

/// Paused, a database clock a year ahead, and one that went back (retention R17, R18): enforce
/// mode runs dry, for unreferenced blobs and for orphan objects.
#[tokio::test]
async fn an_enforced_pass_runs_dry_while_automatic_deletion_is_stopped() {
    for case in 0..3 {
        let env = env().await;
        let world = &env.world;
        let blob = seed(world, 1, "t/t0/one", 1, true).await;
        release(world, blob.id, 1).await;
        put(&world.blobs, "t/t0/orphan").await;
        let deps = deps(world, GcMode::Enforce);
        let sighting = BlobReconcile::new(deps.clone()).run_once().await.unwrap();
        assert_eq!(sighting.orphans_seen, 1);
        world.clock.advance(8 * DAY);

        let switch = stopped_switch(world, case).await;
        let gc = BlobGc::new(deps.clone()).with_automatic(switch.clone());
        let report = gc.run_once().await.unwrap();
        assert!(report.dry_run, "case {case}");
        assert_eq!((report.would_collect.len(), report.collected), (1, 0));
        let reconcile = BlobReconcile::new(deps).with_automatic(switch);
        let report = reconcile.run_once().await.unwrap();
        assert!(report.dry_run);
        assert_eq!((report.would_delete.len(), report.orphans_deleted), (1, 0));
        assert!(row(world, blob.id).await.is_some());
        assert_eq!(world.blobs.keys().len(), 2, "both objects stay");
    }
}

#[tokio::test]
async fn off_does_nothing() {
    let env = env().await;
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(8 * DAY);

    let report = BlobGc::new(deps(&env.world, GcMode::Off))
        .run_once()
        .await
        .unwrap();

    assert_eq!(report, GcReport::default());
    assert_eq!(
        row(&env.world, blob.id).await.unwrap().state,
        BlobState::Active
    );
}

// --- a sweep and an upload of the same content ------------------------------------------------

/// The sweep's two transactions and the upload, in an order.
#[derive(Debug, Clone, Copy)]
enum Step {
    Claim,
    Collect,
    Upload,
}

/// Every order of the upload relative to the claim and the delete step.
const ORDERS: [[Step; 3]; 3] = [
    [Step::Claim, Step::Collect, Step::Upload],
    [Step::Claim, Step::Upload, Step::Collect],
    [Step::Upload, Step::Claim, Step::Collect],
];

/// A blob store with a concurrent writer. It deletes the first object copied to a blob key
/// right after the copy: a sweep whose delete step ran between the upload's copy and its
/// object-key lock. With `after_list`, it stores that blob's object and commits its row right
/// after the first listing: an upload that copied and committed between a reconciliation
/// listing and its row query. It refuses to delete the keys in `refused`.
#[derive(Debug, Default)]
struct RacingStore {
    inner: FakeBlobStore,
    fired: AtomicBool,
    refused: std::sync::Mutex<HashSet<String>>,
    after_list: std::sync::Mutex<Option<(Arc<tokio::sync::Mutex<crate::fakes::FakeState>>, Blob)>>,
}

impl RacingStore {
    /// Stores `blob`'s object and commits its row right after the first listing.
    async fn upload_after_list(&self) {
        let pending = self.after_list.lock().unwrap().take();
        let Some((state, blob)) = pending else {
            return;
        };
        put(&self.inner, &blob.object_key).await;
        state.lock().await.blobs.blobs.insert(blob.id, blob);
    }
}

#[async_trait]
impl BlobStore for RacingStore {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        self.inner.put(key, body, len).await
    }
    async fn get(&self, key: &str) -> Result<ByteStream, BlobError> {
        self.inner.get(key).await
    }
    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError> {
        self.inner.get_range(key, range).await
    }
    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError> {
        self.inner.head(key).await
    }
    async fn delete(&self, key: &str) -> Result<(), BlobError> {
        if self.refused.lock().unwrap().contains(key) {
            return Err(BlobError::Permission(format!("delete of {key} refused")));
        }
        self.inner.delete(key).await
    }
    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        let page = self.inner.list_prefix(prefix, next, limit).await?;
        self.upload_after_list().await;
        Ok(page)
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        self.inner.copy(from, to).await?;
        if to.starts_with("t/") && !self.fired.swap(true, Ordering::SeqCst) {
            self.inner.delete(to).await?;
        }
        Ok(())
    }
    async fn create_multipart(&self, key: &str) -> Result<UploadId, BlobError> {
        self.inner.create_multipart(key).await
    }
    async fn upload_part(
        &self,
        key: &str,
        upload: &UploadId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        self.inner.upload_part(key, upload, number, body, len).await
    }
    async fn complete_multipart(
        &self,
        key: &str,
        upload: &UploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        self.inner.complete_multipart(key, upload, parts).await
    }
    async fn abort_multipart(&self, key: &str, upload: &UploadId) -> Result<(), BlobError> {
        self.inner.abort_multipart(key, upload).await
    }
}

/// The objects of `world`, whichever store its services use.
fn objects(world: &FakeWorld, swept: Option<&RacingStore>) -> Vec<String> {
    swept.map_or_else(|| world.blobs.keys(), |s| s.inner.keys())
}

/// Uploads `data` as `a`, replaces it with other content and deletes the first version, so
/// its blob is an unreferenced candidate past the grace period.
async fn candidate(env: &Env, data: &[u8]) -> Blob {
    let first = upload_bytes(&env.world, &env.ctx, env.root.id, "a", data).await;
    let target = rustdrive_domain::UploadTarget::NewVersion {
        file: first.node.id,
    };
    upload_to(&env.world, &env.ctx, target, b"other content").await;
    let version = VersionRef {
        file: first.node.id,
        version: first.version.id,
    };
    delete_version(&env.world.services, &env.ctx, version)
        .await
        .unwrap();
    env.world.clock.advance(8 * DAY);
    row(&env.world, first.version.blob).await.unwrap()
}

/// One step of [`run_order`]: the claim, the delete step, or the upload of `data`.
async fn run_step(env: &Env, step: Step, data: &[u8]) {
    let gc = deps(&env.world, GcMode::Enforce);
    match step {
        Step::Claim => drop(mark::claim(&gc, env.world.clock.now()).await.unwrap()),
        Step::Collect => drop(sweep::collect(&gc).await.unwrap()),
        Step::Upload => drop(upload_bytes(&env.world, &env.ctx, env.root.id, "b", data).await),
    }
}

async fn run_order(order: [Step; 3], sweep_after_copy: bool) {
    let mut env = env().await;
    let data = b"the same content, uploaded during a sweep";
    let old = candidate(&env, data).await;
    let swept = Arc::new(RacingStore::default());
    if sweep_after_copy {
        for key in env.world.blobs.keys() {
            put(&swept.inner, &key).await;
        }
        env.world.services.blobs = swept.clone();
    }
    for step in order {
        run_step(&env, step, data).await;
    }
    let state = env.world.uow.state().await;
    let store = sweep_after_copy.then_some(&*swept);
    let keys = objects(&env.world, store);
    for version in state.versions.versions.values() {
        let blob = &state.blobs.blobs[&version.blob];
        assert!(
            keys.contains(&blob.object_key),
            "{order:?} (sweep after copy: {sweep_after_copy}): a version points at a missing object"
        );
    }
    let revived = matches!(order[0], Step::Upload);
    assert_eq!(
        state.blobs.blobs.contains_key(&old.id),
        revived,
        "{order:?}"
    );
}

#[tokio::test]
async fn in_every_order_a_concurrent_upload_never_commits_a_missing_object() {
    for order in ORDERS {
        run_order(order, false).await;
        run_order(order, true).await;
    }
}

#[tokio::test]
async fn a_dedup_hit_during_the_grace_period_revives_the_blob() {
    let env = env().await;
    let data = b"content uploaded again";
    let old = candidate(&env, data).await;

    let again = upload_bytes(&env.world, &env.ctx, env.root.id, "b", data).await;

    assert_eq!(again.version.blob, old.id);
    let revived = marks(&env.world, old.id).await;
    assert_eq!(revived.candidate_at, None);
    assert!(revived.revived_at.is_some());
    let report = BlobGc::new(deps(&env.world, GcMode::Enforce))
        .run_once()
        .await
        .unwrap();
    assert_eq!(report.candidates, 0);
    every_version_has_its_object(&env.world).await;
}

// --- the object-key recopy in each new-blob path ----------------------------------------------

/// `env` with the services writing through a [`RacingStore`] store.
fn swept(env: &mut Env) -> Arc<RacingStore> {
    let store = Arc::new(RacingStore::default());
    env.world.services.blobs = store.clone();
    store
}

fn blob_of_version(state: &crate::fakes::FakeState, node: rustdrive_domain::NodeId) -> Blob {
    let version = state.tree.nodes[&node].current_version.unwrap();
    state.blobs.blobs[&state.versions.versions[&version].blob].clone()
}

#[tokio::test]
async fn a_simple_upload_copies_again_when_a_sweep_deleted_its_object() {
    let mut env = env().await;
    let store = swept(&mut env);

    let up = upload_bytes(&env.world, &env.ctx, env.root.id, "a", b"simple").await;

    let state = env.world.uow.state().await;
    let blob = blob_of_version(&state, up.node.id);
    assert!(store.inner.object(&blob.object_key).is_some());
    assert_eq!(store.inner.calls().copies, 2);
    assert!(
        store
            .inner
            .keys()
            .iter()
            .all(|k| !k.starts_with("staging/"))
    );
}

#[tokio::test]
async fn a_resumable_upload_copies_again_when_a_sweep_deleted_its_object() {
    let mut env = env().await;
    let store = swept(&mut env);
    let data = vec![5u8; 1000];
    let s = &env.world.services;
    let target = target_from(Some(env.root.id), Some("big".into()), None).unwrap();
    let create = CreateUpload {
        target,
        length: data.len() as u64,
        mime_type: "application/octet-stream".into(),
    };
    let up = create_upload(s, &env.ctx, create).await.unwrap();
    let chunk = Chunk {
        upload: up.id,
        offset: 0,
        len: data.len() as u64,
        body: Box::pin(futures::stream::iter([Ok(Bytes::from(data))])),
    };

    let done = append_chunk(s, &env.ctx, chunk).await.unwrap();

    let state = env.world.uow.state().await;
    let blob = blob_of_version(&state, done.file.unwrap());
    assert!(blob.object_key.contains("/u"), "{}", blob.object_key);
    assert!(store.inner.object(&blob.object_key).is_some());
    assert!(store.fired.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_file_request_upload_copies_again_and_drops_its_staging_after_the_commit() {
    let mut env = env().await;
    let store = swept(&mut env);
    let s = &env.world.services;
    let request = NewFileRequest {
        folder: env.root.id,
        title: "Receipts".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: None,
    };
    let created = create_request(s, &env.ctx, request).await.unwrap();
    let secret = URL_SAFE_NO_PAD
        .decode(&created.token)
        .unwrap()
        .try_into()
        .unwrap();
    let cmd = RequestUploadCmd {
        secret,
        client_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        name: "r.txt".into(),
        uploader_name: Some("Ann".into()),
        declared_type: None,
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"receipt"))])),
        routed_to: None,
    };

    let receipt = crate::usecases::file_requests::upload_to_request(s, None, cmd)
        .await
        .unwrap();

    let state = env.world.uow.state().await;
    let blob = blob_of_version(&state, receipt.node);
    assert!(store.inner.object(&blob.object_key).is_some());
    assert!(store.fired.load(Ordering::SeqCst));
    assert!(
        store
            .inner
            .keys()
            .iter()
            .all(|k| !k.starts_with("staging/"))
    );
}

// --- reconciliation ---------------------------------------------------------------------------

fn short(world: &FakeWorld) -> String {
    let state = world.uow.shared_state();
    let state = state.try_lock().unwrap();
    state.tenants.tenants[&world.tenant()].short_id.clone()
}

#[tokio::test]
async fn an_orphan_staging_object_is_deleted_only_after_the_grace_period() {
    let env = env().await;
    let key = format!("staging/{}/abandoned", short(&env.world));
    put(&env.world.blobs, &key).await;
    let reconcile = BlobReconcile::new(deps(&env.world, GcMode::Enforce));

    let first = reconcile.run_once().await.unwrap();
    assert_eq!((first.orphans_seen, first.orphans_deleted), (1, 0));
    env.world.clock.advance(6 * DAY);
    reconcile.run_once().await.unwrap();
    assert!(env.world.blobs.object(&key).is_some());

    env.world.clock.advance(2 * DAY);
    let late = reconcile.run_once().await.unwrap();

    assert_eq!(late.orphans_deleted, 1);
    assert!(env.world.blobs.object(&key).is_none());
    assert!(env.world.uow.state().await.blobs.sightings.is_empty());
}

#[tokio::test]
async fn objects_an_upload_names_are_never_orphans() {
    let env = env().await;
    let s = &env.world.services;
    let target = target_from(Some(env.root.id), Some("big".into()), None).unwrap();
    let create = CreateUpload {
        target,
        length: 10,
        mime_type: "application/octet-stream".into(),
    };
    let up = create_upload(s, &env.ctx, create).await.unwrap();
    let upload: Upload = env.world.uow.state().await.uploads.uploads[&up.id].clone();
    let copy = crate::content::naming::upload_blob_key(&upload.staging_key).unwrap();
    put(&env.world.blobs, &upload.staging_key).await;
    put(&env.world.blobs, &copy).await;
    let reconcile = BlobReconcile::new(deps(&env.world, GcMode::Enforce));

    reconcile.run_once().await.unwrap();
    env.world.clock.advance(30 * DAY);
    let report = reconcile.run_once().await.unwrap();

    assert_eq!((report.orphans_seen, report.orphans_deleted), (0, 0));
    assert!(env.world.blobs.object(&upload.staging_key).is_some());
    assert!(env.world.blobs.object(&copy).is_some());
}

#[tokio::test]
async fn a_missing_object_is_reported_across_pages_and_its_row_kept() {
    let env = env().await;
    let short = short(&env.world);
    for n in 1..=5u128 {
        let key = format!("t/{short}/{n}");
        seed(&env.world, n, &key, 1, n != 3).await;
    }
    let mut gc = deps(&env.world, GcMode::Enforce);
    gc.settings.batch = NonZeroU16::new(2).unwrap();

    let report = BlobReconcile::new(gc).run_once().await.unwrap();

    assert_eq!(report.objects, 4);
    assert_eq!(report.orphans_seen, 0);
    assert_eq!(
        report.missing,
        vec![MissingObject {
            tenant: env.world.tenant(),
            blob: blob_id(3),
            object_key: format!("t/{short}/3"),
        }]
    );
    assert!(row(&env.world, blob_id(3)).await.is_some());
}

#[tokio::test]
async fn a_reconciliation_dry_run_deletes_nothing() {
    let env = env().await;
    let key = format!("t/{}/stray", short(&env.world));
    put(&env.world.blobs, &key).await;
    let reconcile = BlobReconcile::new(deps(&env.world, GcMode::DryRun));
    reconcile.run_once().await.unwrap();
    env.world.clock.advance(8 * DAY);

    let report = reconcile.run_once().await.unwrap();

    assert!(report.dry_run);
    assert_eq!(report.would_delete, vec![(env.world.tenant(), key.clone())]);
    assert_eq!(report.orphans_deleted, 0);
    assert!(env.world.blobs.object(&key).is_some());
}

#[tokio::test]
async fn an_orphan_named_again_starts_a_new_grace_period() {
    let env = env().await;
    let key = format!("t/{}/later", short(&env.world));
    put(&env.world.blobs, &key).await;
    let reconcile = BlobReconcile::new(deps(&env.world, GcMode::Enforce));
    reconcile.run_once().await.unwrap();
    // A blob row names the object for a while: the sighting is pruned.
    let blob = seed(&env.world, 9, &key, 1, false).await;
    env.world.clock.advance(4 * DAY);
    reconcile.run_once().await.unwrap();
    assert!(env.world.uow.state().await.blobs.sightings.is_empty());
    let state = env.world.uow.shared_state();
    state.lock().await.blobs.blobs.remove(&blob.id);

    env.world.clock.advance(4 * DAY);
    let report = reconcile.run_once().await.unwrap();

    assert_eq!((report.orphans_seen, report.orphans_deleted), (1, 0));
    assert!(env.world.blobs.object(&key).is_some());
}

#[tokio::test]
async fn an_object_stored_between_the_listing_and_the_row_query_is_not_missing() {
    let env = env().await;
    let key = format!("t/{}/late", short(&env.world));
    let late = new_blob(&env.world, 7, &key, 1);
    let store = Arc::new(RacingStore::default());
    *store.after_list.lock().unwrap() = Some((env.world.uow.shared_state(), late.clone()));
    let mut deps = deps(&env.world, GcMode::Enforce);
    deps.store = store.clone();

    let report = BlobReconcile::new(deps).run_once().await.unwrap();

    assert!(row(&env.world, late.id).await.is_some());
    assert!(store.inner.object(&key).is_some());
    assert_eq!(report.missing, Vec::new());
}

// --- metrics ----------------------------------------------------------------------------------

/// The value of the sample `series` (name and labels, as Prometheus renders them).
fn sample(rendered: &str, series: &str) -> Option<f64> {
    rendered
        .lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' '))
        .map(|value| value.parse().unwrap())
}

fn held_sample(rendered: &str, source: HoldSource) -> Option<f64> {
    let series = format!("rustdrive_gc_held_total{{source=\"{}\"}}", source.as_str());
    sample(rendered, &series)
}

#[tokio::test]
async fn a_pass_counts_the_revivals_since_the_previous_pass() {
    let env = env().await;
    let gc = BlobGc::new(deps(&env.world, GcMode::DryRun));
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(DAY);
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.blobs()
        .add_refs(env.world.tenant(), blob.id, 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(gc.run_once().await.unwrap().revived, 1);
    assert_eq!(gc.run_once().await.unwrap().revived, 0, "counted once");
    let off = BlobGc::new(deps(&env.world, GcMode::Off));
    assert_eq!(off.run_once().await.unwrap().revived, 0);
}

/// Fails the first check, then holds nothing.
#[derive(Debug, Default)]
struct FailOnce(AtomicBool);

#[async_trait]
impl BlobHolds for FailOnce {
    async fn held(
        &self,
        _tx: &mut dyn Tx,
        _tenant: TenantId,
        _blob_ids: &[BlobId],
    ) -> Result<HashMap<BlobId, HoldSource>, AppError> {
        if self.0.swap(true, Ordering::SeqCst) {
            Ok(HashMap::new())
        } else {
            Err(AppError::unavailable("holds down"))
        }
    }
}

/// A local Prometheus recorder for this test's thread, with the GC metrics registered.
fn recorder() -> (
    metrics::LocalRecorderGuard<'static>,
    metrics_exporter_prometheus::PrometheusHandle,
) {
    let recorder = Box::leak(Box::new(
        metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder(),
    ));
    let handle = recorder.handle();
    let guard = metrics::set_default_local_recorder(recorder);
    register_metrics();
    (guard, handle)
}

/// Revives `blob` (released earlier) with a committed reference.
async fn revive(world: &FakeWorld, blob: BlobId) {
    let mut tx = world.uow.begin().await.unwrap();
    tx.blobs().add_refs(world.tenant(), blob, 1).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_failed_pass_still_counts_its_revivals_once() {
    let (_guard, metrics) = recorder();
    let env = env().await;
    let gc = BlobGc::new(deps_with(
        &env.world,
        GcMode::DryRun,
        Arc::new(FailOnce::default()),
    ));
    let revived = seed(&env.world, 1, "t/a/1", 1, true).await;
    release(&env.world, revived.id, 1).await;
    env.world.clock.advance(DAY);
    revive(&env.world, revived.id).await;
    let candidate = seed(&env.world, 2, "t/a/2", 1, true).await;
    release(&env.world, candidate.id, 1).await;
    env.world.clock.advance(8 * DAY);
    let total = || sample(&metrics.render(), "rustdrive_gc_revived_total");

    assert!(gc.run_once().await.is_err(), "the holds check fails");
    assert_eq!(total(), Some(1.0), "counted although the pass failed");
    assert_eq!(gc.run_once().await.unwrap().revived, 0);
    assert_eq!(total(), Some(1.0), "counted once");
}

#[tokio::test]
async fn a_node_taking_the_lock_counts_only_the_revivals_after_it() {
    let env = env().await;
    let gc = BlobGc::new(deps(&env.world, GcMode::DryRun));
    let blob = seed(&env.world, 1, "t/a/1", 1, true).await;
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(DAY);
    revive(&env.world, blob.id).await;
    env.world.clock.advance(DAY);

    gc.lock_changed(true);

    assert_eq!(
        gc.run_once().await.unwrap().revived,
        0,
        "the previous holder's"
    );
}

#[tokio::test]
async fn the_gc_metrics_follow_each_pass() {
    let (_guard, handle) = recorder();
    let env = env().await;
    let short = short(&env.world);
    let a = seed(&env.world, 1, &format!("t/{short}/1"), 1, true).await;
    let b = seed(&env.world, 2, &format!("t/{short}/2"), 1, true).await;
    seed(&env.world, 3, &format!("t/{short}/3"), 1, false).await;
    release(&env.world, a.id, 1).await;
    release(&env.world, b.id, 1).await;
    env.world.clock.advance(8 * DAY);
    let deleted = |r: &str| sample(r, "rustdrive_gc_deleted_total");
    assert_eq!(deleted(&handle.render()), Some(0.0));

    BlobGc::new(deps(&env.world, GcMode::DryRun))
        .run_once()
        .await
        .unwrap();
    let rendered = handle.render();
    assert_eq!(sample(&rendered, "rustdrive_gc_candidates"), Some(2.0));
    #[allow(clippy::cast_precision_loss, reason = "small test sizes")]
    let bytes = (a.size + b.size) as f64;
    assert_eq!(sample(&rendered, "rustdrive_gc_dry_run_bytes"), Some(bytes));
    assert_eq!(deleted(&rendered), Some(0.0));

    BlobGc::new(deps(&env.world, GcMode::Enforce))
        .run_once()
        .await
        .unwrap();
    let rendered = handle.render();
    assert_eq!(deleted(&rendered), Some(2.0));
    let reclaimed = sample(&rendered, "rustdrive_gc_reclaimed_bytes_total");
    assert_eq!(reclaimed, Some(bytes));
    let estimate = sample(&rendered, "rustdrive_gc_dry_run_bytes");
    assert_eq!(estimate, Some(bytes), "the last dry run's estimate stays");
    assert_eq!(sample(&rendered, "rustdrive_gc_candidates"), Some(2.0));

    let stray = format!("t/{short}/stray");
    put(&env.world.blobs, &stray).await;
    let reconcile = BlobReconcile::new(deps(&env.world, GcMode::Enforce));
    reconcile.run_once().await.unwrap();
    let missing = sample(&handle.render(), "rustdrive_gc_missing_objects");
    assert_eq!(missing, Some(1.0));
    env.world.clock.advance(8 * DAY);
    reconcile.run_once().await.unwrap();
    let orphans = sample(&handle.render(), "rustdrive_gc_orphans_deleted_total");
    assert_eq!(orphans, Some(1.0));
}

#[tokio::test]
async fn a_hold_counts_under_its_source() {
    let (_guard, handle) = recorder();

    report::record_held([
        HoldSource::IpfsPin,
        HoldSource::SiteSnapshot,
        HoldSource::IpfsPin,
    ]);

    let rendered = handle.render();
    assert_eq!(held_sample(&rendered, HoldSource::IpfsPin), Some(2.0));
    assert_eq!(held_sample(&rendered, HoldSource::SiteSnapshot), Some(1.0));
    assert_eq!(held_sample(&rendered, HoldSource::SiteBuild), Some(0.0));
    assert_eq!(
        held_sample(&rendered, HoldSource::ArweaveArchive),
        Some(0.0)
    );
}

#[tokio::test]
async fn a_pass_counts_held_candidates_by_source() {
    let (_guard, handle) = recorder();
    let env = env().await;
    let blobs = candidates(&env.world, 3).await;
    let holds = HoldSome([blobs[0].id, blobs[1].id].into());

    BlobGc::new(deps_with(&env.world, GcMode::DryRun, Arc::new(holds)))
        .run_once()
        .await
        .unwrap();

    let rendered = handle.render();
    assert_eq!(held_sample(&rendered, HoldSource::IpfsPin), Some(2.0));
    assert_eq!(held_sample(&rendered, HoldSource::SiteSnapshot), Some(0.0));
}

/// A store whose delete of `refused` fails, holding every object of `world`.
async fn refusing(world: &FakeWorld, refused: &str) -> Arc<RacingStore> {
    let store = Arc::new(RacingStore::default());
    for key in world.blobs.keys() {
        put(&store.inner, &key).await;
    }
    store.refused.lock().unwrap().insert(refused.to_owned());
    store
}

#[tokio::test]
async fn a_pass_failing_halfway_counts_the_blobs_it_collected() {
    let (_guard, handle) = recorder();
    let env = env().await;
    let blobs = candidates(&env.world, 2).await;
    let mut deps = deps(&env.world, GcMode::Enforce);
    deps.store = refusing(&env.world, &blobs[1].object_key).await;

    assert!(BlobGc::new(deps).run_once().await.is_err());

    assert_eq!(row(&env.world, blobs[0].id).await, None);
    let rendered = handle.render();
    assert_eq!(sample(&rendered, "rustdrive_gc_deleted_total"), Some(1.0));
    #[allow(clippy::cast_precision_loss, reason = "small test sizes")]
    let reclaimed = blobs[0].size as f64;
    let total = sample(&rendered, "rustdrive_gc_reclaimed_bytes_total");
    assert_eq!(total, Some(reclaimed));
}

#[tokio::test]
async fn a_reconciliation_failing_halfway_counts_its_deletes_and_reports_missing_objects() {
    let (_guard, handle) = recorder();
    let env = env().await;
    let short = short(&env.world);
    seed(&env.world, 1, &format!("t/{short}/1"), 1, false).await;
    put(&env.world.blobs, &format!("t/{short}/s1")).await;
    put(&env.world.blobs, &format!("t/{short}/s2")).await;
    let mut deps = deps(&env.world, GcMode::Enforce);
    deps.store = refusing(&env.world, &format!("t/{short}/s2")).await;
    let reconcile = BlobReconcile::new(deps);
    reconcile.run_once().await.unwrap();
    reconcile.lock_changed(false);
    env.world.clock.advance(8 * DAY);

    assert!(reconcile.run_once().await.is_err());

    let rendered = handle.render();
    let deleted = sample(&rendered, "rustdrive_gc_orphans_deleted_total");
    assert_eq!(deleted, Some(1.0));
    let missing = sample(&rendered, "rustdrive_gc_missing_objects");
    assert_eq!(
        missing,
        Some(1.0),
        "the missing object found before the error"
    );
}

/// The gauges only the holder updates read 0 on a node once it stops holding the lock, so
/// `max()` over the nodes follows the new holder.
#[tokio::test]
async fn a_node_that_stops_holding_the_lock_stops_reporting_its_gauges() {
    let (_guard, handle) = recorder();
    let env = env().await;
    let short = short(&env.world);
    let blob = seed(&env.world, 1, &format!("t/{short}/1"), 1, true).await;
    seed(&env.world, 2, &format!("t/{short}/2"), 1, false).await;
    release(&env.world, blob.id, 1).await;
    env.world.clock.advance(8 * DAY);
    let gauges = || {
        let rendered = handle.render();
        [
            "rustdrive_gc_candidates",
            "rustdrive_gc_dry_run_bytes",
            "rustdrive_gc_missing_objects",
        ]
        .map(|name| sample(&rendered, name).unwrap())
    };
    let lock = Arc::new(crate::fakes::FakeSingletonLock::default());
    let gc: Arc<dyn SingletonTask> = Arc::new(BlobGc::new(deps(&env.world, GcMode::DryRun)));
    let reconcile: Arc<dyn SingletonTask> =
        Arc::new(BlobReconcile::new(deps(&env.world, GcMode::DryRun)));
    let mut gc = crate::jobs::SingletonRunner::new(lock.clone(), gc);
    let mut reconcile = crate::jobs::SingletonRunner::new(lock, reconcile);

    gc.step().await.unwrap();
    reconcile.step().await.unwrap();
    let [candidates, bytes, missing] = gauges();
    assert_eq!((candidates, missing), (1.0, 1.0));
    assert!(bytes > 0.0);

    gc.release().await.unwrap();
    reconcile.release().await.unwrap();
    assert_eq!(gauges(), [0.0; 3]);

    // A pass that finds the lock lost at a safe point clears them too.
    gc.task().tick(&mut Lost).await.unwrap();
    reconcile.task().tick(&mut Lost).await.unwrap();
    assert_eq!(gauges(), [0.0; 3]);
}

#[test]
fn hold_sources_read_back_their_labels() {
    for source in HoldSource::ALL {
        assert_eq!(HoldSource::parse(source.as_str()), Some(source));
    }
    assert_eq!(HoldSource::parse("version"), None);
}

/// Every metric the contract (`deploy/observability/metrics.yaml`) gives this stream is
/// exposed from registration on, and the GC exposes nothing else.
#[test]
fn registration_exposes_every_gc_metric_of_the_contract() {
    let contract = include_str!("../../../../../deploy/observability/metrics.yaml");
    let mut owned = Vec::new();
    let mut name = None;
    for line in contract.lines().map(str::trim) {
        if let Some(n) = line.strip_prefix("- name: ") {
            name = Some(n);
        } else if line == "owner: W2-GC-HOLDS" {
            owned.extend(name.take());
        }
    }
    assert_eq!(owned.len(), 8, "{owned:?}");
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    metrics::with_local_recorder(&recorder, register_metrics);
    let rendered = recorder.handle().render();
    let mut exposed: Vec<&str> = rendered
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .filter_map(|l| l.split([' ', '{']).next())
        .collect();
    exposed.sort_unstable();
    exposed.dedup();
    owned.sort_unstable();
    assert_eq!(exposed, owned);
    for source in HoldSource::ALL {
        assert_eq!(held_sample(&rendered, source), Some(0.0), "{source:?}");
    }
}
