//! Moves of a tenant with thumbnails (thumbnails task 6.1, design TH15), fenced and online, while
//! it writes. Before the move it has a ready thumbnail, a refused one (a file of a picture's type
//! that is not a picture) and a pending one (a queued `thumbnail` job), and a photo nobody asked
//! for yet:
//!
//! - under the fence the ready thumbnail is still served, and a request that would queue a job is
//!   the retryable `tenant_moving`;
//! - the manifest copies `thumbnails` right after `blobs`, and its rows and the pictures' blob rows
//!   arrive row for row, each table with a matching checksum and the expected count in the move's
//!   verification; the pending job arrives with the `jobs`;
//! - the destination serves the ready picture without decoding again, still refuses the refused
//!   file, and its worker makes the pending one from the moved job (a second request queues no
//!   second job) and the late one;
//! - a blob shred on the destination drops the thumbnail: no row, the picture unreadable, and the
//!   file answers `content_destroyed`;
//! - `tenants.departed_purge` removes the source's thumbnails, pictures and jobs, and the
//!   destination still serves its own.
//!
//! The fenced test needs `RUSTDRIVE_TEST_DATABASE_URL` and runs with the workspace tests
//! (`ci.yml`); the online one needs the logical pair (`online-move.yml`).

use super::*;

use rustdrive_application::fakes::FakeThumbnailRenderer;
use rustdrive_application::jobs::{
    Backoff, Finished, JobRegistry, JobRunner, SingletonTask, WorkerSettings,
};
use rustdrive_application::ports::SingletonLock as _;
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::usecases::keys::testing::read_blob;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::thumbnails::testing::PNG;
use rustdrive_application::usecases::thumbnails::{
    MAX_RUNNING, THUMBNAIL_KIND, ThumbnailAnswer, ThumbnailJob, read_thumbnail, request_thumbnail,
};
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_domain::{BlobId, VersionId};
use rustdrive_postgres::moves::manifest::{MANIFEST, Purge, Rule};

/// The tables whose rows the thumbnails add, checksummed by the move.
const TABLES: [&str; 2] = ["thumbnails", "blobs"];
/// What the fake decoder refuses as `unsupported`: a picture's type, not a picture's bytes.
const NOT_A_PICTURE: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg'/>";
/// The JPEG every picture of the fake decoder is.
const FAKE_JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xD9];

/// A tenant's photos, on `s0` at first.
struct Photos {
    ctx: RequestContext,
    /// The object store of both shards: shards share the bucket.
    store: Arc<FakeBlobStore>,
    /// Asked for and made before the move (or before its fence).
    made: Vec<NodeId>,
    /// Asked for before the move, and refused.
    refused: NodeId,
    /// Asked for before the move; its job waits.
    pending: NodeId,
    /// Asked for under the fence, then on the destination.
    late: NodeId,
}

impl Photos {
    async fn seed(shards: &Shards, admin: &RequestContext) -> Self {
        let source = services(&shards.s0);
        let root = root(&source, admin).await;
        let mut photos = Self {
            ctx: admin.clone(),
            store: Arc::default(),
            made: Vec::new(),
            refused: root,
            pending: root,
            late: root,
        };
        let s = photos.source(shards);
        let ready = photos.upload(&s, root, "ready.png", PNG).await;
        photos.made.push(ready);
        photos.refused = photos.upload(&s, root, "refused.png", NOT_A_PICTURE).await;
        photos.pending = photos.upload(&s, root, "pending.png", PNG).await;
        photos.late = photos.upload(&s, root, "late.png", PNG).await;

        for node in [ready, photos.refused] {
            assert_pending(&photos.ask(&s, node).await);
        }
        let decoder = Arc::new(FakeThumbnailRenderer::default());
        let made = photos.run_jobs(&shards.s0, decoder.clone()).await;
        assert_eq!(made, [Finished::Succeeded, Finished::Succeeded]);
        assert_eq!(decoder.decodes(), 2);
        photos.assert_ready_and_refused(&s).await;
        assert_pending(&photos.ask(&s, photos.pending).await);
        assert_eq!(queued(shards.pool(&s0()), photos.tenant()).await, 1);
        photos
    }

    fn tenant(&self) -> TenantId {
        self.ctx.tenant
    }

    /// The tenant's use cases on the shard `db` at `epoch`, through its gate, thumbnails on with
    /// the fake decoder's version.
    fn on(&self, db: &Database, epoch: PlacementEpoch) -> Services {
        let mut s = Services {
            blobs: self.store.clone(),
            ..tenant_services(db, self.tenant(), epoch)
        };
        s.settings.thumbnails.enabled = true;
        s.settings.thumbnails.decoder = Some(1);
        s
    }

    fn source(&self, shards: &Shards) -> Services {
        self.on(&shards.s0, PlacementEpoch::FIRST)
    }

    fn destination(&self, shards: &Shards) -> Services {
        self.on(&shards.s1, PlacementEpoch(2))
    }

    async fn upload(&self, s: &Services, parent: NodeId, name: &str, body: &[u8]) -> NodeId {
        let cmd = SimpleUpload {
            target: target_from(Some(parent), Some(name.into()), None).unwrap(),
            mime_type: "image/png".into(),
            // The name makes each content its own: identical uploads share one thumbnail.
            body: Box::pin(futures::stream::iter([Ok([body, name.as_bytes()]
                .concat()
                .into())])),
        };
        simple_upload(s, &self.ctx, cmd).await.unwrap().node.id
    }

    async fn ask(&self, s: &Services, node: NodeId) -> Result<ThumbnailAnswer, AppError> {
        request_thumbnail(s, &self.ctx, node).await
    }

    /// Runs every due `thumbnail` job of `db` with `decoder`, as that shard's worker does.
    async fn run_jobs(&self, db: &Database, decoder: Arc<FakeThumbnailRenderer>) -> Vec<Finished> {
        let s = services(db);
        let uow = Arc::new(PgUnitOfWork::new(db));
        let job = ThumbnailJob::new(
            uow.clone(),
            self.store.clone(),
            s.keys.clone(),
            decoder,
            s.clock.clone(),
            s.ids.clone(),
        );
        let mut registry = JobRegistry::new();
        registry.register(Arc::new(job), MAX_RUNNING).unwrap();
        let runner = JobRunner::new(
            uow,
            s.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: "thumbnails".into(),
                lease: Duration::from_secs(60),
                backoff: Backoff::default(),
            },
        );
        let mut finished = Vec::new();
        while let Some(job) = runner.claim().await.unwrap() {
            finished.push(runner.run_claimed(&job).await.unwrap());
        }
        finished
    }

    /// The made files' pictures read as the decoder made them; the refused file has none.
    async fn assert_ready_and_refused(&self, s: &Services) {
        for node in &self.made {
            assert_picture(s, self.ask(s, *node).await).await;
        }
        let refused = self.ask(s, self.refused).await.unwrap_err();
        assert_eq!(refused.code(), ErrorCode::NoThumbnail, "{refused:?}");
    }

    /// The current version of `node` and its blob, on `shard`.
    async fn content(&self, shards: &Shards, shard: &ShardId, node: NodeId) -> (VersionId, BlobId) {
        let (version, blob): (Uuid, Uuid) = sqlx::query_as(
            "SELECT v.id, v.blob_id FROM nodes n JOIN versions v ON v.id = n.current_version_id
             WHERE n.id = $1",
        )
        .bind(node.as_uuid())
        .fetch_one(shards.pool(shard))
        .await
        .unwrap();
        (VersionId::from_uuid(version), BlobId::from_uuid(blob))
    }

    /// The picture of `source`'s thumbnail on `shard`, if it has a record.
    async fn picture(&self, shards: &Shards, shard: &ShardId, source: BlobId) -> Option<BlobId> {
        let found: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT blob_id FROM thumbnails WHERE source_blob_id = $1")
                .bind(source.as_uuid())
                .fetch_optional(shards.pool(shard))
                .await
                .unwrap();
        found.map(|picture| BlobId::from_uuid(picture.expect("a ready record")))
    }
}

#[track_caller]
fn assert_pending(answer: &Result<ThumbnailAnswer, AppError>) {
    assert!(matches!(answer, Ok(ThumbnailAnswer::Pending)), "{answer:?}");
}

async fn assert_picture(s: &Services, answer: Result<ThumbnailAnswer, AppError>) {
    let Ok(ThumbnailAnswer::Ready(content)) = answer else {
        panic!("not ready: {answer:?}");
    };
    assert_eq!((content.width, content.height), (512, 384));
    assert_eq!(read_thumbnail(s, &content).await.unwrap(), FAKE_JPEG);
}

/// The tenant's queued `thumbnail` jobs on `pool`.
async fn queued(pool: &PgPool, tenant: TenantId) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE tenant_id = $1 AND kind = $2 AND state = 'queued'",
    )
    .bind(tenant.as_uuid())
    .bind(THUMBNAIL_KIND)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The tenant's thumbnail records on `pool`, by state.
async fn records(pool: &PgPool, tenant: TenantId) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT state, count(*) FROM thumbnails WHERE tenant_id = $1 GROUP BY state ORDER BY state",
    )
    .bind(tenant.as_uuid())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The manifest copies `thumbnails` as it is, after the `blobs` its rows name, and purges it by
/// rows.
fn assert_in_the_manifest() {
    let at = |table: &str| MANIFEST.iter().position(|e| e.table == table).unwrap();
    let entry = MANIFEST[at("thumbnails")];
    assert_eq!((entry.rule, entry.purge), (Rule::Copy, Purge::Rows));
    assert!(at("blobs") < at("thumbnails"), "copied after blobs");
}

/// Runs the move `id` from before its fence to its end, then checks the destination and the
/// departed source.
async fn finish_with_thumbnails(shards: &Shards, moves: &TenantMoves, id: MoveId, photos: &Photos) {
    let source_rows = table_rows(shards, &s0(), photos.tenant(), &TABLES).await;
    under_the_fence(shards, moves, id, photos).await;
    let rested = finish(moves, &shards.store(), "node", id).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");

    assert_eq!(
        table_rows(shards, &s1(), photos.tenant(), &TABLES).await,
        source_rows
    );
    assert_checksummed(shards, photos.tenant(), &TABLES).await;
    let records = u64::try_from(photos.made.len()).unwrap() + 1;
    assert_counted(shards, photos.tenant(), "thumbnails", records).await;
    assert_eq!(queued(shards.pool(&s1()), photos.tenant()).await, 1);

    served_on_the_destination(shards, photos).await;
    shredded_on_the_destination(shards, photos).await;
    assert_source_purged(shards, photos).await;
}

/// Under the fence the source serves the ready picture and refuses to queue a job.
async fn under_the_fence(shards: &Shards, moves: &TenantMoves, id: MoveId, photos: &Photos) {
    drive_until(moves, "node", id, |m| m.step >= MoveStep::Verifying).await;
    assert_eq!(shards.residency(&s0(), photos.tenant()).await, "fenced");
    let source = photos.source(shards);
    assert_picture(&source, photos.ask(&source, photos.made[0]).await).await;
    let err = photos.ask(&source, photos.late).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::TenantMoving, "{err:?}");
}

/// The move's verification counted `rows` of the tenant in `table`.
pub(super) async fn assert_counted(shards: &Shards, tenant: TenantId, table: &str, rows: u64) {
    let verified = shards.store().latest(tenant).await.unwrap().unwrap();
    let report = verified.verification.unwrap();
    let tables = report["tables"].as_array().unwrap();
    let entry = tables.iter().find(|t| t["table"] == table).unwrap();
    assert_eq!(entry["rows"], rows, "{entry}");
}

/// The destination serves what was made without decoding it again, keeps the refusal, and makes
/// the pending and the late thumbnails from one job each.
async fn served_on_the_destination(shards: &Shards, photos: &Photos) {
    let destination = photos.destination(shards);
    photos.assert_ready_and_refused(&destination).await;
    for node in [photos.pending, photos.late] {
        assert_pending(&photos.ask(&destination, node).await);
    }
    assert_eq!(queued(shards.pool(&s1()), photos.tenant()).await, 2);
    let decoder = Arc::new(FakeThumbnailRenderer::default());
    let made = photos.run_jobs(&shards.s1, decoder.clone()).await;
    assert_eq!(made, [Finished::Succeeded, Finished::Succeeded]);
    assert_eq!(decoder.decodes(), 2, "only the pending and the late one");
    for node in [photos.pending, photos.late] {
        assert_picture(&destination, photos.ask(&destination, node).await).await;
    }
    let ready = i64::try_from(photos.made.len()).unwrap() + 2;
    let states = records(shards.pool(&s1()), photos.tenant()).await;
    assert_eq!(states, [("ready".into(), ready), ("refused".into(), 1)]);
}

/// A blob shred on the destination drops the thumbnail with the content.
async fn shredded_on_the_destination(shards: &Shards, photos: &Photos) {
    let destination = photos.destination(shards);
    let before = records(shards.pool(&s1()), photos.tenant()).await;
    let (version, source) = photos.content(shards, &s1(), photos.made[0]).await;
    let picture = photos.picture(shards, &s1(), source).await.unwrap();
    let keys = KeyManager::from_services(&destination);
    let target = ShredTarget::Blob { version };
    let (tenant, who) = (photos.tenant(), &photos.ctx.subject);
    keys.shred(tenant, who, target).await.unwrap();

    assert_eq!(photos.picture(shards, &s1(), source).await, None);
    let cold = ContentKeys::new(destination.kms.clone());
    let read = read_blob(&*destination.uow, &cold, &*photos.store, tenant, picture).await;
    assert!(read.is_err(), "the picture is unreadable");
    let err = photos.ask(&destination, photos.made[0]).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed, "{err:?}");
    let after = records(shards.pool(&s1()), tenant).await;
    assert_eq!(
        after[0],
        ("ready".into(), before[0].1 - 1),
        "one record fewer"
    );
    assert_eq!(after[1], before[1]);
}

/// One tick of a singleton.
async fn tick(task: &dyn SingletonTask) {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
}

/// The source forgets the tenant's thumbnails, pictures and jobs; the destination still serves
/// its own.
async fn assert_source_purged(shards: &Shards, photos: &Photos) {
    purge_source(shards, photos.tenant(), &TABLES).await;
    let destination = photos.destination(shards);
    assert_picture(&destination, photos.ask(&destination, photos.pending).await).await;
}

/// `tenants.departed_purge` once the source's rows were kept long enough: none is left of the
/// departed tenant's `tables`, jobs and files.
pub(super) async fn purge_source(shards: &Shards, tenant: TenantId, tables: &[&str]) {
    sqlx::query(
        "UPDATE tenant_residency SET changed_at = changed_at - interval '2 days',
                                     departed_at = departed_at - interval '2 days'
         WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .execute(shards.s0.pool())
    .await
    .unwrap();
    let purge = DepartedPurge::new(Arc::new(shards.mover().await), s0(), 50);
    tick(&purge.holding_sources(shards.store())).await;
    let tables = [tables, &["jobs", "nodes", "versions"]].concat();
    for (table, rows) in table_rows(shards, &s0(), tenant, &tables).await {
        assert_eq!(rows, Value::Array(vec![]), "{table} on the source");
    }
    assert_eq!(shards.residency(&s0(), tenant).await, "departed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_move_keeps_ready_refused_and_pending_thumbnails() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    assert_in_the_manifest();
    let writing = Writing::start(&shards, "org-a").await;
    let photos = Photos::seed(&shards, &writing.admin).await;
    let moves = shards.node(None, shards.store(), quick()).await;
    let request = MoveRequest {
        mode: MoveModeRequest::Fenced,
        verify: None,
        force: false,
    };
    let org = OrgId::new("org-a");
    let started = moves.start_with(&org, &s1(), &request, "test").await;
    let id = started.unwrap().id;
    Box::pin(finish_with_thumbnails(&shards, &moves, id, &photos)).await;
    let ledger = writing.stop().await;
    assert_moved(&shards, photos.tenant(), &ledger, "thumbnails, fenced").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_keeps_ready_refused_and_pending_thumbnails() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(online_thumbnails(&pair, &shards), shards.scrub())).await;
}

/// A thumbnail made while the move follows the source arrives with the others, and a job queued
/// then is made on the destination.
async fn online_thumbnails(pair: &Pair, shards: &Shards) {
    assert_in_the_manifest();
    let writing = Writing::start(shards, "org-a").await;
    let mut photos = Photos::seed(shards, &writing.admin).await;
    let moves = shards.node(pair, shards.store(), quick()).await;
    // `full`: the final verification compares every table's checksum, not only its count.
    let id = start(&moves, "org-a", VerifyMode::Full).await.id;
    drive_until(&moves, "node", id, |m| m.step >= MoveStep::CatchingUp).await;
    assert_eq!(shards.residency(&s0(), photos.tenant()).await, "active");
    while_following(shards, &mut photos).await;

    Box::pin(finish_with_thumbnails(shards, &moves, id, &photos)).await;
    let ledger = writing.stop().await;
    assert_moved(shards, photos.tenant(), &ledger, "thumbnails, online").await;
}

/// While the move follows the source: the pending thumbnail is made there, and another photo's
/// job is queued.
async fn while_following(shards: &Shards, photos: &mut Photos) {
    let source = photos.source(shards);
    let decoder = Arc::new(FakeThumbnailRenderer::default());
    let made = photos.run_jobs(&shards.s0, decoder).await;
    assert_eq!(made, [Finished::Succeeded]);
    assert_picture(&source, photos.ask(&source, photos.pending).await).await;
    photos.made.push(photos.pending);
    let root = root(&source, &photos.ctx).await;
    photos.pending = photos.upload(&source, root, "during.png", PNG).await;
    assert_pending(&photos.ask(&source, photos.pending).await);
}
