//! The W1-CORE hook points over the fakes: when the pre-commit hooks run and what their
//! decisions do, and the post-commit enqueue.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::hook::GENERIC_REJECTION;
use rustdrive_domain::{EventKind, HookTrigger, Node, RunOutcome};

use super::post_commit::PostCommitJob;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode, ProblemExtra};
use crate::fakes::{FakeUnitOfWork, FakeWorld};
use crate::ports::{ComponentInfo, HookHost, HookRun, HookRunner, RunReport};
use crate::usecases::upload::target_from;
use crate::usecases::upload::testing::{provision_keys, upload_bytes};
use crate::usecases::upload::{ReuseContent, SimpleUpload, reuse_content, simple_upload};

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
/// moment would hold the fake database's lock, so the look would time out.
#[derive(Debug)]
struct Observer {
    uow: Arc<FakeUnitOfWork>,
    events_seen: Mutex<Vec<usize>>,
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
        self.events_seen.lock().unwrap().push(events);
        assert_eq!(host.read_chunk(0, 5).await.unwrap(), "hello");
        Ok(RunReport::no_op(run.trigger))
    }
}

#[tokio::test]
async fn the_pre_commit_hook_runs_before_any_transaction_or_event() {
    let env = env().await;
    env.world
        .bind_hook("observer", HookTrigger::PreCommit)
        .await;
    let observer = Arc::new(Observer {
        uow: env.world.uow.clone(),
        events_seen: Mutex::new(Vec::new()),
    });
    let mut services = env.world.services.clone();
    services.hooks = observer.clone();
    let before = env.world.uow.state().await.events.events.len();

    simple_upload(&services, &env.ctx, upload(env.root.id, "a.txt", b"hello"))
        .await
        .unwrap();

    assert_eq!(*observer.events_seen.lock().unwrap(), vec![before]);
    let created = env.world.uow.events_of(EventKind::FileCreated).await;
    assert_eq!(
        created.len(),
        1,
        "the event comes with the commit, after the hook"
    );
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
    let mut state = env.world.uow.shared_state().lock_owned().await;
    state
        .hook_bindings
        .bindings
        .insert((second.tenant, second.id), second.clone());
    drop(state);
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
    let mut state = env.world.uow.shared_state().lock_owned().await;
    state
        .hook_bindings
        .bindings
        .insert((binding.tenant, binding.id), binding);
    drop(state);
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
