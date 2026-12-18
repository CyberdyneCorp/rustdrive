//! Thumbnails over the fakes (tasks 3.1 to 3.3 and 3.7): the request, the `thumbnail` job, the
//! drops of a shred and of blob GC, rotation, and the purge.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rustdrive_domain::{
    BlobId, BlobState, EventKind, KekState, KekVersion, Node, NodeId, SubjectId, Thumbnail,
    ThumbnailOutcome, ThumbnailReason, ThumbnailSize, UploadLimits,
};

use super::*;
use crate::content::gc::{BlobGc, GcDeps, GcMode, GcSettings, NoHolds};
use crate::error::ErrorCode;
use crate::fakes::thumbnail_renderer::FAKE_JPEG;
use crate::fakes::{FakeThumbnailRenderer, FakeWorld};
use crate::jobs::{Backoff, Finished, JobRegistry, JobRunner, WorkerSettings};
use crate::ports::Rendering;
use crate::ports::job_queue::{Job, JobState};
use crate::usecases::keys::{KeyManager, RotationJob, ShredTarget};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n a small picture";
const OTHER_PNG: &[u8] = b"\x89PNG\r\n\x1a\n another picture";
const SIZE: ThumbnailSize = ThumbnailSize::DEFAULT;

/// Alice's drive with thumbnails on, and the fake decoder.
struct Env {
    world: FakeWorld,
    root: Node,
    renderer: Arc<FakeThumbnailRenderer>,
}

async fn env() -> Env {
    let mut world = FakeWorld::new();
    world.services.settings.thumbnails.decoder = Some(1);
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    Env {
        world,
        root,
        renderer: Arc::new(FakeThumbnailRenderer::default()),
    }
}

impl Env {
    fn s(&self) -> &Services {
        &self.world.services
    }

    async fn upload(&self, name: &str, data: &[u8]) -> Node {
        let ctx = self.world.ctx("alice");
        upload_bytes(&self.world, &ctx, self.root.id, name, data)
            .await
            .node
    }

    async fn ask_as(&self, who: &str, node: NodeId) -> Result<ThumbnailAnswer, AppError> {
        request_thumbnail(self.s(), &self.world.ctx(who), node).await
    }

    async fn ask(&self, node: NodeId) -> Result<ThumbnailAnswer, AppError> {
        self.ask_as("alice", node).await
    }

    /// The picture's bytes, asserting there is one.
    async fn picture(&self, node: NodeId) -> Bytes {
        match self.ask(node).await.unwrap() {
            ThumbnailAnswer::Ready(content) => read_thumbnail(self.s(), &content).await.unwrap(),
            ThumbnailAnswer::Pending => panic!("still pending"),
        }
    }

    fn handler(&self) -> ThumbnailJob {
        let s = self.s();
        ThumbnailJob::new(
            s.uow.clone(),
            s.blobs.clone(),
            s.keys.clone(),
            self.renderer.clone(),
            s.clock.clone(),
            s.ids.clone(),
        )
    }

    fn runner(&self) -> JobRunner {
        let mut registry = JobRegistry::new();
        registry
            .register(Arc::new(self.handler()), MAX_RUNNING)
            .unwrap();
        let s = self.s();
        JobRunner::new(
            s.uow.clone(),
            s.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: "w".into(),
                lease: Duration::from_secs(60),
                backoff: Backoff::default(),
            },
        )
    }

    /// Runs every due `thumbnail` job once; returns how each ended.
    async fn run_due(&self) -> Vec<Finished> {
        let runner = self.runner();
        let mut finished = Vec::new();
        while let Some(job) = runner.claim().await.unwrap() {
            finished.push(runner.run_claimed(&job).await.unwrap());
        }
        finished
    }

    async fn jobs(&self) -> Vec<Job> {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.into_values();
        jobs.filter(|j| j.kind == THUMBNAIL_KIND).collect()
    }

    async fn records(&self) -> Vec<Thumbnail> {
        let state = self.world.uow.state().await;
        state.thumbnails.rows.into_values().collect()
    }

    async fn blob_of(&self, node: NodeId) -> BlobId {
        let state = self.world.uow.state().await;
        let version = state.tree.nodes[&node].current_version.unwrap();
        state.versions.versions[&version].blob
    }

    async fn blob(&self, id: BlobId) -> rustdrive_domain::Blob {
        self.world.uow.state().await.blobs.blobs[&id].clone()
    }

    /// The picture of the only ready record.
    async fn the_picture(&self) -> BlobId {
        let records = self.records().await;
        assert_eq!(records.len(), 1, "{records:?}");
        records[0].blob().expect("a picture")
    }

    async fn readable(&self, id: BlobId) -> bool {
        let s = self.s();
        crate::usecases::keys::testing::read_blob(
            s.uow.as_ref(),
            &s.keys,
            &*s.blobs,
            self.world.tenant(),
            id,
        )
        .await
        .is_ok()
    }

    /// Asks for `node`'s thumbnail and runs the job it queues.
    async fn make(&self, node: NodeId) -> Bytes {
        assert!(matches!(
            self.ask(node).await.unwrap(),
            ThumbnailAnswer::Pending
        ));
        assert_eq!(self.run_due().await, [Finished::Succeeded]);
        self.picture(node).await
    }

    fn advance(&self, by: Duration) {
        self.world.clock.advance(by);
    }
}

fn no_thumbnail(answer: Result<ThumbnailAnswer, AppError>) -> bool {
    matches!(answer, Err(err) if err.is(ErrorCode::NoThumbnail))
}

// --- the request (3.1) -----------------------------------------------------------------------

#[tokio::test]
async fn a_photo_is_pending_then_ready_and_the_picture_reads_back() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    assert_eq!(env.make(photo.id).await, FAKE_JPEG);
    let records = env.records().await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].source, env.blob_of(photo.id).await);
    match env.ask(photo.id).await.unwrap() {
        ThumbnailAnswer::Ready(content) => {
            assert_eq!((content.width, content.height), (512, 384));
            assert_eq!(content.version, photo.current_version.unwrap());
            assert_eq!(content.len(), FAKE_JPEG.len() as u64);
        }
        ThumbnailAnswer::Pending => panic!("ready"),
    }
    assert_eq!(env.renderer.decodes(), 1);
}

#[tokio::test]
async fn two_requests_queue_one_job() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    for who in ["alice", "alice"] {
        let answer = env.ask_as(who, photo.id).await.unwrap();
        assert!(matches!(answer, ThumbnailAnswer::Pending));
    }
    assert_eq!(env.jobs().await.len(), 1, "one job per content");
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    assert_eq!(env.picture(photo.id).await, FAKE_JPEG);
    assert_eq!(env.renderer.decodes(), 1);
}

#[tokio::test]
async fn without_access_the_answer_is_not_found_and_the_denial_is_audited() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    let err = env.ask_as("mallory", photo.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let denials = env.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert!(denials[0].audited);
    assert_eq!(denials[0].payload["operation"], "file.download");
    assert_eq!(env.jobs().await.len(), 0, "nothing queued");
}

#[tokio::test]
async fn a_shredded_file_answers_content_destroyed() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    env.make(photo.id).await;
    shred(&env, &photo).await;
    let err = env.ask(photo.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ContentDestroyed);
}

#[tokio::test]
async fn files_that_do_not_qualify_and_a_switched_off_feature_answer_no_thumbnail() {
    let mut env = env().await;
    let archive = env.upload("notes.zip", b"PK\x03\x04").await;
    assert!(
        no_thumbnail(env.ask(archive.id).await),
        "not a picture by name"
    );
    let photo = env.upload("photo.png", PNG).await;
    env.world.services.settings.thumbnails.enabled = false;
    assert!(no_thumbnail(env.ask(photo.id).await), "off");
    env.world.services.settings.thumbnails.enabled = true;
    env.world.services.settings.thumbnails.decoder = None;
    assert!(no_thumbnail(env.ask(photo.id).await), "no decoder embedded");
    assert_eq!(env.jobs().await.len(), 0, "nothing queued");
}

#[tokio::test]
async fn a_quarantined_upload_has_no_thumbnail_until_its_scan_passes() {
    use crate::usecases::file_requests::{
        NewFileRequest, RequestUploadCmd, create_request, upload_to_request,
    };
    use base64::Engine as _;

    let env = env().await;
    let cmd = NewFileRequest {
        folder: env.root.id,
        title: "Photos".into(),
        instructions: None,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: None,
    };
    let created = create_request(env.s(), &env.world.ctx("alice"), cmd)
        .await
        .unwrap();
    let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&created.token)
        .unwrap();
    let upload = RequestUploadCmd {
        secret: secret.try_into().unwrap(),
        client_ip: None,
        name: "photo.png".into(),
        uploader_name: Some("Ann".into()),
        declared_type: None,
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(PNG))])),
        routed_to: None,
    };
    let received = upload_to_request(env.s(), None, upload).await.unwrap();
    let err = env.ask(received.node).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "quarantined");
    assert_eq!(env.jobs().await.len(), 0, "no job while quarantined");

    let s = env.s();
    let scanner = Arc::new(crate::fakes::FakeVirusScan::default());
    let scan = crate::usecases::virus_scan::VirusScanJob::new(
        s.uow.clone(),
        s.blobs.clone(),
        s.keys.clone(),
        scanner,
    );
    let state = env.world.uow.state().await;
    let queued = state
        .jobs
        .jobs
        .into_values()
        .filter(|j| j.kind == "virus_scan");
    for job in queued.collect::<Vec<_>>() {
        crate::jobs::JobHandler::run(&scan, &job).await.unwrap();
    }
    assert_eq!(env.make(received.node).await, FAKE_JPEG, "released");
}

// --- the job (3.2) ---------------------------------------------------------------------------

#[tokio::test]
async fn a_refusal_is_recorded_once_and_never_decoded_again_by_the_same_decoder() {
    let env = env().await;
    let damaged = env.upload("broken.png", PNG).await;
    env.renderer
        .script(Ok(Rendering::Refused(ThumbnailReason::Damaged)));
    assert!(matches!(
        env.ask(damaged.id).await.unwrap(),
        ThumbnailAnswer::Pending
    ));
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    for _ in 0..10 {
        assert!(no_thumbnail(env.ask(damaged.id).await));
    }
    assert_eq!(env.run_due().await.len(), 0, "nothing queued");
    assert_eq!(env.renderer.decodes(), 1, "decoded once");
    let records = env.records().await;
    assert_eq!(
        records[0].outcome,
        ThumbnailOutcome::Refused {
            reason: ThumbnailReason::Damaged
        }
    );

    // A job queued anyway (a requeue) does not decode it again.
    let job = thumbnail_job(
        rustdrive_domain::JobId::from_uuid(env.s().ids.next()),
        env.world.tenant(),
        records[0].source,
        SIZE,
        env.s().clock.now(),
    );
    enqueue(&env, &job).await;
    assert_eq!(env.run_due().await, [Finished::Succeeded]);
    assert_eq!(env.renderer.decodes(), 1);

    // A newer decoder tries again.
    let mut env = env;
    env.renderer.set_version(2);
    env.world.services.settings.thumbnails.decoder = Some(2);
    assert_eq!(env.make(damaged.id).await, FAKE_JPEG);
    assert_eq!(env.renderer.decodes(), 2);
}

async fn enqueue(env: &Env, job: &crate::ports::job_queue::NewJob) {
    let mut tx = env.s().uow.begin().await.unwrap();
    tx.jobs().enqueue(job).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn every_refusal_of_the_file_is_recorded_with_its_reason() {
    for reason in ThumbnailReason::ALL
        .iter()
        .copied()
        .filter(|r| r.is_the_files_fault())
    {
        let env = env().await;
        let photo = env.upload("photo.png", PNG).await;
        env.renderer.script(Ok(Rendering::Refused(reason)));
        env.ask(photo.id).await.unwrap();
        assert_eq!(env.run_due().await, [Finished::Succeeded], "{reason}");
        let records = env.records().await;
        assert_eq!(records[0].outcome, ThumbnailOutcome::Refused { reason });
        assert!(no_thumbnail(env.ask(photo.id).await), "{reason}");
        assert_eq!(env.blobs_count().await, 1, "{reason}: no picture blob");
    }
}

impl Env {
    async fn blobs_count(&self) -> usize {
        self.world.uow.state().await.blobs.blobs.len()
    }
}

/// TH5: a timeout and a failure that is not the file's get three attempts; the last decodes
/// nothing and records the failure, which may be tried again after an hour.
#[tokio::test]
async fn a_timeout_is_retried_then_recorded_and_tried_again_after_an_hour() {
    let env = env().await;
    let slow = env.upload("slow.png", PNG).await;
    for _ in 0..2 {
        env.renderer
            .script(Ok(Rendering::Refused(ThumbnailReason::Timeout)));
    }
    env.ask(slow.id).await.unwrap();
    let mut outcomes = Vec::new();
    for _ in 0..3 {
        outcomes.extend(env.run_due().await);
        env.advance(Duration::from_mins(10));
    }
    assert!(
        matches!(
            outcomes[..],
            [
                Finished::Retrying(_),
                Finished::Retrying(_),
                Finished::Succeeded
            ]
        ),
        "{outcomes:?}"
    );
    assert_eq!(
        env.renderer.decodes(),
        2,
        "the last attempt decodes nothing"
    );
    let records = env.records().await;
    assert!(matches!(
        records[0].outcome,
        ThumbnailOutcome::Failed {
            reason: ThumbnailReason::Timeout,
            ..
        }
    ));
    assert!(no_thumbnail(env.ask(slow.id).await), "within the hour");
    env.advance(Duration::from_hours(1));
    assert_eq!(env.make(slow.id).await, FAKE_JPEG, "after the hour");
}

#[tokio::test]
async fn a_failure_that_is_not_the_files_is_recorded_as_error_on_the_last_attempt() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    for _ in 0..2 {
        env.renderer
            .script(Err(AppError::unavailable("the sandbox did not start")));
    }
    env.ask(photo.id).await.unwrap();
    for _ in 0..3 {
        env.run_due().await;
        env.advance(Duration::from_mins(10));
    }
    let records = env.records().await;
    assert!(matches!(
        records[0].outcome,
        ThumbnailOutcome::Failed {
            reason: ThumbnailReason::Error,
            ..
        }
    ));
    assert_eq!(env.blobs_count().await, 1, "no picture stored");
}

#[tokio::test]
async fn copies_and_identical_uploads_share_one_thumbnail() {
    use crate::usecases::tree::{CopyNode, copy_node};

    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    env.make(photo.id).await;
    let cmd = CopyNode {
        source: photo.id,
        parent: None,
        name: Some("copy.png".into()),
    };
    let copy = copy_node(env.s(), &env.world.ctx("alice"), cmd)
        .await
        .unwrap();
    let twin = env.upload("twin.png", PNG).await;
    for node in [copy.node.id, twin.id] {
        assert_eq!(env.picture(node).await, FAKE_JPEG, "served at once");
    }
    assert_eq!(env.renderer.decodes(), 1);
    assert!(env.jobs().await.len() == 1, "no other job");
    let other = env.upload("other.png", OTHER_PNG).await;
    env.make(other.id).await;
    assert_eq!(
        env.records().await.len(),
        2,
        "another content, another thumbnail"
    );
}

#[tokio::test]
async fn a_picture_is_its_own_blob_without_locator_and_charged_to_nobody() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    let usage_before = env.world.uow.state().await.usage;
    env.make(photo.id).await;
    let picture = env.blob(env.the_picture().await).await;
    assert_eq!(picture.locator, None);
    assert!(picture.confidential);
    assert_eq!(picture.refcount, 1);
    assert_eq!(picture.state, BlobState::Active);
    assert_ne!(
        picture.object_key,
        env.blob(env.blob_of(photo.id).await).await.object_key
    );
    let usage_after = env.world.uow.state().await.usage;
    assert_eq!(
        format!("{usage_before:?}"),
        format!("{usage_after:?}"),
        "TH11"
    );
}

#[tokio::test]
async fn a_confidential_folders_photo_gets_a_thumbnail_without_locator() {
    let env = env().await;
    let ctx = env.world.ctx("alice");
    let cmd = crate::usecases::tree::CreateFolder {
        parent: env.root.id,
        name: "secret".into(),
    };
    let folder = crate::usecases::tree::create_folder(env.s(), &ctx, cmd)
        .await
        .unwrap();
    {
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        state.tree.nodes.get_mut(&folder.id).unwrap().confidential = true;
    }
    let photo = upload_bytes(&env.world, &ctx, folder.id, "photo.png", PNG)
        .await
        .node;
    let source = env.blob(env.blob_of(photo.id).await).await;
    assert_eq!(source.locator, None, "confidential content");
    env.make(photo.id).await;
    let picture = env.blob(env.the_picture().await).await;
    assert_eq!(picture.locator, None);
}

#[tokio::test]
async fn old_succeeded_jobs_are_deleted_by_a_later_commit() {
    let env = env().await;
    let first = env.upload("a.png", PNG).await;
    env.make(first.id).await;
    assert_eq!(env.jobs().await.len(), 1);
    env.advance(Duration::from_hours(25));
    let second = env.upload("b.png", OTHER_PNG).await;
    env.make(second.id).await;
    let jobs = env.jobs().await;
    assert_eq!(jobs.len(), 1, "the day-old job is gone: {jobs:?}");
    assert_eq!(jobs[0].state, JobState::Succeeded);
}

/// TH8: a blob shred or a tenant shred between the decode and the commit leaves no picture
/// (after a tenant shred the picture would be wrapped by the fresh KEK).
#[tokio::test]
async fn a_picture_whose_source_was_shredded_during_the_decode_is_not_kept() {
    for tenant_wide in [false, true] {
        let env = env().await;
        let photo = env.upload("photo.png", PNG).await;
        env.ask(photo.id).await.unwrap();
        let objects = env.world.blobs.keys().len();
        let s = env.s();
        let tenant = env.world.tenant();
        let target = if tenant_wide {
            ShredTarget::Tenant { confirm: tenant }
        } else {
            ShredTarget::Blob {
                version: photo.current_version.unwrap(),
            }
        };
        let racing = ShredDuringDecode {
            services: s.clone(),
            tenant,
            target,
        };
        let handler = ThumbnailJob::new(
            s.uow.clone(),
            s.blobs.clone(),
            s.keys.clone(),
            Arc::new(racing),
            s.clock.clone(),
            s.ids.clone(),
        );
        let job = env.jobs().await.remove(0);
        crate::jobs::JobHandler::run(&handler, &job).await.unwrap();
        assert_eq!(env.records().await.len(), 0, "{target:?}: nothing recorded");
        let left = env.world.blobs.keys().len();
        assert_eq!(
            left, objects,
            "{target:?}: the picture's object was removed"
        );
        let err = env.ask(photo.id).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ContentDestroyed);
    }
}

/// Decodes like the fake, then shreds `target` before the job commits.
#[derive(Debug)]
struct ShredDuringDecode {
    services: Services,
    tenant: rustdrive_domain::TenantId,
    target: ShredTarget,
}

#[async_trait::async_trait]
impl crate::ports::ThumbnailRenderer for ShredDuringDecode {
    fn decoder_version(&self) -> u32 {
        1
    }

    async fn render(
        &self,
        source: crate::ports::blob_store::ByteStream,
        len: u64,
        size: ThumbnailSize,
    ) -> Result<Rendering, AppError> {
        let rendered = FakeThumbnailRenderer::default()
            .render(source, len, size)
            .await;
        let manager = KeyManager::from_services(&self.services);
        manager
            .shred(self.tenant, &SubjectId::new("keys"), self.target)
            .await?;
        rendered
    }
}

async fn shred(env: &Env, photo: &Node) {
    let manager = KeyManager::from_services(env.s());
    let version = photo.current_version.unwrap();
    manager
        .shred(
            env.world.tenant(),
            &SubjectId::new("keys"),
            ShredTarget::Blob { version },
        )
        .await
        .unwrap();
}

// --- dropping (3.3) --------------------------------------------------------------------------

#[tokio::test]
async fn a_shred_drops_the_record_and_destroys_the_pictures_key() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    env.make(photo.id).await;
    let picture = env.the_picture().await;
    assert!(env.readable(picture).await);
    shred(&env, &photo).await;
    assert_eq!(env.records().await.len(), 0, "no record");
    let blob = env.blob(picture).await;
    assert_eq!(blob.state, BlobState::Destroyed);
    assert_eq!((blob.wrapped_dek, blob.refcount), (None, 0));
    assert!(!env.readable(picture).await, "no readable key");
}

#[tokio::test]
async fn blob_gc_drops_the_thumbnail_of_the_content_it_collects_and_then_the_picture() {
    use crate::usecases::tree::delete_node;

    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    env.make(photo.id).await;
    let (source, picture) = (env.blob_of(photo.id).await, env.the_picture().await);
    delete_node(env.s(), &env.world.ctx("alice"), photo.id)
        .await
        .unwrap();
    let deps = GcDeps {
        uow: env.s().uow.clone(),
        store: env.s().blobs.clone(),
        clock: env.s().clock.clone(),
        holds: Arc::new(NoHolds),
        settings: GcSettings {
            mode: GcMode::Enforce,
            ..GcSettings::default()
        },
    };
    env.advance(Duration::from_hours(24 * 8));
    BlobGc::new(deps.clone()).run_once().await.unwrap();
    let state = env.world.uow.state().await;
    assert!(
        !state.blobs.blobs.contains_key(&source),
        "the source is collected"
    );
    assert_eq!(state.thumbnails.rows.len(), 0, "no record");
    let left = &state.blobs.blobs[&picture];
    assert_eq!((left.state, left.refcount), (BlobState::Destroyed, 0));
    assert!(!env.readable(picture).await, "no readable key");
    env.advance(Duration::from_hours(24 * 8));
    BlobGc::new(deps).run_once().await.unwrap();
    let state = env.world.uow.state().await;
    assert_eq!(
        state.blobs.blobs.len(),
        0,
        "the picture's row and object go after the grace"
    );
    assert_eq!(env.world.blobs.keys().len(), 0);
}

#[tokio::test]
async fn rotation_re_wraps_the_pictures_key() {
    let env = env().await;
    let photo = env.upload("photo.png", PNG).await;
    env.make(photo.id).await;
    let picture = env.the_picture().await;
    let manager = KeyManager::from_services(env.s());
    manager
        .start_rotation(env.world.tenant(), &SubjectId::new("keys"))
        .await
        .unwrap();
    let mut registry = JobRegistry::new();
    let rotate = RotationJob::new(KeyManager::from_services(env.s()));
    registry.register(Arc::new(rotate), 1).unwrap();
    let s = env.s();
    let runner = JobRunner::new(
        s.uow.clone(),
        s.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "w".into(),
            lease: Duration::from_secs(60),
            backoff: Backoff::default(),
        },
    );
    while let Some(job) = runner.claim().await.unwrap() {
        assert_eq!(runner.run_claimed(&job).await.unwrap(), Finished::Succeeded);
    }
    assert_eq!(env.blob(picture).await.kek_version, KekVersion(2));
    {
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        let old = state
            .tenants
            .keks
            .get_mut(&(env.world.tenant(), KekVersion::FIRST))
            .unwrap();
        old.state = KekState::Destroyed;
    }
    s.keys.invalidate(env.world.tenant());
    assert_eq!(
        env.picture(photo.id).await,
        FAKE_JPEG,
        "readable under the new KEK"
    );
}

// --- the purge (3.7) -------------------------------------------------------------------------

#[tokio::test]
async fn a_purge_drops_every_thumbnail_in_batches_audited_and_a_later_view_makes_it_again() {
    let env = env().await;
    let mut photos = Vec::new();
    for (n, data) in [
        &b"\x89PNG\r\n\x1a\n 1"[..],
        b"\x89PNG\r\n\x1a\n 2",
        b"\x89PNG\r\n\x1a\n 3",
    ]
    .into_iter()
    .enumerate()
    {
        let photo = env.upload(&format!("{n}.png"), data).await;
        env.make(photo.id).await;
        photos.push(photo);
    }
    let refused = env.upload("broken.png", b"not a picture").await;
    env.ask(refused.id).await.unwrap();
    env.run_due().await;
    assert_eq!(env.records().await.len(), 4);
    let pictures: Vec<BlobId> = env
        .records()
        .await
        .iter()
        .filter_map(Thumbnail::blob)
        .collect();

    let operator = SubjectId::new("operator:cli");
    let tenant = env.world.tenant();
    let report = purge_thumbnails(env.s().uow.as_ref(), tenant, &operator, 3)
        .await
        .unwrap();
    assert_eq!(
        report,
        PurgeReport {
            records: 4,
            pictures: 3,
            batches: 2
        }
    );
    assert_eq!(env.records().await.len(), 0);
    for picture in pictures {
        assert!(!env.readable(picture).await);
    }
    let events = env.world.uow.events_of(EventKind::ThumbnailsPurged).await;
    assert_eq!(events.len(), 2, "one per batch");
    assert!(
        events
            .iter()
            .all(|e| e.audited && e.actor.as_ref() == Some(&operator))
    );
    let total: u64 = events
        .iter()
        .map(|e| e.payload["records"].as_u64().unwrap())
        .sum();
    assert_eq!(total, 4);
    for photo in &photos {
        let contents = env.blob_of(photo.id).await;
        assert!(env.readable(contents).await, "the content stays");
    }
    assert_eq!(env.make(photos[0].id).await, FAKE_JPEG, "made again");
}

#[tokio::test]
async fn an_interrupted_purge_is_finished_by_the_next_run() {
    let env = env().await;
    for (n, data) in [&b"\x89PNG\r\n\x1a\n 1"[..], b"\x89PNG\r\n\x1a\n 2"]
        .into_iter()
        .enumerate()
    {
        let photo = env.upload(&format!("{n}.png"), data).await;
        env.make(photo.id).await;
    }
    let operator = SubjectId::new("operator:cli");
    let tenant = env.world.tenant();
    env.world.uow.fail_commit_number(2);
    let interrupted = purge_thumbnails(env.s().uow.as_ref(), tenant, &operator, 1).await;
    assert!(interrupted.is_err());
    assert_eq!(env.records().await.len(), 1, "the first batch stays done");
    let resumed = purge_thumbnails(env.s().uow.as_ref(), tenant, &operator, 1)
        .await
        .unwrap();
    assert_eq!(resumed.records, 1);
    assert_eq!(env.records().await.len(), 0);
    let nothing = purge_thumbnails(env.s().uow.as_ref(), tenant, &operator, 1)
        .await
        .unwrap();
    assert_eq!(
        nothing,
        PurgeReport {
            records: 0,
            pictures: 0,
            batches: 1
        }
    );
    let events = env.world.uow.events_of(EventKind::ThumbnailsPurged).await;
    assert_eq!(events.len(), 3, "each committed batch, and the empty run");
}
