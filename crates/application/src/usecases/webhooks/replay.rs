//! Replay from a feed cursor: a new generation and one `webhook.replay` job that walks the
//! events up to the watermark at the request (decision C11). W2-WEBHOOKS writes it.

use async_trait::async_trait;

use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::Job;

/// The `webhook.replay` job handler. Placeholder until W2-WEBHOOKS writes it: every job is retried, so
/// nothing enqueued before then is dropped silently (nothing enqueues one yet).
#[derive(Debug, Default)]
pub struct ReplayJob;

impl ReplayJob {
    pub const KIND: &'static str = "webhook.replay";
}

#[async_trait]
impl JobHandler for ReplayJob {
    fn kind(&self) -> &str {
        Self::KIND
    }

    async fn run(&self, _job: &Job) -> Result<(), JobError> {
        Err(JobError::retry(
            "replaying webhooks is not implemented in this build",
        ))
    }
}
