//! Post-commit hooks (decision C18): `record_version` enqueues one `hook.post_commit` job per
//! version when the tenant has an enabled `post_commit` binding; the handler runs the matching
//! bindings and applies their writes.
//!
//! W1-CORE: [`enqueue`] and a placeholder handler; W2-HOOK-PIPELINE writes the handler.

use async_trait::async_trait;
use rustdrive_domain::{HookTrigger, JobId, Node, Version};
use serde_json::json;

use crate::error::AppError;
use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::{Job, NewJob};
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
    let tenant = node.tenant;
    let bound = tx
        .hook_bindings()
        .any_enabled(tenant, HookTrigger::PostCommit);
    if !bound.await? {
        return Ok(());
    }
    let job = NewJob {
        id: JobId::from_uuid(s.ids.next()),
        tenant,
        kind: PostCommitJob::KIND.to_owned(),
        payload: json!({ "node": node.id.to_string(), "version": version.id.to_string() }),
        run_at: s.clock.now(),
        // The kind's limit alone (`jobs.max_attempts` unless the kind overrides it): the first
        // claim lowers this to it, then the job is dead-lettered.
        max_attempts: u32::MAX,
        dedup_key: Some(version.id.to_string()),
    };
    tx.jobs().enqueue(&job).await?;
    Ok(())
}

/// The `hook.post_commit` job handler. Placeholder until W2-HOOK-PIPELINE writes it: every job
/// is retried up to the kind's attempt limit, then dead-lettered (an admin can requeue it),
/// so nothing enqueued before then is dropped silently.
#[derive(Debug, Default)]
pub struct PostCommitJob;

impl PostCommitJob {
    pub const KIND: &'static str = "hook.post_commit";
}

#[async_trait]
impl JobHandler for PostCommitJob {
    fn kind(&self) -> &str {
        Self::KIND
    }

    async fn run(&self, _job: &Job) -> Result<(), JobError> {
        Err(JobError::retry(
            "running post-commit hooks is not implemented in this build",
        ))
    }
}
