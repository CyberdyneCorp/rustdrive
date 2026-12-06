//! One delivery attempt per `webhook.deliver` job: the owner's authorization, the signed
//! request through the egress guard, the retry schedule and the failure window (decision C10).
//! W2-DISPATCH writes it.

use async_trait::async_trait;

use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::Job;

/// The `webhook.deliver` job handler. Placeholder until W2-DISPATCH writes it: every job is retried, so
/// nothing enqueued before then is dropped silently (nothing enqueues one yet).
#[derive(Debug, Default)]
pub struct DeliverJob;

impl DeliverJob {
    pub const KIND: &'static str = "webhook.deliver";
}

#[async_trait]
impl JobHandler for DeliverJob {
    fn kind(&self) -> &str {
        Self::KIND
    }

    async fn run(&self, _job: &Job) -> Result<(), JobError> {
        Err(JobError::retry(
            "delivering webhooks is not implemented in this build",
        ))
    }
}
