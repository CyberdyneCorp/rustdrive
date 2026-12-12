//! Failures part way through an upload: what they leave in the blob store, and how the
//! client's retry recovers. Also the chunk lease and the expiry job's error handling.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use rustdrive_domain::DepthLimit;

use super::*;
use crate::content::naming::upload_blob_key;
use crate::fakes::{FakeBlobStore, FakeUnitOfWork};
use crate::ports::BlobStore;
use crate::ports::blob_store::{
    BlobError, ByteRange, CompletedPart, ListPage, ObjectInfo, UploadId as MultipartId,
};

/// Work to run once, during the next copy.
type DuringCopy = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// The blob store of `world` with two traps and two probes: the first copy after
/// [`Self::fail_commit_after_copy`] makes the next database commit fail, deletes of
/// [`Self::fail_deletes_of`] keys fail, every put and copy records whether a transaction was
/// open ([`Self::held_transaction`]), and [`Self::during_next_copy`] runs work mid-copy.
struct TrapStore {
    inner: Arc<FakeBlobStore>,
    uow: Arc<FakeUnitOfWork>,
    fail_commit_after_copy: AtomicBool,
    failing_deletes: Mutex<Vec<String>>,
    held: Mutex<Vec<&'static str>>,
    during_copy: Mutex<Option<DuringCopy>>,
}

impl std::fmt::Debug for TrapStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrapStore").finish_non_exhaustive()
    }
}

impl TrapStore {
    fn of(world: &FakeWorld) -> Arc<Self> {
        Arc::new(Self {
            inner: world.blobs.clone(),
            uow: world.uow.clone(),
            fail_commit_after_copy: AtomicBool::new(false),
            failing_deletes: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
            during_copy: Mutex::new(None),
        })
    }

    /// The blob-store calls that ran while a transaction was open.
    fn held_transaction(&self) -> Vec<&'static str> {
        self.held.lock().unwrap().clone()
    }

    fn during_next_copy(&self, work: DuringCopy) {
        *self.during_copy.lock().unwrap() = Some(work);
    }

    /// Records `call` if a transaction is open: the fake database has one connection, so
    /// beginning another waits for it.
    async fn probe(&self, call: &'static str) {
        let begun = tokio::time::timeout(Duration::from_millis(200), self.uow.begin()).await;
        if begun.is_err() {
            self.held.lock().unwrap().push(call);
        }
    }

    fn fail_commit_after_copy(&self) {
        self.fail_commit_after_copy.store(true, Ordering::SeqCst);
    }

    fn fail_deletes_of(&self, key: &str) {
        self.failing_deletes.lock().unwrap().push(key.to_owned());
    }
}

#[async_trait]
impl BlobStore for TrapStore {
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError> {
        self.probe("put").await;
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
        if self
            .failing_deletes
            .lock()
            .unwrap()
            .iter()
            .any(|k| k == key)
        {
            return Err(BlobError::Transport("injected".into()));
        }
        self.inner.delete(key).await
    }
    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError> {
        self.inner.list_prefix(prefix, next, limit).await
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError> {
        self.probe("copy").await;
        let during = self.during_copy.lock().unwrap().take();
        if let Some(work) = during {
            // Work that needs the database never finishes while this call holds a transaction.
            if tokio::time::timeout(Duration::from_secs(2), work)
                .await
                .is_err()
            {
                self.held.lock().unwrap().push("copy");
            }
        }
        self.inner.copy(from, to).await?;
        if self.fail_commit_after_copy.swap(false, Ordering::SeqCst) {
            self.uow.fail_next_commit();
        }
        Ok(())
    }
    async fn create_multipart(&self, key: &str) -> Result<MultipartId, BlobError> {
        self.inner.create_multipart(key).await
    }
    async fn upload_part(
        &self,
        key: &str,
        upload: &MultipartId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError> {
        self.probe("upload_part").await;
        self.inner.upload_part(key, upload, number, body, len).await
    }
    async fn complete_multipart(
        &self,
        key: &str,
        upload: &MultipartId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError> {
        self.inner.complete_multipart(key, upload, parts).await
    }
    async fn abort_multipart(&self, key: &str, upload: &MultipartId) -> Result<(), BlobError> {
        self.inner.abort_multipart(key, upload).await
    }
}

/// `world`'s services over `store`.
fn with_store(world: &FakeWorld, store: Arc<TrapStore>) -> crate::Services {
    let mut services = world.services.clone();
    services.blobs = store;
    services
}

/// Every stored object that is not staging: blob objects, committed or not.
fn blob_objects(world: &FakeWorld) -> Vec<String> {
    world
        .blobs
        .keys()
        .into_iter()
        .filter(|k| !k.starts_with("staging/"))
        .collect()
}

/// A folder nested `depth` levels below the root.
async fn nested(env: &Env, depth: usize) -> Node {
    let mut folder = env.root.clone();
    for level in 0..depth {
        folder = subfolder(env, folder.id, &format!("level {level}")).await;
    }
    folder
}

fn simple_cmd(target: UploadTarget, data: &[u8]) -> SimpleUpload {
    SimpleUpload {
        target,
        mime_type: "application/octet-stream".into(),
        body: body(data),
    }
}

async fn stored_upload(world: &FakeWorld, id: UploadId) -> rustdrive_domain::Upload {
    world.uow.state().await.uploads.uploads[&id].clone()
}

// --- what a refused commit leaves behind (regression: orphaned blob copies) -------------------

#[tokio::test]
async fn a_simple_upload_past_the_depth_limit_stores_nothing() {
    let mut env = env().await;
    let deep = nested(&env, 2).await;
    env.world.services.settings.max_depth = DepthLimit::new(2);

    let cmd = simple_cmd(new_file(deep.id, "a"), b"too deep");
    let err = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::DepthLimit);
    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
    assert_eq!(env.world.blobs.calls().copies, 0);
}

#[tokio::test]
async fn a_rejected_simple_upload_leaves_no_object() {
    let env = env().await;
    env.world
        .bind_hook("scanner", rustdrive_domain::HookTrigger::PreCommit)
        .await;
    env.world.hooks.reject_with("infected");
    let secret = subfolder(&env, env.root.id, "Secret").await;
    set_confidential(&env.world.services, &env.ctx, secret.id, true)
        .await
        .unwrap();

    for parent in [env.root.id, secret.id] {
        let cmd = simple_cmd(new_file(parent, "a"), b"eicar");
        let err = simple_upload(&env.world.services, &env.ctx, cmd)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::HookRejected);
    }

    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
    assert_eq!(env.world.blobs.calls().copies, 0, "refused before any copy");
}

#[tokio::test]
async fn a_failed_confidential_commit_deletes_its_copy() {
    let env = env().await;
    let secret = subfolder(&env, env.root.id, "Secret").await;
    set_confidential(&env.world.services, &env.ctx, secret.id, true)
        .await
        .unwrap();
    env.world.uow.fail_next_commit();

    let cmd = simple_cmd(new_file(secret.id, "a"), b"secret");
    let err = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(env.world.blobs.calls().copies, 1);
    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
}

#[tokio::test]
async fn a_failed_shareable_commit_deletes_its_copy_and_the_retry_stores_it_once() {
    let env = env().await;
    env.world.uow.fail_next_commit();
    let cmd = || simple_cmd(new_file(env.root.id, "a"), b"hello");

    simple_upload(&env.world.services, &env.ctx, cmd())
        .await
        .unwrap_err();
    let left = env.world.blobs.keys();
    let up = simple_upload(&env.world.services, &env.ctx, cmd())
        .await
        .unwrap();

    let blob = blob_of(&env.world, &up.node).await;
    assert_eq!(left, Vec::<String>::new(), "the copy was the upload's own");
    assert_eq!(env.world.blobs.keys(), vec![blob.object_key]);
    assert_eq!(read_file(&env.world, &up.node).await, b"hello");
}

// --- the tenant gate is never held across the blob store (L16, fence starvation) -------------

/// Regression: a simple upload encrypted, staged and copied its content inside its
/// transaction, so under load the tenant's gate was always held and an online move's fence
/// never got it.
#[tokio::test]
async fn a_simple_upload_holds_no_transaction_while_it_writes_to_the_blob_store() {
    let env = env().await;
    let store = TrapStore::of(&env.world);
    let s = with_store(&env.world, store.clone());
    let secret = subfolder(&env, env.root.id, "Secret").await;
    set_confidential(&s, &env.ctx, secret.id, true)
        .await
        .unwrap();

    for (parent, data) in [(env.root.id, &b"shared"[..]), (secret.id, b"secret")] {
        let up = simple_upload(&s, &env.ctx, simple_cmd(new_file(parent, "a"), data))
            .await
            .unwrap();
        assert_eq!(read_file(&env.world, &up.node).await, data);
    }

    assert_eq!(env.world.blobs.calls().copies, 2);
    assert_eq!(store.held_transaction(), Vec::<&str>::new());
}

/// The database is free while an upload copies, so an upload of the same content can commit
/// meanwhile: the first then references that blob and deletes its own copy.
#[tokio::test]
async fn an_upload_that_loses_the_dedup_race_references_the_winner_and_deletes_its_copy() {
    let env = env().await;
    let store = TrapStore::of(&env.world);
    let s = with_store(&env.world, store.clone());
    let winner = {
        let (s, ctx, root) = (env.world.services.clone(), env.ctx.clone(), env.root.id);
        tokio::spawn(async move {
            simple_upload(&s, &ctx, simple_cmd(new_file(root, "b"), b"same"))
                .await
                .unwrap()
        })
    };
    store.during_next_copy(Box::pin(async move {
        winner.await.unwrap();
    }));

    let up = simple_upload(
        &s,
        &env.ctx,
        simple_cmd(new_file(env.root.id, "a"), b"same"),
    )
    .await
    .unwrap();

    let blob = blob_of(&env.world, &up.node).await;
    assert_eq!(store.held_transaction(), Vec::<&str>::new());
    assert_eq!(blob.refcount, 2, "both files reference one blob");
    assert_eq!(env.world.blobs.keys(), vec![blob.object_key]);
    assert_eq!(read_file(&env.world, &up.node).await, b"same");
}

/// A folder made confidential between the upload's first look and its commit gets the content
/// staged again under a random key, so it never dedups with the shareable copy.
#[tokio::test]
async fn a_folder_made_confidential_mid_upload_gets_its_own_blob() {
    let env = env().await;
    let store = TrapStore::of(&env.world);
    let s = with_store(&env.world, store.clone());
    let folder = subfolder(&env, env.root.id, "Turns secret").await;
    let flip = {
        let (s, ctx, id) = (env.world.services.clone(), env.ctx.clone(), folder.id);
        async move {
            set_confidential(&s, &ctx, id, true).await.unwrap();
        }
    };
    store.during_next_copy(Box::pin(flip));

    let up = simple_upload(&s, &env.ctx, simple_cmd(new_file(folder.id, "a"), b"turns"))
        .await
        .unwrap();

    let blob = blob_of(&env.world, &up.node).await;
    assert_eq!(store.held_transaction(), Vec::<&str>::new());
    assert!(blob.confidential && blob.locator.is_none());
    assert_eq!(env.world.blobs.calls().copies, 2, "staged again");
    assert_eq!(env.world.blobs.keys(), vec![blob.object_key]);
    assert_eq!(read_file(&env.world, &up.node).await, b"turns");
}

#[tokio::test]
async fn a_resumable_upload_past_the_depth_limit_is_refused_at_creation() {
    let mut env = env().await;
    let deep = nested(&env, 2).await;
    env.world.services.settings.max_depth = DepthLimit::new(2);

    let err = create_upload(
        &env.world.services,
        &env.ctx,
        create(new_file(deep.id, "a"), 3),
    )
    .await
    .unwrap_err();

    assert_eq!(err.code(), ErrorCode::DepthLimit);
    assert!(env.world.uow.state().await.uploads.uploads.is_empty());
}

/// Every `HEAD` of an upload whose commit is refused retries the commit; none may add a copy.
#[tokio::test]
async fn a_refused_resumable_commit_copies_nothing_however_often_it_is_retried() {
    let mut env = env().await;
    let deep = nested(&env, 2).await;
    let s = env.world.services.clone();
    let up = create_upload(&s, &env.ctx, create(new_file(deep.id, "a"), 3))
        .await
        .unwrap();
    // The limit drops while the bytes are on their way.
    env.world.services.settings.max_depth = DepthLimit::new(2);
    let s = &env.world.services;

    let err = append(s, &env.ctx, up.id, b"abc", 0..3).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::DepthLimit);
    for _ in 0..3 {
        let err = upload_progress(s, &env.ctx, up.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::DepthLimit);
    }

    assert_eq!(env.world.blobs.calls().copies, 0);
    assert_eq!(blob_objects(&env.world), Vec::<String>::new());
    let stored = stored_upload(&env.world, up.id).await;
    assert_eq!(stored.state, UploadState::Committing);
}

/// Decision C17: a rejected resumable upload is ended through the terminate path, so its
/// staging is deleted, nothing was copied, and the upload is gone.
#[tokio::test]
async fn a_rejected_resumable_commit_copies_nothing_and_ends_the_upload() {
    let env = env().await;
    let data = pattern(CHUNK + 10, 21);
    env.world
        .bind_hook("scanner", rustdrive_domain::HookTrigger::PreCommit)
        .await;
    env.world.hooks.reject_with("infected");
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();

    let err = append(s, &env.ctx, up.id, &data, CHUNK..data.len())
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(err.detail(), "infected");
    let gone = upload_progress(s, &env.ctx, up.id).await.unwrap_err();
    assert_eq!(gone.code(), ErrorCode::NotFound);
    assert_eq!(blob_objects(&env.world), Vec::<String>::new());
    assert_eq!(env.world.blobs.calls().copies, 0, "refused before the copy");
    assert_eq!(
        env.world.blobs.keys(),
        Vec::<String>::new(),
        "staging is gone"
    );
    assert!(env.world.uow.state().await.versions.versions.is_empty());
}

#[tokio::test]
async fn a_resumable_commit_whose_transaction_fails_deletes_its_copy_and_commits_on_retry() {
    let env = env().await;
    let data = pattern(100, 22);
    let store = TrapStore::of(&env.world);
    let s = with_store(&env.world, store.clone());
    let up = create_upload(&s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    store.fail_commit_after_copy();

    let err = append(&s, &env.ctx, up.id, &data, 0..data.len())
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(blob_objects(&env.world), Vec::<String>::new());
    assert!(env.world.uow.state().await.blobs.blobs.is_empty());
    assert_eq!(
        stored_upload(&env.world, up.id).await.state,
        UploadState::Committing
    );
    let done = upload_progress(&s, &env.ctx, up.id).await.unwrap();
    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, data);
    assert_eq!(blob_objects(&env.world).len(), 1);
}

/// Spec "Failure before commit": the database fails after the final chunk's bytes are stored;
/// the client's retry succeeds.
#[tokio::test]
async fn a_failed_save_of_the_final_chunk_is_retried_by_resending_it() {
    let env = env().await;
    let data = pattern(CHUNK + 1000, 23);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();
    // The save after the last byte is the next commit.
    let uow = env.world.uow.clone();
    let last = Bytes::copy_from_slice(&data[CHUNK..]);
    let failing: ByteStream = Box::pin(futures::stream::once(async move {
        uow.fail_next_commit();
        Ok(last)
    }));
    let final_chunk = Chunk {
        upload: up.id,
        offset: CHUNK as u64,
        len: (data.len() - CHUNK) as u64,
        body: failing,
    };

    let err = append_chunk(s, &env.ctx, final_chunk).await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let head = upload_progress(s, &env.ctx, up.id).await.unwrap();
    assert_eq!((head.offset, head.file), (CHUNK as u64, None));
    let done = append(s, &env.ctx, up.id, &data, CHUNK..data.len())
        .await
        .unwrap();
    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, data);
    assert_eq!(staging_keys(&env.world), Vec::<String>::new());
}

#[tokio::test]
async fn a_completed_upload_lets_the_expiry_job_keep_its_blob() {
    let env = env().await;
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 3))
        .await
        .unwrap();
    let done = append(s, &env.ctx, up.id, b"abc", 0..3).await.unwrap();
    env.world.clock.advance(Duration::from_hours(25));

    tick(&env.world, env.world.blobs.clone()).await.unwrap();

    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, b"abc");
}

// --- the chunk lease (regression: a chunk held a row lock and a transaction while streaming) --

/// A chunk's body that, half way, runs `probe` as another request would.
fn probing_body<F, Fut>(data: &[u8], probe: F) -> ByteStream
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let pieces: Vec<Bytes> = data.chunks(64 * 1024).map(Bytes::copy_from_slice).collect();
    let half = pieces.len() / 2;
    let mut probe = Some(probe);
    let stream = futures::stream::iter(pieces.into_iter().enumerate()).then(move |(i, piece)| {
        let run = if i == half { probe.take() } else { None };
        async move {
            if let Some(run) = run {
                run().await;
            }
            Ok(piece)
        }
    });
    Box::pin(stream)
}

#[tokio::test]
async fn a_streaming_chunk_holds_no_transaction_and_keeps_other_appends_out() {
    let env = env().await;
    let data = pattern(2 * CHUNK, 24);
    let s = env.world.services.clone();
    let up = create_upload(&s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(None));
    let probe = {
        let (s, ctx, seen, copy) = (s.clone(), env.ctx.clone(), seen.clone(), data.clone());
        move || async move {
            // The fake database has one connection: this waits for any open transaction.
            let db = tokio::time::timeout(Duration::from_secs(5), s.uow.begin()).await;
            let db_free = db.is_ok_and(|tx| tx.is_ok());
            let second = append(&s, &ctx, up.id, &copy, 0..CHUNK).await;
            *seen.lock().unwrap() = Some((db_free, second.map_err(|e| e.code())));
        }
    };
    let chunk = Chunk {
        upload: up.id,
        offset: 0,
        len: CHUNK as u64,
        body: probing_body(&data[..CHUNK], probe),
    };

    append_chunk(&s, &env.ctx, chunk).await.unwrap();

    let (db_free, second) = seen.lock().unwrap().take().unwrap();
    assert!(db_free, "the database is free while a chunk streams");
    assert_eq!(second.unwrap_err(), ErrorCode::Conflict);
    let done = append(&s, &env.ctx, up.id, &data, CHUNK..data.len())
        .await
        .unwrap();
    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, data);
}

/// A client that stalls past the lease loses the upload to its own retry, and the stalled
/// request can no longer move the offset.
#[tokio::test]
async fn a_stalled_chunk_loses_its_lease_to_the_retry() {
    let env = env().await;
    let data = pattern(2 * CHUNK, 25);
    let s = env.world.services.clone();
    let up = create_upload(&s, &env.ctx, create(new_file(env.root.id, "a"), data.len()))
        .await
        .unwrap();
    let probe = {
        let (s, ctx, clock, copy) = (
            s.clone(),
            env.ctx.clone(),
            env.world.clock.clone(),
            data.clone(),
        );
        move || async move {
            clock.advance(Duration::from_mins(2));
            append(&s, &ctx, up.id, &copy, 0..CHUNK).await.unwrap();
        }
    };
    let stalled = Chunk {
        upload: up.id,
        offset: 0,
        len: CHUNK as u64,
        body: probing_body(&data[..CHUNK], probe),
    };

    let err = append_chunk(&s, &env.ctx, stalled).await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Conflict);
    assert_eq!(
        upload_progress(&s, &env.ctx, up.id).await.unwrap().offset,
        CHUNK as u64
    );
    let done = append(&s, &env.ctx, up.id, &data, CHUNK..data.len())
        .await
        .unwrap();
    let node = file_node(&env.world, done.file.unwrap()).await;
    assert_eq!(read_file(&env.world, &node).await, data);
}

#[tokio::test]
async fn a_failed_chunk_releases_its_lease() {
    let env = env().await;
    let data = pattern(CHUNK, 26);
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 2 * CHUNK))
        .await
        .unwrap();
    let short = Chunk {
        upload: up.id,
        offset: 0,
        len: CHUNK as u64,
        body: body(&data[..CHUNK - 1]),
    };
    append_chunk(s, &env.ctx, short).await.unwrap_err();

    assert!(env.world.uow.state().await.uploads.leases.is_empty());
    append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();
}

// --- expiry ----------------------------------------------------------------------------------

async fn tick(world: &FakeWorld, blobs: Arc<dyn BlobStore>) -> Result<(), AppError> {
    let task = UploadExpiry::new(world.uow.clone(), blobs, world.clock.clone());
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await
}

#[tokio::test]
async fn expiry_goes_on_past_an_upload_it_cannot_clean_and_reports_it() {
    let env = env().await;
    let data = pattern(2 * CHUNK, 27);
    let s = &env.world.services;
    let mut ids = Vec::new();
    for name in ["a", "b"] {
        let up = create_upload(s, &env.ctx, create(new_file(env.root.id, name), data.len()))
            .await
            .unwrap();
        append(s, &env.ctx, up.id, &data, 0..CHUNK).await.unwrap();
        ids.push(up.id);
    }
    let stuck = stored_upload(&env.world, ids[0]).await;
    let store = TrapStore::of(&env.world);
    store.fail_deletes_of(&stuck.staging_key);
    env.world.clock.advance(Duration::from_hours(25));

    let err = tick(&env.world, store).await.unwrap_err();

    assert!(
        err.detail().contains("1 expired uploads"),
        "{}",
        err.detail()
    );
    assert!(err.detail().contains(&ids[0].to_string()));
    let left = env.world.uow.state().await.uploads.uploads;
    assert_eq!(left.keys().copied().collect::<Vec<_>>(), [ids[0]]);
    tick(&env.world, env.world.blobs.clone()).await.unwrap();
    assert!(env.world.uow.state().await.uploads.uploads.is_empty());
    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
}

#[tokio::test]
async fn expiry_deletes_a_copy_an_unfinished_commit_left_behind() {
    let env = env().await;
    let s = &env.world.services;
    let up = create_upload(s, &env.ctx, create(new_file(env.root.id, "a"), 10))
        .await
        .unwrap();
    let staging = stored_upload(&env.world, up.id).await.staging_key;
    let copy = upload_blob_key(&staging).unwrap();
    let left: ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"x"))]));
    env.world.blobs.put(&copy, left, 1).await.unwrap();
    env.world.clock.advance(Duration::from_hours(25));

    tick(&env.world, env.world.blobs.clone()).await.unwrap();

    assert_eq!(env.world.blobs.keys(), Vec::<String>::new());
}
