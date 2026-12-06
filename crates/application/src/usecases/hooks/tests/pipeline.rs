//! The pre-commit pipeline (task 5.3): what a rejection leaves behind, run records and
//! `hook.failed`, fail-open, the writes accepted hooks commit with the version, and what a run
//! reads on every upload path.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::hook::GENERIC_REJECTION;
use rustdrive_domain::{
    EventKind, HookTrigger, Label, LabelColor, LabelId, LabelName, Namespace, NodeId, RunOutcome,
    SubjectId,
};
use serde_json::{Map, Value, json};

use super::{Env, env, upload};
use crate::error::{AppError, ErrorCode, ProblemExtra};
use crate::fakes::FakeWorld;
use crate::ports::{AnnotationWrite, ComponentInfo, HookHost, HookRun, HookRunner, RunReport};
use crate::usecases::upload::testing::upload_bytes;
use crate::usecases::upload::{
    Chunk, CreateUpload, ReuseContent, append_chunk, create_upload, reuse_content, simple_upload,
    target_from,
};

/// An accepting report that asks for `metadata` and `labels`.
pub(super) fn accepting(trigger: HookTrigger, metadata: Value, labels: &[&str]) -> RunReport {
    let Value::Object(map) = metadata else {
        panic!("metadata is an object");
    };
    RunReport {
        metadata: Some(map),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        ..RunReport::no_op(trigger)
    }
}

/// Seeds catalog label `name`.
pub(super) async fn seed_label(world: &FakeWorld, name: &str) -> LabelId {
    let id = LabelId::from_uuid(crate::ports::IdGen::next(&*world.ids));
    let label = Label {
        id,
        tenant: world.tenant(),
        name: LabelName::parse(name).unwrap(),
        color: LabelColor::parse("#336699").unwrap(),
        created_by: SubjectId::new("alice"),
        created_at: rustdrive_domain::Timestamp::UNIX_EPOCH,
    };
    let shared = world.uow.shared_state();
    let mut state = shared.lock().await;
    state.labels.labels.insert((world.tenant(), id), label);
    drop(state);
    id
}

/// The document of namespace `hook.<hook>` on `node`.
pub(super) async fn hook_doc(
    world: &FakeWorld,
    node: NodeId,
    hook: &str,
) -> Option<Map<String, Value>> {
    let namespace = Namespace::parse(format!("hook.{hook}")).unwrap();
    let state = world.uow.state().await;
    let entry = state
        .metadata
        .docs
        .get(&(world.tenant(), node, namespace))?;
    assert_eq!(entry.updated_by, SubjectId::new(format!("hook:{hook}")));
    Some(entry.doc.as_map().clone())
}

fn names_in(world_state: &crate::fakes::FakeState, parent: NodeId) -> Vec<String> {
    world_state
        .tree
        .nodes
        .values()
        .filter(|n| n.parent == Some(parent))
        .map(|n| n.name.to_string())
        .collect()
}

#[tokio::test]
async fn a_rejecting_hook_blocks_the_commit_and_records_why() {
    let env = env().await;
    let binding = env.world.bind_hook("no_exe", HookTrigger::PreCommit).await;
    env.world
        .hooks
        .script(Ok(RunReport::rejected("executables are not allowed\u{7}")));

    let err = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "setup.exe", b"MZ"),
    )
    .await
    .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(
        err.extra(),
        Some(&ProblemExtra::Reason("executables are not allowed".into()))
    );
    let state = env.world.uow.state().await;
    assert!(names_in(&state, env.root.id).is_empty(), "no listing entry");
    drop(state);
    for kind in [EventKind::FileCreated, EventKind::VersionCreated] {
        assert!(env.world.uow.events_of(kind).await.is_empty(), "{kind:?}");
    }
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].node, Some(env.root.id), "the target folder");
    assert_eq!(failed[0].actor, None);
    let fields = &failed[0].payload;
    assert_eq!(fields["name"], "setup.exe");
    assert_eq!(fields["outcome"], "rejected");
    assert_eq!(fields["reason"], "executables are not allowed");
    assert_eq!(fields["trigger"], "pre_commit");
    assert_eq!(fields["binding"], binding.id.to_string());
    assert_eq!(fields["version"], 1);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, RunOutcome::Rejected);
    assert_eq!(runs[0].binding, Some(binding.id));
    assert_eq!(runs[0].trigger, HookTrigger::PreCommit);
    assert_eq!(
        (runs[0].node, runs[0].version),
        (None, None),
        "never existed"
    );
    assert_eq!(
        runs[0].reason.as_deref(),
        Some("executables are not allowed")
    );
}

#[tokio::test]
async fn a_rejected_new_version_names_the_file_and_keeps_its_current_version() {
    let env = env().await;
    let file = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"one").await;
    env.world.bind_hook("guard", HookTrigger::PreCommit).await;
    env.world.hooks.reject_with("frozen");
    let target = target_from(None, None, Some(file.node.id)).unwrap();
    let cmd = crate::usecases::upload::SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"two"))])),
    };

    let err = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    assert_eq!(failed[0].node, Some(file.node.id));
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!((runs[0].node, runs[0].version), (Some(file.node.id), None));
    let state = env.world.uow.state().await;
    assert_eq!(state.versions.versions.len(), 1);
}

#[tokio::test]
async fn a_hook_past_its_budget_rejects_with_the_generic_reason_and_records_the_timeout() {
    let env = env().await;
    env.world.bind_hook("slow", HookTrigger::PreCommit).await;
    env.world.hooks.script(Ok(RunReport {
        error: Some("epoch deadline".into()),
        ..RunReport::ended(RunOutcome::Timeout)
    }));

    let err = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"hello"),
    )
    .await
    .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(err.detail(), GENERIC_REJECTION);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Timeout);
    assert_eq!(runs[0].error.as_deref(), Some("epoch deadline"));
    assert_eq!(runs[0].reason, None);
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    assert_eq!(failed[0].payload["outcome"], "timeout");
    assert!(
        !failed[0].payload.contains_key("reason"),
        "errors stay in the run record"
    );
}

#[tokio::test]
async fn the_budget_given_to_a_pre_commit_run_is_the_pre_commit_budget() {
    let env = env().await;
    env.world.bind_hook("timed", HookTrigger::PreCommit).await;
    let budgets = Arc::new(Budgets::default());
    let mut services = env.world.services.clone();
    services.hooks = budgets.clone();

    simple_upload(&services, &env.ctx, upload(env.root.id, "a.txt", b"x"))
        .await
        .unwrap();

    let seen = budgets.0.lock().unwrap().clone();
    assert_eq!(seen, [std::time::Duration::from_secs(2)]);
}

#[derive(Debug, Default)]
struct Budgets(Mutex<Vec<std::time::Duration>>);

#[async_trait]
impl HookRunner for Budgets {
    async fn validate(&self, _: &[u8]) -> Result<ComponentInfo, AppError> {
        Ok(crate::ports::hook_runner::supported_component())
    }
    async fn run(&self, run: HookRun, _: &dyn HookHost) -> Result<RunReport, AppError> {
        self.0.lock().unwrap().push(run.limits.budget);
        Ok(RunReport::no_op(run.trigger))
    }
}

#[tokio::test]
async fn a_fail_open_binding_lets_a_failed_run_through_but_records_it() {
    let env = env().await;
    let mut binding = env.world.bind_hook("flaky", HookTrigger::PreCommit).await;
    binding.fail_open = true;
    env.world.store_binding(binding).await;
    env.world
        .hooks
        .script(Ok(RunReport::ended(RunOutcome::Crashed)));

    let up = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"hello"),
    )
    .await
    .unwrap();

    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Crashed);
    assert_eq!(runs[0].node, Some(up.node.id), "the file exists");
    assert_eq!(runs[0].version, Some(up.version.id));
    assert_eq!(
        env.world.uow.events_of(EventKind::HookFailed).await.len(),
        1
    );
    assert_eq!(
        env.world.uow.events_of(EventKind::FileCreated).await.len(),
        1
    );
}

#[tokio::test]
async fn accepted_runs_name_the_pre_allocated_file_ids_without_an_event() {
    let env = env().await;
    env.world.bind_hook("first", HookTrigger::PreCommit).await;
    env.world.bind_hook("second", HookTrigger::PreCommit).await;

    let up = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"hello").await;

    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|r| r.outcome == RunOutcome::Accepted
        && r.node == Some(up.node.id)
        && r.version == Some(up.version.id)));
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    let completed = env.world.uow.events_of(EventKind::HookCompleted).await;
    assert_eq!((failed.len(), completed.len()), (0, 0));
}

#[tokio::test]
async fn priority_decides_which_hooks_run_and_get_records() {
    let env = env().await;
    let mut late = env.world.bind_hook("late", HookTrigger::PreCommit).await;
    late.priority = 10;
    env.world.store_binding(late).await;
    let early = env.world.bind_hook("early", HookTrigger::PreCommit).await;
    env.world.hooks.script(Ok(RunReport::rejected("stop")));

    simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"x"),
    )
    .await
    .unwrap_err();

    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs.len(), 1, "the later hook never ran");
    assert_eq!(runs[0].binding, Some(early.id));
}

#[tokio::test]
async fn a_binding_scoped_to_a_folder_skips_uploads_into_a_sibling_folder() {
    let env = env().await;
    let folder = |name: &str| crate::usecases::tree::CreateFolder {
        parent: env.root.id,
        name: name.into(),
    };
    let tree = |cmd| crate::usecases::tree::create_folder(&env.world.services, &env.ctx, cmd);
    let a = tree(folder("a")).await.unwrap();
    let b = tree(folder("b")).await.unwrap();
    let nested = crate::usecases::tree::CreateFolder {
        parent: a.id,
        name: "deep".into(),
    };
    let deep = tree(nested).await.unwrap();
    let mut binding = env.world.bind_hook("only_a", HookTrigger::PreCommit).await;
    binding.filter.folder = Some(a.id);
    env.world.store_binding(binding).await;

    upload_bytes(&env.world, &env.ctx, b.id, "x.txt", b"x").await;
    assert!(
        env.world.hooks.runs().is_empty(),
        "b is outside a's subtree"
    );

    upload_bytes(&env.world, &env.ctx, deep.id, "y.txt", b"y").await;
    let runs = env.world.hooks.runs();
    assert_eq!(runs.len(), 1, "a's subtree, through the folder's ancestors");
    assert_eq!(runs[0].file.path, "/a/deep/y.txt");
}

#[tokio::test]
async fn a_post_commit_outcome_does_not_accept_an_upload() {
    let env = env().await;
    env.world
        .bind_hook("confused", HookTrigger::PreCommit)
        .await;
    env.world
        .hooks
        .script(Ok(RunReport::no_op(HookTrigger::PostCommit)));

    let err = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"x"),
    )
    .await
    .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    assert_eq!(err.detail(), GENERIC_REJECTION);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Failed);
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    assert_eq!(failed[0].payload["outcome"], "failed");
}

#[tokio::test]
async fn accepted_metadata_and_labels_are_committed_with_the_version() {
    let env = env().await;
    let label = seed_label(&env.world, "scanned").await;
    env.world
        .bind_hook("classifier", HookTrigger::PreCommit)
        .await;
    let mut report = accepting(
        HookTrigger::PreCommit,
        json!({ "kind": "invoice", "pages": 3 }),
        &["scanned"],
    );
    report.annotations = vec![AnnotationWrite {
        anchor: json!({ "type": "text_range", "start": 0, "end": 4 }),
        body: json!({ "note": "total here" }),
    }];
    env.world.hooks.script(Ok(report));

    let up = upload_bytes(&env.world, &env.ctx, env.root.id, "a.pdf", b"%PDF").await;

    let doc = hook_doc(&env.world, up.node.id, "classifier")
        .await
        .unwrap();
    assert_eq!(Value::Object(doc), json!({ "kind": "invoice", "pages": 3 }));
    let state = env.world.uow.state().await;
    assert!(
        state
            .labels
            .on_nodes
            .contains(&(env.world.tenant(), up.node.id, label))
    );
    let annotation = state.annotations.annotations.values().next().unwrap();
    assert_eq!(annotation.version, up.version.id);
    assert_eq!(annotation.author, SubjectId::new("hook:classifier"));
    drop(state);
    let kinds: Vec<EventKind> = env
        .world
        .uow
        .state()
        .await
        .events
        .events
        .iter()
        .map(|e| e.kind)
        .filter(|k| {
            matches!(
                k,
                EventKind::MetadataUpdated | EventKind::AnnotationCreated | EventKind::FileCreated
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            EventKind::MetadataUpdated,
            EventKind::MetadataUpdated,
            EventKind::AnnotationCreated,
            EventKind::FileCreated,
        ],
        "the writes, then the file, in one commit"
    );
}

#[tokio::test]
async fn writes_a_hook_could_not_make_fail_the_run() {
    let env = env().await;
    let mut binding = env.world.bind_hook("tagger", HookTrigger::PreCommit).await;
    let unknown_label = accepting(HookTrigger::PreCommit, json!({ "a": 1 }), &["nope"]);
    env.world.hooks.script(Ok(unknown_label));

    let err = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"x"),
    )
    .await
    .unwrap_err();

    assert_eq!(err.detail(), GENERIC_REJECTION);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Failed);
    assert!(runs[0].error.as_deref().unwrap().contains("nope"));

    binding.fail_open = true;
    env.world.store_binding(binding).await;
    let huge = "x".repeat(70 * 1024);
    env.world.hooks.script(Ok(accepting(
        HookTrigger::PreCommit,
        json!({ "a": huge }),
        &[],
    )));
    let up = upload_bytes(&env.world, &env.ctx, env.root.id, "b.txt", b"x").await;
    assert_eq!(
        hook_doc(&env.world, up.node.id, "tagger").await,
        None,
        "nothing written"
    );
}

#[tokio::test]
async fn a_malformed_annotation_fails_the_run() {
    let env = env().await;
    env.world.bind_hook("noter", HookTrigger::PreCommit).await;
    env.world.hooks.script(Ok(RunReport {
        annotations: vec![AnnotationWrite {
            anchor: json!({ "type": "nowhere" }),
            body: json!({}),
        }],
        ..RunReport::no_op(HookTrigger::PreCommit)
    }));

    let err = simple_upload(
        &env.world.services,
        &env.ctx,
        upload(env.root.id, "a.txt", b"x"),
    )
    .await
    .unwrap_err();

    assert_eq!(err.code(), ErrorCode::HookRejected);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert!(
        runs[0]
            .error
            .as_deref()
            .unwrap()
            .starts_with("add-annotation")
    );
}

/// A runner that reads the whole upload and one metadata document.
#[derive(Debug)]
pub(super) struct Reader {
    namespace: &'static str,
    pub seen: Mutex<Vec<(Bytes, Option<String>)>>,
}

impl Reader {
    pub(super) fn new(namespace: &'static str) -> Arc<Self> {
        Arc::new(Self {
            namespace,
            seen: Mutex::new(Vec::new()),
        })
    }

    pub(super) fn seen(&self) -> Vec<(Bytes, Option<String>)> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl HookRunner for Reader {
    async fn validate(&self, _: &[u8]) -> Result<ComponentInfo, AppError> {
        Ok(crate::ports::hook_runner::supported_component())
    }

    async fn run(&self, run: HookRun, host: &dyn HookHost) -> Result<RunReport, AppError> {
        let mut data = Vec::new();
        loop {
            let chunk = host
                .read_chunk(data.len() as u64, 7)
                .await
                .expect("readable");
            if chunk.is_empty() {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        let doc = host.get_metadata(self.namespace).await.expect("readable");
        self.seen.lock().unwrap().push((data.into(), doc));
        Ok(RunReport::no_op(run.trigger))
    }
}

async fn reading(env: &Env) -> (crate::Services, Arc<Reader>) {
    env.world.bind_hook("reader", HookTrigger::PreCommit).await;
    let reader = Reader::new("legal.contract");
    let mut services = env.world.services.clone();
    services.hooks = reader.clone();
    (services, reader)
}

#[tokio::test]
async fn a_resumable_upload_is_read_decrypted_from_its_staged_object() {
    let env = env().await;
    let (services, reader) = reading(&env).await;
    let data = b"staged and encrypted content";
    let cmd = CreateUpload {
        target: target_from(Some(env.root.id), Some("a.txt".into()), None).unwrap(),
        length: data.len() as u64,
        mime_type: "text/plain".into(),
    };
    let up = create_upload(&services, &env.ctx, cmd).await.unwrap();
    let chunk = Chunk {
        upload: up.id,
        offset: 0,
        len: data.len() as u64,
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
    };

    append_chunk(&services, &env.ctx, chunk).await.unwrap();

    assert_eq!(reader.seen(), [(Bytes::from_static(data), None)]);
}

#[tokio::test]
async fn a_copy_is_read_decrypted_from_its_source_blob() {
    let env = env().await;
    let file = upload_bytes(
        &env.world,
        &env.ctx,
        env.root.id,
        "a.txt",
        b"stored content",
    )
    .await;
    let (services, reader) = reading(&env).await;
    let copy = ReuseContent {
        source: file.node.id,
        target: target_from(Some(env.root.id), Some("b.txt".into()), None).unwrap(),
        mime_type: None,
    };

    reuse_content(&services, &env.ctx, copy).await.unwrap();

    assert_eq!(
        reader.seen(),
        [(Bytes::from_static(b"stored content"), None)]
    );
}

#[tokio::test]
async fn a_new_version_shows_the_file_its_metadata() {
    let env = env().await;
    let file = upload_bytes(&env.world, &env.ctx, env.root.id, "a.txt", b"one").await;
    crate::usecases::metadata::write_metadata(
        &env.world.services,
        &env.ctx,
        crate::usecases::metadata::WriteMetadata {
            node: file.node.id,
            namespace: "legal.contract".into(),
            writer: rustdrive_domain::MetadataWriter::User,
            change: crate::usecases::metadata::Change::Replace(json!({ "party": "ACME" })),
        },
        |_| Ok(()),
    )
    .await
    .unwrap();
    let (services, reader) = reading(&env).await;
    let target = target_from(None, None, Some(file.node.id)).unwrap();
    let cmd = crate::usecases::upload::SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"two"))])),
    };

    simple_upload(&services, &env.ctx, cmd).await.unwrap();

    let seen = reader.seen();
    assert_eq!(seen[0].0, "two");
    let doc: Value = serde_json::from_str(seen[0].1.as_deref().unwrap()).unwrap();
    assert_eq!(doc, json!({ "party": "ACME" }));
}
