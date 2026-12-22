//! Moves of a tenant with AI insights (ai-metadata-pipeline task 5.1, design AI20), fenced and
//! online, while it writes. Before the move it has a consent, a day's use, insights of a text and
//! of a picture, a refused file, a file whose job is queued, and files that wait for the gateway:
//! two for an hour, and one whose wait is over and whose job `ai.sweep` queued:
//!
//! - under the fence the source still serves insights; asking, deleting and withdrawing are the
//!   retryable `tenant_moving`; its worker and its sweep send nothing;
//! - the manifest copies `tenant_ai`, `ai_insights` and `ai_usage`, and their rows and the
//!   documents' blob rows arrive row for row, each table with a matching checksum;
//! - after the cut-over the source sends nothing, not even from a job a worker still remembers;
//! - the destination serves the insights and the refusal, and the consent is in force and the
//!   day's use counts there. Its worker sends what was queued or waited, each file once and
//!   nothing else, and the files that wait for an hour only after that hour;
//! - a blob shred on the destination drops ready insights and a file that waits;
//! - `tenants.departed_purge` removes the source's rows, and the destination still serves its own;
//! - a withdrawal on the destination ends what is left there.
//!
//! A job that is at the gateway when the move starts: an online move waits for it before the fence,
//! so its file is sent once. A fenced move fences first, so its answer is dropped and the file is
//! sent again on the destination, once.
//!
//! The fenced tests need `RUSTDRIVE_TEST_DATABASE_URL` and run with the workspace tests
//! (`ci.yml`); the online ones need the logical pair (`online-move.yml`).

use super::thumbnails::{assert_counted, purge_source};
use super::*;

use rustdrive_application::fakes::{FakeModelGateway, GatewayRequest};
use rustdrive_application::jobs::{Finished, JobHandler as _};
use rustdrive_application::ports::job_queue::{Job, JobState};
use rustdrive_application::ports::model_gateway::{GatewayError, ModelContent, ModelGateway};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::ai::testing::{
    SlowGateway, ai_job, consent, make_insights, run_ai_jobs, sweep, tick, turn_on,
};
use rustdrive_application::usecases::ai::{
    AI_KIND, InsightsAnswer, delete_insights, read_insights, request_insights, status,
    withdraw_consent,
};
use rustdrive_application::usecases::keys::testing::read_blob;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::thumbnails::testing::PNG;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_domain::{BlobId, ConsentState, InsightReason, VersionId};
use rustdrive_postgres::moves::manifest::{MANIFEST, Purge, Rule};

/// The tables whose rows the insights add, checksummed by the move.
const TABLES: [&str; 4] = ["tenant_ai", "ai_insights", "ai_usage", "blobs"];
/// Bytes that are no text, whatever the file's name says.
const NOT_TEXT: &[u8] = &[0xFF, 0x00, 0xFE];
const HOUR: Duration = Duration::from_hours(1);
/// What stands in [`sent`] for a picture, asked for its text and for its description.
const PICTURE: &str = "a picture";

/// A tenant's files, on `s0` at first.
struct Described {
    ctx: RequestContext,
    /// The object store of both shards: shards share the bucket.
    store: Arc<FakeBlobStore>,
    /// Texts with insights, and the summary of each.
    ready: Vec<(NodeId, String)>,
    /// A picture with insights: its text and a summary.
    picture: NodeId,
    /// Sent never: not a text.
    refused: NodeId,
    /// Waits for an hour.
    waiting: NodeId,
    /// Waits for an hour, and is shredded on the destination before that.
    doomed: NodeId,
    /// Its wait is over and its job is queued.
    due: NodeId,
    /// Asked for; its job is queued.
    queued: NodeId,
    /// The texts of `due` and `queued`.
    in_the_queue: [&'static str; 2],
    /// Asked for under the fence, then on the destination.
    late: NodeId,
}

impl Described {
    /// A tenant with a consent and no files yet.
    async fn consenting(shards: &Shards, admin: &RequestContext) -> Self {
        let parent = root(&services(&shards.s0), admin).await;
        let files = Self {
            ctx: admin.clone(),
            store: Arc::default(),
            ready: Vec::new(),
            picture: parent,
            refused: parent,
            waiting: parent,
            doomed: parent,
            due: parent,
            queued: parent,
            in_the_queue: ["due.txt", "queued.txt"],
            late: parent,
        };
        consent(&files.source(shards), admin).await;
        files
    }

    /// One file of each kind.
    async fn seed(shards: &Shards, admin: &RequestContext) -> Self {
        let mut files = Self::consenting(shards, admin).await;
        let s = files.source(shards);
        files.describe(&s, "ready.txt").await;
        files.seed_bytes(shards, &s).await;
        files.seed_queue(shards, &s).await;
        files.late = files.text(&s, "late.txt").await;
        files.assert_served(&s).await;
        files
    }

    /// The picture with insights, and the file that is refused.
    async fn seed_bytes(&mut self, shards: &Shards, s: &Services) {
        self.picture = self.upload(s, "scan.png", "image/png", PNG).await;
        self.refused = self.upload(s, "bytes.txt", "text/plain", NOT_TEXT).await;
        for node in [self.picture, self.refused] {
            self.assert_asked(s, node).await;
        }
        let made = self.work(&shards.s0, working()).await;
        assert_eq!(made, [Finished::Succeeded, Finished::Succeeded]);
    }

    /// The files that wait, and the two whose jobs are queued.
    async fn seed_queue(&mut self, shards: &Shards, s: &Services) {
        self.due = self.wait(shards, "due.txt", Duration::ZERO).await;
        self.waiting = self.wait(shards, "waiting.txt", HOUR).await;
        self.doomed = self.wait(shards, "doomed.txt", HOUR).await;
        self.sweep(&shards.s0).await;
        self.queued = self.text(s, "queued.txt").await;
        self.assert_asked(s, self.queued).await;
        assert_eq!(queued(shards, &s0(), self.tenant()).await.len(), 2);
    }

    fn tenant(&self) -> TenantId {
        self.ctx.tenant
    }

    /// How many files have a record: insights, a refusal or a wait.
    fn records(&self) -> u64 {
        self.ready.len() as u64 + 5
    }

    /// The feature on, over `s` and the shared store.
    fn over(&self, s: Services) -> Services {
        let mut s = Services {
            blobs: self.store.clone(),
            ..s
        };
        turn_on(&mut s.settings);
        s
    }

    /// The tenant's requests on the shard `db` at `epoch`, through its gate. The rate limits are
    /// the installation's, in the catalog.
    fn routed(&self, shards: &Shards, db: &Database, epoch: PlacementEpoch) -> Services {
        self.over(Services {
            rate_limiter: Arc::new(PgRateLimiter::on_catalog(&shards.catalog)),
            ..tenant_services(db, self.tenant(), epoch)
        })
    }

    fn source(&self, shards: &Shards) -> Services {
        self.routed(shards, &shards.s0, PlacementEpoch::FIRST)
    }

    fn destination(&self, shards: &Shards) -> Services {
        self.routed(shards, &shards.s1, PlacementEpoch(2))
    }

    /// The worker of a shard, which is bound to no tenant.
    fn worker(&self, db: &Database) -> Services {
        self.over(services(db))
    }

    async fn upload(&self, s: &Services, name: &str, mime: &str, body: &[u8]) -> NodeId {
        let parent = root(s, &self.ctx).await;
        let cmd = SimpleUpload {
            target: target_from(Some(parent), Some(name.into()), None).unwrap(),
            mime_type: mime.into(),
            body: Box::pin(futures::stream::iter([Ok(body.to_vec().into())])),
        };
        simple_upload(s, &self.ctx, cmd).await.unwrap().node.id
    }

    /// A text that holds its own name, which [`sent`] then shows.
    async fn text(&self, s: &Services, name: &str) -> NodeId {
        self.upload(s, name, "text/plain", name.as_bytes()).await
    }

    /// Uploads the text `name` and makes its insights.
    async fn describe(&mut self, s: &Services, name: &str) {
        let node = self.text(s, name).await;
        let summary = format!("About {name}.");
        make_insights(s, &self.ctx, node, &summary).await;
        self.ready.push((node, summary));
    }

    /// Uploads the text `name`, which the gateway refuses for `wait`, on the source.
    async fn wait(&self, shards: &Shards, name: &str, wait: Duration) -> NodeId {
        let s = self.source(shards);
        let node = self.text(&s, name).await;
        self.assert_asked(&s, node).await;
        let gateway = Arc::new(FakeModelGateway::default());
        gateway.script(Err(GatewayError::Unavailable {
            status: 503,
            retry_after: Some(wait),
        }));
        let made = self.work(&shards.s0, gateway).await;
        assert_eq!(made, [Finished::Succeeded], "{name}");
        self.assert_waits(&s, node).await;
        node
    }

    async fn assert_asked(&self, s: &Services, node: NodeId) {
        let answer = request_insights(s, &self.ctx, node).await;
        assert!(matches!(answer, Ok(InsightsAnswer::Pending)), "{answer:?}");
    }

    async fn assert_waits(&self, s: &Services, node: NodeId) {
        let answer = read_insights(s, &self.ctx, node).await;
        assert!(matches!(answer, Ok(InsightsAnswer::Waiting)), "{answer:?}");
    }

    async fn summary(&self, s: &Services, node: NodeId) -> String {
        match read_insights(s, &self.ctx, node).await {
            Ok(InsightsAnswer::Ready(view)) => view.summary,
            other => panic!("no insights: {other:?}"),
        }
    }

    /// Runs every due `ai.process` job of `db`, as that shard's worker does.
    async fn work(&self, db: &Database, gateway: Arc<dyn ModelGateway>) -> Vec<Finished> {
        let s = self.worker(db);
        run_ai_jobs(&s, &ai_job(&s, gateway)).await
    }

    /// One pass of `ai.sweep` on `db`.
    async fn sweep(&self, db: &Database) {
        tick(&sweep(&self.worker(db))).await.unwrap();
    }

    /// A pass of the sweep and then of the worker: what they sent.
    async fn sweep_and_work(&self, db: &Database) -> Vec<String> {
        let gateway = Arc::new(FakeModelGateway::default());
        self.sweep(db).await;
        for finished in self.work(db, gateway.clone()).await {
            assert_eq!(finished, Finished::Succeeded);
        }
        sent(&gateway)
    }

    /// Everything made before the move reads as it was made, asked for again or not.
    async fn assert_served(&self, s: &Services) {
        for (node, summary) in &self.ready {
            assert_eq!(self.summary(s, *node).await, *summary);
            let again = request_insights(s, &self.ctx, *node).await;
            assert!(matches!(again, Ok(InsightsAnswer::Ready(_))), "{again:?}");
        }
        let picture = read_insights(s, &self.ctx, self.picture).await;
        let Ok(InsightsAnswer::Ready(picture)) = picture else {
            panic!("no insights of the picture: {picture:?}");
        };
        assert_eq!(picture.text.as_deref(), Some("Text in the picture."));
        let refused = request_insights(s, &self.ctx, self.refused).await;
        let unsupported = matches!(
            refused,
            Ok(InsightsAnswer::NotMade {
                reason: InsightReason::Unsupported,
                retry_at: None
            })
        );
        assert!(unsupported, "{refused:?}");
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

    /// The record of `source` on the destination, with its document if it is ready.
    async fn record(&self, shards: &Shards, source: BlobId) -> Option<Option<BlobId>> {
        let found: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT blob_id FROM ai_insights WHERE source_blob_id = $1")
                .bind(source.as_uuid())
                .fetch_optional(shards.s1.pool())
                .await
                .unwrap();
        found.map(|document| document.map(BlobId::from_uuid))
    }

    /// How many transfers of `node`'s content the destination itself put on record.
    async fn transfers(&self, shards: &Shards, node: NodeId) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events
             WHERE tenant_id = $1 AND node_id = $2 AND kind = 'ai.content_sent' AND NOT moved_in",
        )
        .bind(self.tenant().as_uuid())
        .bind(node.as_uuid())
        .fetch_one(shards.s1.pool())
        .await
        .unwrap()
    }

    /// `node` has the gateway's answer, and the destination itself sent it `times` times.
    async fn assert_described(&self, shards: &Shards, node: NodeId, times: i64) {
        let summary = self.summary(&self.destination(shards), node).await;
        assert_eq!(summary, "A file.");
        assert_eq!(self.transfers(shards, node).await, times);
    }

    /// The files counted toward the tenant's allowance on the destination.
    async fn used(&self, shards: &Shards) -> u32 {
        let status = status(&self.destination(shards), &self.ctx).await.unwrap();
        let files: u64 = status.usage.iter().map(|day| day.files).sum();
        u32::try_from(files).unwrap()
    }
}

/// A gateway that answers every request.
fn working() -> Arc<FakeModelGateway> {
    Arc::default()
}

/// What `gateway` received, sorted: each text, and [`PICTURE`] once per request.
fn sent(gateway: &FakeModelGateway) -> Vec<String> {
    let text = |request| match request {
        GatewayRequest::Describe {
            content: ModelContent::Text(text),
            ..
        } => text,
        GatewayRequest::Describe { .. } | GatewayRequest::Transcribe { .. } => PICTURE.to_owned(),
        other => panic!("not a file: {other:?}"),
    };
    let mut sent: Vec<String> = gateway.requests().into_iter().map(text).collect();
    sent.sort();
    sent
}

/// The tenant's queued `ai.process` jobs on `shard`.
async fn queued(shards: &Shards, shard: &ShardId, tenant: TenantId) -> Vec<Job> {
    let db = if *shard == s0() {
        &shards.s0
    } else {
        &shards.s1
    };
    let mut tx = services(db).uow.begin().await.unwrap();
    let page = PageRequest {
        after: None,
        limit: 100,
    };
    let jobs = tx
        .jobs()
        .list(tenant, JobState::Queued, Some(AI_KIND), &page);
    jobs.await.unwrap().items
}

/// The hour that files on `shard` wait for is over.
async fn an_hour_passes(shards: &Shards, shard: &ShardId) {
    sqlx::query("UPDATE ai_insights SET retry_at = now() WHERE state = 'waiting'")
        .execute(shards.pool(shard))
        .await
        .unwrap();
}

/// The manifest copies the tables as they are, the insights after the `blobs` they name, and
/// purges them by rows.
fn assert_in_the_manifest() {
    let at = |table: &str| MANIFEST.iter().position(|e| e.table == table).unwrap();
    for table in ["tenant_ai", "ai_insights", "ai_usage"] {
        let entry = MANIFEST[at(table)];
        assert_eq!((entry.rule, entry.purge), (Rule::Copy, Purge::Rows));
    }
    assert!(at("blobs") < at("ai_insights"), "copied after blobs");
}

/// Runs the move `id` until only the source's purge is left.
async fn complete(shards: &Shards, moves: &TenantMoves, id: MoveId) {
    let rested = finish(moves, &shards.store(), "node", id).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");
}

/// Runs the move `id` from before its fence to its end, then checks both shards.
async fn finish_with_insights(shards: &Shards, moves: &TenantMoves, id: MoveId, files: &Described) {
    let tenant = files.tenant();
    let source_rows = table_rows(shards, &s0(), tenant, &TABLES).await;
    under_the_fence(shards, moves, id, files).await;
    complete(shards, moves, id).await;
    let copied = table_rows(shards, &s1(), tenant, &TABLES).await;
    assert_eq!(copied, source_rows);
    assert_verified(shards, files).await;

    nothing_leaves_the_source(shards, files).await;
    served_on_the_destination(shards, files).await;
    shredded_on_the_destination(shards, files).await;
    waiting_work_goes_on(shards, files).await;
    the_day_goes_on(shards, files).await;
    purge_source(shards, tenant, &TABLES).await;
    files.assert_served(&files.destination(shards)).await;
    withdrawn_on_the_destination(shards, files).await;
}

/// The move compared the checksums of [`TABLES`] and counted every record.
async fn assert_verified(shards: &Shards, files: &Described) {
    assert_checksummed(shards, files.tenant(), &TABLES).await;
    assert_counted(shards, files.tenant(), "ai_insights", files.records()).await;
}

/// Under the fence the source serves what it has, changes nothing and sends nothing.
async fn under_the_fence(shards: &Shards, moves: &TenantMoves, id: MoveId, files: &Described) {
    drive_until(moves, "node", id, |m| m.step >= MoveStep::Verifying).await;
    assert_eq!(shards.residency(&s0(), files.tenant()).await, "fenced");
    let source = files.source(shards);
    files.assert_served(&source).await;
    let asked = request_insights(&source, &files.ctx, files.late).await;
    let deleted = delete_insights(&source, &files.ctx, files.picture).await;
    let withdrawn = withdraw_consent(&source, &files.ctx).await;
    for refused in [
        asked.unwrap_err(),
        deleted.unwrap_err(),
        withdrawn.unwrap_err(),
    ] {
        assert_eq!(refused.code(), ErrorCode::TenantMoving, "{refused:?}");
    }
    assert_eq!(files.sweep_and_work(&shards.s0).await, [""; 0]);
}

/// After the cut-over the source's sweep, its worker, and a job that a worker claimed before and
/// still remembers send nothing and change nothing, although the files' wait is over there.
async fn nothing_leaves_the_source(shards: &Shards, files: &Described) {
    let left = queued(shards, &s0(), files.tenant()).await;
    assert_eq!(left.len(), 2, "the source keeps its rows until the purge");
    an_hour_passes(shards, &s0()).await;
    let (source, tables) = (s0(), ["ai_insights", "ai_usage", "jobs"]);
    let rows = || table_rows(shards, &source, files.tenant(), &tables);
    let before = rows().await;
    assert_eq!(files.sweep_and_work(&shards.s0).await, [""; 0]);
    let gateway = Arc::new(FakeModelGateway::default());
    let handler = ai_job(&files.worker(&shards.s0), gateway.clone());
    for job in left {
        handler.run(&job).await.expect_err("the tenant left");
    }
    assert_eq!(gateway.requests(), []);
    assert_eq!(rows().await, before);
    let asked = request_insights(&files.source(shards), &files.ctx, files.late).await;
    assert_eq!(asked.unwrap_err().code(), ErrorCode::TenantNotHere);
}

/// The destination serves what was made under the consent that came along, and its worker sends
/// the two files whose jobs were queued, once each. No other file leaves.
async fn served_on_the_destination(shards: &Shards, files: &Described) {
    let destination = files.destination(shards);
    files.assert_served(&destination).await;
    let ai = status(&destination, &files.ctx).await.unwrap();
    assert_eq!(ai.state, Some(ConsentState::InForce));

    let used = files.used(shards).await;
    let leaves = files.sweep_and_work(&shards.s1).await;
    assert_eq!(leaves, files.in_the_queue);
    assert_eq!(files.sweep_and_work(&shards.s1).await, [""; 0]);
    for node in [files.due, files.queued] {
        files.assert_described(shards, node, 1).await;
    }
    files.assert_waits(&destination, files.waiting).await;
    assert_eq!(files.used(shards).await, used, "counted when asked for");
    files.assert_served(&destination).await;
}

/// A blob shred on the destination drops ready insights, and a file that waits.
async fn shredded_on_the_destination(shards: &Shards, files: &Described) {
    let destination = files.destination(shards);
    let keys = KeyManager::from_services(&destination);
    let (tenant, who) = (files.tenant(), &files.ctx.subject);
    for node in [files.due, files.doomed] {
        let (version, source) = files.content(shards, &s1(), node).await;
        let document = files.record(shards, source).await.expect("a record");
        let target = ShredTarget::Blob { version };
        keys.shred(tenant, who, target).await.unwrap();

        assert_eq!(files.record(shards, source).await, None);
        let read = read_insights(&destination, &files.ctx, node).await;
        assert_eq!(read.unwrap_err().code(), ErrorCode::ContentDestroyed);
        if let Some(document) = document {
            let cold = ContentKeys::new(destination.kms.clone());
            let read = read_blob(&*destination.uow, &cold, &*files.store, tenant, document);
            assert!(read.await.is_err(), "the document is unreadable");
        }
    }
}

/// Once the hour is over, the file that waits is sent once, and the shredded one is not.
async fn waiting_work_goes_on(shards: &Shards, files: &Described) {
    an_hour_passes(shards, &s1()).await;
    files.sweep(&shards.s1).await;
    assert_eq!(files.sweep_and_work(&shards.s1).await, ["waiting.txt"]);
    assert_eq!(files.sweep_and_work(&shards.s1).await, [""; 0]);
    files.assert_described(shards, files.waiting, 1).await;
}

/// The day's use came along: with the limit at what was used, no further file may be asked for.
async fn the_day_goes_on(shards: &Shards, files: &Described) {
    let used = files.used(shards).await;
    let mut destination = files.destination(shards);
    destination.settings.ai.daily_files_per_tenant = used;
    let over = request_insights(&destination, &files.ctx, files.late).await;
    let over = over.unwrap_err();
    assert_eq!(over.code(), ErrorCode::AiLimit, "{over:?}");
    destination.settings.ai.daily_files_per_tenant = used + 1;
    files.assert_asked(&destination, files.late).await;
    assert_eq!(files.sweep_and_work(&shards.s1).await, ["late.txt"]);
    assert_eq!(files.used(shards).await, used + 1);
}

/// Withdrawing on the destination hides the insights at once, and its sweep deletes them.
async fn withdrawn_on_the_destination(shards: &Shards, files: &Described) {
    let destination = files.destination(shards);
    withdraw_consent(&destination, &files.ctx).await.unwrap();
    let read = read_insights(&destination, &files.ctx, files.picture).await;
    assert_eq!(read.unwrap_err().code(), ErrorCode::AiOff);
    files.sweep(&shards.s1).await;
    let left = table_rows(shards, &s1(), files.tenant(), &["ai_insights"]).await;
    assert_eq!(left["ai_insights"], Value::Array(vec![]));
}

/// Starts a fenced move of `org-a` to `s1`.
async fn start_fenced(moves: &TenantMoves) -> MoveId {
    let request = MoveRequest {
        mode: MoveModeRequest::Fenced,
        verify: None,
        force: false,
    };
    let org = OrgId::new("org-a");
    let started = moves.start_with(&org, &s1(), &request, "test").await;
    started.unwrap().id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_move_keeps_insights_consent_use_and_waiting_files() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    assert_in_the_manifest();
    let writing = Writing::start(&shards, "org-a").await;
    let files = Described::seed(&shards, &writing.admin).await;
    let moves = shards.node(None, shards.store(), quick()).await;
    let id = start_fenced(&moves).await;
    Box::pin(finish_with_insights(&shards, &moves, id, &files)).await;
    let ledger = writing.stop().await;
    assert_moved(&shards, files.tenant(), &ledger, "insights, fenced").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_keeps_insights_consent_use_and_waiting_files() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(online_insights(&pair, &shards), shards.scrub())).await;
}

/// What the source does while the move follows it arrives too: insights made, insights deleted.
async fn online_insights(pair: &Pair, shards: &Shards) {
    assert_in_the_manifest();
    let writing = Writing::start(shards, "org-a").await;
    let mut files = Described::seed(shards, &writing.admin).await;
    let moves = shards.node(pair, shards.store(), quick()).await;
    // `full`: the final verification compares every table's checksum, not only its count.
    let id = start(&moves, "org-a", VerifyMode::Full).await.id;
    drive_until(&moves, "node", id, |m| m.step >= MoveStep::CatchingUp).await;
    assert_eq!(shards.residency(&s0(), files.tenant()).await, "active");
    while_following(shards, &mut files).await;

    Box::pin(finish_with_insights(shards, &moves, id, &files)).await;
    let ledger = writing.stop().await;
    assert_moved(shards, files.tenant(), &ledger, "insights, online").await;
}

/// While the move follows the source: a deletion there, then the queued files are described (and
/// others take their place).
async fn while_following(shards: &Shards, files: &mut Described) {
    let source = files.source(shards);
    let (deleted, _) = files.ready.remove(0);
    let report = delete_insights(&source, &files.ctx, deleted).await.unwrap();
    assert_eq!((report.records, report.documents), (1, 1));
    let leaves = files.sweep_and_work(&shards.s0).await;
    assert_eq!(leaves, files.in_the_queue);
    for node in [files.due, files.queued] {
        files.ready.push((node, "A file.".into()));
    }
    files.describe(&source, "during.txt").await;
    files.in_the_queue = ["due during.txt", "queued during.txt"];
    let [due, queued] = files.in_the_queue;
    files.due = files.wait(shards, due, Duration::ZERO).await;
    files.sweep(&shards.s0).await;
    files.queued = files.text(&source, queued).await;
    files.assert_asked(&source, files.queued).await;
}

/// A file whose request is at the gateway, answered only when the test says so.
struct AtTheGateway {
    file: NodeId,
    gateway: Arc<FakeModelGateway>,
    answer: tokio::sync::oneshot::Sender<()>,
    worker: tokio::task::JoinHandle<Vec<Finished>>,
}

impl AtTheGateway {
    async fn send(shards: &Shards, files: &Arc<Described>) -> Self {
        let source = files.source(shards);
        let file = files.text(&source, "under way.txt").await;
        files.assert_asked(&source, file).await;
        let (answer, answered) = tokio::sync::oneshot::channel();
        let slow = SlowGateway::new(0, Box::pin(async move { answered.await.unwrap() }));
        let gateway = slow.inner.clone();
        let (db, files) = (shards.s0.clone(), files.clone());
        let worker = tokio::spawn(async move { files.work(&db, Arc::new(slow)).await });
        let deadline = Instant::now() + WAIT;
        while gateway.requests().is_empty() {
            assert!(Instant::now() < deadline, "nothing was sent");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Self {
            file,
            gateway,
            answer,
            worker,
        }
    }

    /// The gateway answers; how the job ended. Nothing further was sent.
    async fn answered(self) -> Vec<Finished> {
        self.answer.send(()).unwrap();
        let finished = self.worker.await.unwrap();
        assert_eq!(sent(&self.gateway), ["under way.txt"]);
        finished
    }
}

/// The fence comes first: the answer cannot be stored any more, and the job goes along.
#[tokio::test(flavor = "multi_thread")]
async fn a_fenced_move_sends_a_file_that_was_under_way_once_more_on_the_destination() {
    let Some(shards) = Shards::local().await else {
        return;
    };
    let writing = Writing::start(&shards, "org-a").await;
    let files = Arc::new(Described::consenting(&shards, &writing.admin).await);
    let under_way = AtTheGateway::send(&shards, &files).await;
    let file = under_way.file;
    let moves = shards.node(None, shards.store(), quick()).await;
    let id = start_fenced(&moves).await;
    let until = Instant::now() + Duration::from_secs(1);
    drive_until(&moves, "node", id, |m| {
        assert!(m.step <= MoveStep::Draining, "waits for the job: {m:?}");
        m.step == MoveStep::Draining && Instant::now() >= until
    })
    .await;
    let finished = under_way.answered().await;
    assert!(
        matches!(finished[..], [Finished::Retrying(_)]),
        "{finished:?}"
    );
    complete(&shards, &moves, id).await;

    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = $1")
        .bind(AI_KIND)
        .execute(shards.s1.pool())
        .await
        .unwrap();
    assert_eq!(files.sweep_and_work(&shards.s0).await, [""; 0]);
    assert_eq!(files.sweep_and_work(&shards.s1).await, ["under way.txt"]);
    assert_eq!(files.sweep_and_work(&shards.s1).await, [""; 0]);
    files.assert_described(&shards, file, 1).await;
    let ledger = writing.stop().await;
    assert_moved(&shards, files.tenant(), &ledger, "under way, fenced").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_waits_for_a_file_under_way_and_sends_it_once() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(online_under_way(&pair, &shards), shards.scrub())).await;
}

/// The move reaches `quiescing` and goes no further.
async fn stays_quiescing(moves: &TenantMoves, id: MoveId) {
    drive_until(moves, "node", id, |m| m.step == MoveStep::Quiescing).await;
    hold(moves, id, MoveStep::Quiescing, Duration::from_secs(1)).await;
}

/// The move waits in `quiescing`, unfenced, so the answer is stored on the source and moves.
async fn online_under_way(pair: &Pair, shards: &Shards) {
    let writing = Writing::start(shards, "org-a").await;
    let files = Arc::new(Described::consenting(shards, &writing.admin).await);
    let under_way = AtTheGateway::send(shards, &files).await;
    let file = under_way.file;
    let moves = shards.node(pair, shards.store(), quick()).await;
    let id = start(&moves, "org-a", VerifyMode::Full).await.id;
    stays_quiescing(&moves, id).await;
    assert_eq!(under_way.answered().await, [Finished::Succeeded]);
    complete(shards, &moves, id).await;

    // Sent by the source, and by nobody else.
    files.assert_described(shards, file, 0).await;
    assert_eq!(files.sweep_and_work(&shards.s1).await, [""; 0]);
    let ledger = writing.stop().await;
    assert_moved(shards, files.tenant(), &ledger, "under way, online").await;
}
