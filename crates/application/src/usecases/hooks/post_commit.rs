//! Post-commit hooks (decision C18): `record_version` enqueues one `hook.post_commit` job per
//! version when the tenant has an enabled `post_commit` binding; the handler runs the matching
//! bindings and applies their writes.
//!
//! The handler matches the bindings when it runs (the file's folder lineage, the version's
//! MIME type and size), runs each with the post-commit budget, and skips a binding that already
//! has a `completed` run for the version, so a retried job runs only what did not complete and
//! never writes twice. A completed run's writes, its `hook_runs` row and `hook.completed` are
//! one transaction; a failed run records its row and `hook.failed`, and the job is retried with
//! the job queue's backoff until its attempts are used up. A file trashed or deleted since the
//! commit is skipped, as is a version that no longer exists. A version that is no longer the
//! file's current one (a later version committed, and jobs run concurrently and are retried in
//! any order) keeps its annotations, which are anchored to it, but writes no metadata or labels:
//! those describe the file, which now holds other content.
//!
//! A file-request upload is committed quarantined: its job is enqueued when the virus scan
//! releases it ([`enqueue_job`]), so no hook ever reads unscanned content.

use async_trait::async_trait;
use rustdrive_domain::{
    Blob, HookTrigger, JobId, Node, NodeId, RunOutcome, TenantId, Timestamp, UploadFacts,
    UploadTarget, Version, VersionId,
};
use serde_json::{Value, json};

use super::apply;
use super::content::HookContent;
use super::host::UploadHost;
use super::pre_commit::{HookWrites, Plan, matching, placement, record_run, run_event, run_hook};
use crate::error::AppError;
use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{BoundHook, FileInfo, IdGen, RunReport};
use crate::uow::Tx;
use crate::usecases::Services;

/// Enqueues the `hook.post_commit` job of `version` in the commit transaction when the tenant
/// has an enabled `post_commit` binding. The version ID is the job's dedup key.
pub(crate) async fn enqueue(
    s: &Services,
    tx: &mut dyn Tx,
    node: &Node,
    version: &Version,
) -> Result<(), AppError> {
    enqueue_job(tx, (s.ids.as_ref(), s.clock.now()), node, version).await
}

/// [`enqueue`] for callers without [`Services`] (the virus scan's release of a file-request
/// upload): the job's ID comes from `ids` and it is due at `run_at`.
pub(crate) async fn enqueue_job(
    tx: &mut dyn Tx,
    (ids, run_at): (&dyn IdGen, Timestamp),
    node: &Node,
    version: &Version,
) -> Result<(), AppError> {
    let tenant = node.tenant;
    let bound = tx
        .hook_bindings()
        .any_enabled(tenant, HookTrigger::PostCommit);
    if !bound.await? {
        return Ok(());
    }
    let job = NewJob {
        id: JobId::from_uuid(ids.next()),
        tenant,
        kind: PostCommitJob::KIND.to_owned(),
        payload: json!({ "node": node.id.to_string(), "version": version.id.to_string() }),
        run_at,
        // The kind's limit alone (`jobs.max_attempts` unless the kind overrides it): the first
        // claim lowers this to it, then the job is dead-lettered.
        max_attempts: u32::MAX,
        dedup_key: Some(version.id.to_string()),
    };
    tx.jobs().enqueue(&job).await?;
    Ok(())
}

/// The `hook.post_commit` job handler.
#[derive(Debug, Clone)]
pub struct PostCommitJob {
    services: Services,
}

impl PostCommitJob {
    pub const KIND: &'static str = "hook.post_commit";

    pub fn new(services: Services) -> Self {
        Self { services }
    }
}

#[async_trait]
impl JobHandler for PostCommitJob {
    fn kind(&self) -> &str {
        Self::KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let s = &self.services;
        let (node, version) = payload(&job.payload)
            .ok_or_else(|| JobError::permanent("malformed hook.post_commit payload"))?;
        let Some(target) = load(s, job.tenant, node, version).await? else {
            return Ok(());
        };
        let mut failed = 0;
        for hook in &target.plan.hooks {
            if !run_one(s, &target, hook).await? {
                failed += 1;
            }
        }
        match failed {
            0 => Ok(()),
            n => Err(JobError::retry(format!(
                "{n} post-commit hook(s) did not complete"
            ))),
        }
    }
}

/// `{"node": <id>, "version": <id>}`.
fn payload(value: &Value) -> Option<(NodeId, VersionId)> {
    let node = value["node"].as_str()?.parse().ok()?;
    let version = value["version"].as_str()?.parse().ok()?;
    Some((node, version))
}

/// A committed version and the hooks that match it.
struct Target {
    node: Node,
    version: Version,
    blob: Blob,
    plan: Plan,
}

/// The version and its matching bindings, or `None` when there is nothing to run: the file or
/// version is gone, the file is in the trash, or no binding matches it any more.
async fn load(
    s: &Services,
    tenant: TenantId,
    node: NodeId,
    version: VersionId,
) -> Result<Option<Target>, AppError> {
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(tenant, node).await?;
    let version = tx.version_history().get(tenant, version).await?;
    let (Some(node), Some(version)) = (node, version) else {
        return Ok(None);
    };
    if node.is_trashed() || version.node != node.id {
        return Ok(None);
    }
    let place = placement(
        tx.as_mut(),
        tenant,
        &UploadTarget::NewVersion { file: node.id },
    )
    .await?;
    let facts = UploadFacts {
        folder_lineage: &place.lineage,
        mime_type: &version.mime_type,
        size: version.size,
    };
    let hooks = matching(tx.as_mut(), tenant, HookTrigger::PostCommit, &facts).await?;
    if hooks.is_empty() {
        return Ok(None);
    }
    let blob = tx.blobs().get(tenant, version.blob).await?;
    let blob = blob.ok_or_else(|| AppError::internal("a committed version has no blob"))?;
    let allowlist = tx.egress_settings().allowlist(tenant).await?;
    drop(tx);
    let file = FileInfo {
        node_id: node.id,
        version_id: version.id,
        name: place.name,
        mime: version.mime_type.clone(),
        size: version.size,
        path: place.path,
    };
    let plan = Plan::of(s, tenant, (hooks, file, allowlist), place.anchor);
    Ok(Some(Target {
        node,
        version,
        blob,
        plan,
    }))
}

/// Runs `hook` over the target unless it already completed for the version; whether it has
/// completed now.
async fn run_one(s: &Services, target: &Target, hook: &BoundHook) -> Result<bool, AppError> {
    let tenant = target.node.tenant;
    let mut tx = s.uow.begin().await?;
    let done = tx
        .hook_runs()
        .completed(tenant, target.version.id, hook.binding.id);
    let done = done.await?;
    drop(tx);
    if done {
        return Ok(true);
    }
    let content = HookContent::Blob(target.blob.clone());
    let host = UploadHost::new(s, tenant, &content, Some(target.node.id));
    let report = run_hook(s, &target.plan.run(hook, HookTrigger::PostCommit), &host).await;
    let report = apply::screen(s, tenant, &hook.component.name, report).await?;
    finish(s, target, hook, &report).await?;
    Ok(report.outcome == RunOutcome::Completed)
}

/// Records the run, with its writes when it completed, in one transaction.
async fn finish(
    s: &Services,
    target: &Target,
    hook: &BoundHook,
    report: &RunReport,
) -> Result<(), AppError> {
    let (tenant, id) = (target.node.tenant, target.node.id);
    let mut tx = s.uow.begin().await?;
    if report.outcome == RunOutcome::Completed {
        let node = tx.tree().get_for_update(tenant, id).await?;
        let Some(node) = node.filter(|n| !n.is_trashed()) else {
            // Trashed or deleted while the hook ran: nothing to write to.
            return tx.rollback().await;
        };
        let writes = [writes_for(&node, target, hook, report)];
        apply::apply(s, tx.as_mut(), &node, &target.version, &writes).await?;
    }
    let file = (Some(id), Some(target.version.id));
    record_run(
        s,
        tx.as_mut(),
        (hook, HookTrigger::PostCommit),
        file,
        report,
    )
    .await?;
    let event = run_event(hook, HookTrigger::PostCommit, report, &target.plan.anchor);
    tx.events().append(&event).await?;
    tx.commit().await
}

/// What a completed run writes: everything on the file's current version; only the
/// version-anchored annotations on a version a later one superseded.
fn writes_for(node: &Node, target: &Target, hook: &BoundHook, report: &RunReport) -> HookWrites {
    let mut writes = HookWrites::of(&hook.component.name, report);
    if node.current_version != Some(target.version.id) {
        writes.metadata = None;
        writes.labels.clear();
    }
    writes
}
