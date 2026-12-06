//! The `hook.post_commit` job (task 5.4): writes after the commit, `hook.completed` and
//! `hook.failed`, retries that never write twice, and what is skipped.

use bytes::Bytes;
use rustdrive_domain::{EventKind, HookTrigger, RunOutcome, VersionId};
use serde_json::{Value, json};

use super::pipeline::{Reader, accepting, hook_doc, seed_label};
use super::{Env, env};
use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::jobs::{JobError, JobHandler};
use crate::ports::RunReport;
use crate::ports::job_queue::Job;
use crate::usecases::hooks::post_commit::PostCommitJob;
use crate::usecases::upload::{SimpleUpload, Uploaded, simple_upload, target_from};

async fn upload_typed(env: &Env, name: &str, mime: &str, data: &'static [u8]) -> Uploaded {
    let cmd = SimpleUpload {
        target: target_from(Some(env.root.id), Some(name.into()), None).unwrap(),
        mime_type: mime.into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(data))])),
    };
    simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap()
}

/// The queued `hook.post_commit` jobs.
async fn jobs(world: &FakeWorld) -> Vec<Job> {
    let state = world.uow.state().await;
    state
        .jobs
        .jobs
        .values()
        .filter(|j| j.kind == PostCommitJob::KIND)
        .cloned()
        .collect()
}

/// Runs the one queued job with `services`.
async fn run_job(world: &FakeWorld, services: &crate::Services) -> Result<(), JobError> {
    let jobs = jobs(world).await;
    assert_eq!(jobs.len(), 1);
    PostCommitJob::new(services.clone()).run(&jobs[0]).await
}

const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0 fake jpeg";

#[tokio::test]
async fn exif_metadata_appears_after_a_jpeg_upload() {
    let env = env().await;
    let mut binding = env
        .world
        .bind_hook("exif_extractor", HookTrigger::PostCommit)
        .await;
    binding.filter.mime_types = vec!["image/*".into()];
    env.world.store_binding(binding.clone()).await;
    let photo = upload_typed(&env, "photo.jpg", "image/jpeg", JPEG).await;
    let exif = json!({ "Make": "Canon", "Model": "EOS R5" });
    env.world
        .hooks
        .script(Ok(accepting(HookTrigger::PostCommit, exif.clone(), &[])));

    run_job(&env.world, &env.world.services).await.unwrap();

    let doc = hook_doc(&env.world, photo.node.id, "exif_extractor").await;
    assert_eq!(doc.map(Value::Object), Some(exif));
    let completed = env.world.uow.events_of(EventKind::HookCompleted).await;
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].node, Some(photo.node.id));
    assert_eq!(completed[0].payload["trigger"], "post_commit");
    assert_eq!(completed[0].payload["outcome"], "completed");
    assert_eq!(completed[0].payload["binding"], binding.id.to_string());
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, RunOutcome::Completed);
    assert_eq!(runs[0].version, Some(photo.version.id));
    let recorded = env.world.hooks.runs();
    assert_eq!(recorded[0].trigger, HookTrigger::PostCommit);
    assert_eq!(recorded[0].file.mime, "image/jpeg");
    assert_eq!(recorded[0].file.path, "/photo.jpg");
}

#[tokio::test]
async fn a_retried_job_runs_only_what_did_not_complete_and_writes_once() {
    let env = env().await;
    env.world.bind_hook("first", HookTrigger::PostCommit).await;
    env.world.bind_hook("second", HookTrigger::PostCommit).await;
    let photo = upload_typed(&env, "photo.jpg", "image/jpeg", JPEG).await;
    // The first attempt: `first` completes, `second` traps.
    env.world.hooks.script(Ok(accepting(
        HookTrigger::PostCommit,
        json!({ "n": 1 }),
        &[],
    )));
    env.world
        .hooks
        .script(Ok(RunReport::ended(RunOutcome::Trapped)));

    let err = run_job(&env.world, &env.world.services).await.unwrap_err();
    assert!(err.retryable, "the job queue retries it");
    assert_eq!(
        env.world.uow.events_of(EventKind::HookFailed).await.len(),
        1
    );

    // The retry: only `second` runs, and completes.
    run_job(&env.world, &env.world.services).await.unwrap();

    let ran: Vec<String> = env
        .world
        .hooks
        .runs()
        .iter()
        .map(|r| r.hook.as_str().to_owned())
        .collect();
    assert_eq!(ran, ["first", "second", "second"]);
    let first_writes = env
        .world
        .uow
        .events_of(EventKind::MetadataUpdated)
        .await
        .into_iter()
        .filter(|e| e.payload["namespace"] == "hook.first")
        .count();
    assert_eq!(first_writes, 1, "no second write");
    assert!(hook_doc(&env.world, photo.node.id, "first").await.is_some());
    let outcomes: Vec<RunOutcome> = env
        .world
        .uow
        .state()
        .await
        .hook_runs
        .runs
        .iter()
        .map(|r| r.outcome)
        .collect();
    assert_eq!(
        outcomes,
        [
            RunOutcome::Completed,
            RunOutcome::Trapped,
            RunOutcome::Completed
        ]
    );
}

#[tokio::test]
async fn without_a_hooks_role_the_job_retries_and_records_why() {
    let env = env().await;
    env.world
        .bind_hook("indexer", HookTrigger::PostCommit)
        .await;
    upload_typed(&env, "a.txt", "text/plain", b"x").await;
    env.world
        .hooks
        .script(Err(AppError::unavailable("the hooks role is down")));

    let err = run_job(&env.world, &env.world.services).await.unwrap_err();

    assert!(err.retryable);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Crashed);
    assert!(
        runs[0]
            .error
            .as_deref()
            .unwrap()
            .contains("hooks role is down")
    );
}

#[tokio::test]
async fn labels_and_annotations_land_on_the_committed_version() {
    let env = env().await;
    let label = seed_label(&env.world, "invoice").await;
    env.world
        .bind_hook("pdf_text", HookTrigger::PostCommit)
        .await;
    let doc = upload_typed(&env, "a.pdf", "application/pdf", b"%PDF-1.7").await;
    let mut report = accepting(
        HookTrigger::PostCommit,
        json!({ "text": "Total" }),
        &["invoice"],
    );
    report.annotations = vec![crate::ports::AnnotationWrite {
        anchor: json!({ "type": "text_range", "start": 0, "end": 5 }),
        body: json!({ "kind": "total" }),
    }];
    env.world.hooks.script(Ok(report));

    run_job(&env.world, &env.world.services).await.unwrap();

    let state = env.world.uow.state().await;
    assert!(
        state
            .labels
            .on_nodes
            .contains(&(env.world.tenant(), doc.node.id, label))
    );
    let annotation = state.annotations.annotations.values().next().unwrap();
    assert_eq!(annotation.version, doc.version.id);
}

#[tokio::test]
async fn an_unknown_label_fails_the_run_and_writes_nothing() {
    let env = env().await;
    env.world.bind_hook("tagger", HookTrigger::PostCommit).await;
    let file = upload_typed(&env, "a.txt", "text/plain", b"x").await;
    env.world.hooks.script(Ok(accepting(
        HookTrigger::PostCommit,
        json!({ "a": 1 }),
        &["missing"],
    )));

    run_job(&env.world, &env.world.services).await.unwrap_err();

    assert_eq!(hook_doc(&env.world, file.node.id, "tagger").await, None);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Failed);
}

#[tokio::test]
async fn a_trashed_file_and_an_unmatched_version_run_nothing() {
    let env = env().await;
    let mut binding = env.world.bind_hook("images", HookTrigger::PostCommit).await;
    binding.filter.mime_types = vec!["image/*".into()];
    env.world.store_binding(binding).await;
    upload_typed(&env, "a.txt", "text/plain", b"x").await;

    run_job(&env.world, &env.world.services).await.unwrap();
    assert_eq!(env.world.hooks.runs(), [], "the filter excludes text");

    let env = super::env().await;
    env.world.bind_hook("any", HookTrigger::PostCommit).await;
    let file = upload_typed(&env, "b.txt", "text/plain", b"x").await;
    crate::usecases::tree::trash_node(&env.world.services, &env.ctx, file.node.id)
        .await
        .unwrap();
    run_job(&env.world, &env.world.services).await.unwrap();
    assert_eq!(env.world.hooks.runs(), []);
}

#[tokio::test]
async fn a_post_commit_run_reads_the_committed_content_and_metadata() {
    let env = env().await;
    env.world.bind_hook("reader", HookTrigger::PostCommit).await;
    let file = upload_typed(&env, "a.txt", "text/plain", b"committed bytes").await;
    let reader = Reader::new("hook.reader");
    let mut services = env.world.services.clone();
    services.hooks = reader.clone();

    run_job(&env.world, &services).await.unwrap();

    assert_eq!(
        reader.seen(),
        [(Bytes::from_static(b"committed bytes"), None)]
    );
    assert_eq!(
        env.world
            .uow
            .events_of(EventKind::HookCompleted)
            .await
            .len(),
        1
    );
    assert!(hook_doc(&env.world, file.node.id, "reader").await.is_none());
}

#[tokio::test]
async fn a_malformed_payload_is_dead_lettered() {
    let env = env().await;
    env.world.bind_hook("any", HookTrigger::PostCommit).await;
    upload_typed(&env, "a.txt", "text/plain", b"x").await;
    let mut job = jobs(&env.world).await.remove(0);
    job.payload = json!({ "node": "nope" });

    let err = PostCommitJob::new(env.world.services.clone())
        .run(&job)
        .await
        .unwrap_err();

    assert!(!err.retryable);
}

/// Runs the queued job of `version`.
async fn run_job_of(world: &FakeWorld, version: VersionId) -> Result<(), JobError> {
    let job = jobs(world)
        .await
        .into_iter()
        .find(|j| j.payload["version"] == version.to_string())
        .unwrap();
    PostCommitJob::new(world.services.clone()).run(&job).await
}

#[tokio::test]
async fn a_late_job_of_a_superseded_version_keeps_the_current_versions_metadata() {
    let env = env().await;
    let label = seed_label(&env.world, "old").await;
    env.world
        .bind_hook("exif_extractor", HookTrigger::PostCommit)
        .await;
    let v1 = upload_typed(&env, "photo.jpg", "image/jpeg", JPEG).await;
    let cmd = SimpleUpload {
        target: target_from(None, None, Some(v1.node.id)).unwrap(),
        mime_type: "image/jpeg".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"v2"))])),
    };
    let v2 = simple_upload(&env.world.services, &env.ctx, cmd)
        .await
        .unwrap();
    // v2's job completes first; v1's (retried after the hooks role was down) runs later.
    env.world.hooks.script(Ok(accepting(
        HookTrigger::PostCommit,
        json!({ "Model": "v2" }),
        &[],
    )));
    let mut late = accepting(HookTrigger::PostCommit, json!({ "Model": "v1" }), &["old"]);
    late.annotations = vec![crate::ports::AnnotationWrite {
        anchor: json!({ "type": "text_range", "start": 0, "end": 1 }),
        body: json!({ "kind": "face" }),
    }];
    env.world.hooks.script(Ok(late));

    run_job_of(&env.world, v2.version.id).await.unwrap();
    run_job_of(&env.world, v1.version.id).await.unwrap();

    let doc = hook_doc(&env.world, v1.node.id, "exif_extractor").await;
    assert_eq!(doc.map(Value::Object), Some(json!({ "Model": "v2" })));
    let state = env.world.uow.state().await;
    assert!(
        !state
            .labels
            .on_nodes
            .contains(&(env.world.tenant(), v1.node.id, label)),
        "no label from the old content"
    );
    let annotation = state.annotations.annotations.values().next().unwrap();
    assert_eq!(annotation.version, v1.version.id, "anchored to its version");
    let runs: Vec<RunOutcome> = state.hook_runs.runs.iter().map(|r| r.outcome).collect();
    assert_eq!(runs, [RunOutcome::Completed, RunOutcome::Completed]);
}

#[tokio::test]
async fn an_outcome_outside_the_trigger_fails_the_run_and_writes_nothing() {
    let env = env().await;
    env.world
        .bind_hook("confused", HookTrigger::PostCommit)
        .await;
    let file = upload_typed(&env, "a.txt", "text/plain", b"x").await;
    env.world.hooks.script(Ok(accepting(
        HookTrigger::PreCommit,
        json!({ "a": 1 }),
        &[],
    )));

    let err = run_job(&env.world, &env.world.services).await.unwrap_err();

    assert!(err.retryable);
    assert_eq!(hook_doc(&env.world, file.node.id, "confused").await, None);
    let completed = env.world.uow.events_of(EventKind::HookCompleted).await;
    assert_eq!(completed.len(), 0);
    let failed = env.world.uow.events_of(EventKind::HookFailed).await;
    assert_eq!(failed.len(), 1);
    let runs = env.world.uow.state().await.hook_runs.runs;
    assert_eq!(runs[0].outcome, RunOutcome::Failed);
    let error = runs[0].error.as_deref().unwrap();
    assert!(error.contains("unexpected outcome accepted"), "{error}");
}
