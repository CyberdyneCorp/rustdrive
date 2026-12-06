//! The W1-CORE hook points over the fakes: when the pre-commit hooks run and what their
//! decisions do, and the post-commit enqueue.

mod pipeline;
mod post_commit;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::hook::GENERIC_REJECTION;
use rustdrive_domain::{EventKind, HookTrigger, Node, RunOutcome};

use super::post_commit::PostCommitJob;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode, ProblemExtra};
use crate::fakes::{FakeUnitOfWork, FakeWorld};
use crate::ports::hook_runner::NoHooksRole;
use crate::ports::{ComponentInfo, HookHost, HookRun, HookRunner, RunReport};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};
use crate::usecases::upload::{
    Chunk, CreateUpload, ReuseContent, SimpleUpload, append_chunk, create_upload, reuse_content,
    simple_upload, target_from,
};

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

fn upload(parent: rustdrive_domain::NodeId, name: &str, data: &'static [u8]) -> SimpleUpload {
    SimpleUpload {
        target: target_from(Some(parent), Some(name.into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(data))])),
    }
}

/// A runner that looks at the committed state while it runs: a transaction open at that
/// moment would hold the fake database's lock, so the look would time out. Records the
/// number of events at each run and the first bytes the run could read.
#[derive(Debug)]
pub(crate) struct Observer {
    uow: Arc<FakeUnitOfWork>,
    seen: Mutex<Vec<(usize, Option<bytes::Bytes>)>>,
}

impl Observer {
    pub(crate) fn new(world: &FakeWorld) -> Arc<Self> {
        Arc::new(Self {
            uow: world.uow.clone(),
            seen: Mutex::new(Vec::new()),
        })
    }

    /// `(events in the feed, first five bytes if the content is readable yet)` per run.
    pub(crate) fn seen(&self) -> Vec<(usize, Option<bytes::Bytes>)> {
        self.seen.lock().unwrap().clone()
    }

    /// The events in the feed at each run. Only in-memory content is readable before
    /// W2-HOOK-PIPELINE, so the other upload paths check this alone.
    pub(crate) fn events(&self) -> Vec<usize> {
        self.seen().into_iter().map(|(events, _)| events).collect()
    }
}

#[async_trait]
impl HookRunner for Observer {
    async fn validate(&self, _wasm: &[u8]) -> Result<ComponentInfo, AppError> {
        Ok(crate::ports::hook_runner::supported_component())
    }

    async fn run(&self, run: HookRun, host: &dyn HookHost) -> Result<RunReport, AppError> {
        let state = tokio::time::timeout(Duration::from_secs(2), self.uow.state())
            .await
            .expect("no transaction is open while a pre-commit hook runs");
        let events = state.events.events.len();
        drop(state);
        let head = host.read_chunk(0, 5).await.ok();
        self.seen.lock().unwrap().push((events, head));
        Ok(RunReport::no_op(run.trigger))
    }
}

/// `env`'s services with an [`Observer`] as the runner and an observed pre-commit binding.
async fn observed(env: &Env) -> (crate::Services, Arc<Observer>) {
    env.world
        .bind_hook("observer", HookTrigger::PreCommit)
        .await;
    let observer = Observer::new(&env.world);
    let mut services = env.world.services.clone();
    services.hooks = observer.clone();
    (services, observer)
}

pub(crate) async fn event_count(world: &FakeWorld) -> usize {
    world.uow.state().await.events.events.len()
}

#[tokio::test]
async fn the_pre_commit_hook_runs_before_any_transaction_or_event() {
    let env = env().await;
    let (services, observer) = observed(&env).await;
    let before = event_count(&env.world).await;

    simple_upload(&services, &env.ctx, upload(env.root.id, "a.txt", b"hello"))
        .await
        .unwrap();

    assert_eq!(observer.seen(), [(before, Some("hello".into()))]);
    let created = env.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(
        created.len(),
        1,
        "the event comes with the commit, after the hook"
    );
}

#[tokio::test]
async fn a_resumable_commit_runs_its_hook_before_any_transaction_or_event() {
    let env = env().await;
    let (services, observer) = observed(&env).await;
    let cmd = CreateUpload {
        target: target_from(Some(env.root.id), Some("a.txt".into()), None).unwrap(),
        length: 5,
        mime_type: "text/plain".into(),
    };
    let up = create_upload(&services, &env.ctx, cmd).await.unwrap();
    let before = event_count(&env.world).await;
    let chunk = Chunk {
        upload: up.id,
        offset: 0,
        len: 5,
        body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(
            b"hello",
        ))])),
    };

    let done = append_chunk(&services, &env.ctx, chunk).await.unwrap();

    assert!(done.file.is_some());
    assert_eq!(observer.events(), [before]);
    assert!(event_count(&env.world).await > before);
}

#[tokio::test]
async fn a_copy_runs_its_hook_before_any_transaction_or_event() {
    let env = env().await;
    let file = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"hello").await;
    let (services, observer) = observed(&env).await;
    let before = event_count(&env.world).await;
    let copy = ReuseContent {
        source: file.node.id,
        target: target_from(Some(env.root.id), Some("b.txt".into()), None).unwrap(),
        mime_type: None,
    };

    reuse_content(&services, &env.ctx, copy).await.unwrap();

    assert_eq!(observer.events(), [before]);
    assert!(event_count(&env.world).await > before);
}

/// Regression: without a hooks role the runner used to report an acceptance, so a bound
/// fail-closed hook let every upload through.
#[tokio::test]
async fn without_a_hooks_role_a_bound_hook_fails_closed_unless_it_fails_open() {
    let env = env().await;
    let mut binding = env.world.bind_hook("scanner", HookTrigger::PreCommit).await;
    let mut services = env.world.services.clone();
    services.hooks = Arc::new(NoHooksRole);

    let err = simple_upload(&services, &env.ctx, upload(env.root.id, "a.txt", b"x"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(err.detail(), GENERIC_REJECTION);
    assert!(env.world.uow.state().await.versions.versions.is_empty());

    binding.fail_open = true;
    env.world.store_binding(binding).await;
    simple_upload(&services, &env.ctx, upload(env.root.id, "a.txt", b"x"))
        .await
        .unwrap();
}

#[tokio::test]
async fn without_a_hooks_role_unbound_uploads_pass() {
    let env = env().await;
    let mut services = env.world.services.clone();
    services.hooks = Arc::new(NoHooksRole);

    simple_upload(&services, &env.ctx, upload(env.root.id, "a.txt", b"x"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_binding_runs_only_for_uploads_its_filter_matches() {
    let env = env().await;
    let folder = crate::usecases::tree::create_folder(
        &env.world.services,
        &env.ctx,
        crate::usecases::tree::CreateFolder {
            parent: env.root.id,
            name: "Scans".into(),
        },
    )
    .await
    .unwrap();
    let mut binding = env.world.bind_hook("scanner", HookTrigger::PreCommit).await;
    binding.filter = rustdrive_domain::HookFilter {
        folder: Some(folder.id),
        mime_types: vec!["text/*".into()],
        min_size: Some(2),
        max_size: Some(10),
    };
    env.world.store_binding(binding).await;
    env.world.hooks.reject_with("scanned");
    let s = &env.world.services;

    // Outside the folder, too small, too large: the hook is not asked.
    for (parent, name, data) in [
        (env.root.id, "a.txt", &b"hello"[..]),
        (folder.id, "b.txt", b"x"),
        (folder.id, "c.txt", b"hello world"),
    ] {
        let cmd = SimpleUpload {
            body: Box::pin(futures::stream::iter([Ok(bytes::Bytes::copy_from_slice(
                data,
            ))])),
            ..upload(parent, name, b"")
        };
        simple_upload(s, &env.ctx, cmd).await.unwrap();
    }
    assert_eq!(env.world.hooks.runs(), []);

    let err = simple_upload(s, &env.ctx, upload(folder.id, "d.txt", b"hello"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::HookRejected);
    let runs = env.world.hooks.runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].file.path, "/Scans/d.txt");
}

#[tokio::test]
async fn without_bindings_no_hook_runs() {
    let env = env().await;
    env.world.hooks.reject_with("never asked");

    upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"x").await;

    assert_eq!(env.world.hooks.runs(), []);
}

#[tokio::test]
async fn bound_hooks_run_in_priority_order_and_the_first_rejection_wins() {
    let env = env().await;
    let first = env.world.bind_hook("first", HookTrigger::PreCommit).await;
    let mut second = env.world.bind_hook("second", HookTrigger::PreCommit).await;
    second.priority = -1;
    env.world.store_binding(second.clone()).await;
    env.world.hooks.script(Ok(RunReport::rejected("too big")));

    let err = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"hello"),
    )
    .await
    .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(err.extra(), Some(&ProblemExtra::Reason("too big".into())));
    let runs = env.world.hooks.runs();
    let order: Vec<&str> = runs.iter().map(|r| r.hook.as_str()).collect();
    assert_eq!(
        order,
        ["second"],
        "priority -1 ran first and stopped the rest"
    );
    assert_ne!(first.id, second.id);
    let state = env.world.uow.state().await;
    assert!(state.versions.versions.is_empty());
}

#[tokio::test]
async fn a_failed_run_rejects_with_the_generic_reason_unless_its_binding_fails_open() {
    let env = env().await;
    let mut binding = env.world.bind_hook("flaky", HookTrigger::PreCommit).await;
    for failure in [
        Ok(RunReport::ended(RunOutcome::Trapped)),
        Err(AppError::unavailable("the hooks role is down")),
    ] {
        env.world.hooks.script(failure);
        let err = simple_upload(
            &env.world.services,
            &env.ctx,
            upload(env.root.id, "a.txt", b"hello"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::HookRejected);
        assert_eq!(err.detail(), GENERIC_REJECTION);
    }

    binding.fail_open = true;
    env.world.store_binding(binding).await;
    env.world
        .hooks
        .script(Ok(RunReport::ended(RunOutcome::Timeout)));
    simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"hello"),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_new_version_and_a_copy_are_hooked_with_the_file_they_land_in() {
    let env = env().await;
    let folder = crate::usecases::tree::create_folder(
        &env.world.services,
        &env.ctx,
        crate::usecases::tree::CreateFolder {
            parent: env.root.id,
            name: "Reports".into(),
        },
    )
    .await
    .unwrap();
    let file = upload_bytes(&env.world, &env.ctx, folder.id, "q1.txt", b"one").await;
    env.world.bind_hook("audit", HookTrigger::PreCommit).await;

    let target = target_from(None, None, Some(file.node.id)).unwrap();
    let up =
        crate::usecases::upload::testing::upload_to(&env.world, &env.ctx, target, b"two").await;
    let copy = ReuseContent {
        source: file.node.id,
        target: target_from(Some(folder.id), Some("q1 copy.txt".into()), None).unwrap(),
        mime_type: None,
    };
    let copied = reuse_content(&env.world.services, &env.ctx, copy)
        .await
        .unwrap();

    let runs = env.world.hooks.runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].file.path, "/Reports/q1.txt");
    assert_eq!(runs[0].file.node_id, file.node.id);
    assert_eq!(runs[0].file.version_id, up.version.id);
    assert_eq!(runs[1].file.path, "/Reports/q1 copy.txt");
    assert_eq!(runs[1].file.node_id, copied.node.id);
    assert_eq!(runs[1].file.size, 3);
}

#[tokio::test]
async fn a_rejected_copy_adds_no_reference() {
    let env = env().await;
    let file = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"one").await;
    env.world.bind_hook("scanner", HookTrigger::PreCommit).await;
    env.world.hooks.reject_with("no copies");
    let copy = ReuseContent {
        source: file.node.id,
        target: target_from(Some(env.root.id), Some("b.txt".into()), None).unwrap(),
        mime_type: None,
    };

    let err = reuse_content(&env.world.services, &env.ctx, copy)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    let state = env.world.uow.state().await;
    let blob = state.blobs.blobs.values().next().unwrap();
    assert_eq!(blob.refcount, 1);
}

#[tokio::test]
async fn a_post_commit_binding_enqueues_one_job_per_version() {
    let env = env().await;
    let plain = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"one").await;
    env.world
        .bind_hook("indexer", HookTrigger::PostCommit)
        .await;

    let hooked = upload_bytes(&env.world, &env.ctx, env.root.id, "b.txt", b"two").await;

    let state = env.world.uow.state().await;
    let jobs: Vec<_> = state
        .jobs
        .jobs
        .values()
        .filter(|j| j.kind == PostCommitJob::KIND)
        .collect();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].payload["version"], hooked.version.id.to_string());
    assert_eq!(jobs[0].payload["node"], hooked.node.id.to_string());
    assert_ne!(plain.version.id, hooked.version.id);
    assert_eq!(env.world.hooks.runs(), [], "post-commit runs in the job");
}
