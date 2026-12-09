//! Placeholders for job kinds and singleton tasks whose implementation lands with a later work
//! stream (phase 6, section 2.2 of its streams.md). The kind is registered from the start, so a
//! configuration naming it (`jobs.kinds.<kind>`) is valid and nothing enqueued is dropped: a
//! pending job is retried until its handler lands. A pending singleton ticks without doing
//! anything.

use std::time::Duration;

use async_trait::async_trait;

use super::{JobError, JobHandler, SingletonTask};
use crate::error::AppError;
use crate::ports::job_queue::Job;
use crate::ports::singleton_lock::SingletonGuard;

/// A job kind without its handler yet: every job is retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingJob {
    kind: &'static str,
}

impl PendingJob {
    pub const fn new(kind: &'static str) -> Self {
        Self { kind }
    }
}

#[async_trait]
impl JobHandler for PendingJob {
    fn kind(&self) -> &str {
        self.kind
    }

    async fn run(&self, _job: &Job) -> Result<(), JobError> {
        Err(JobError::retry(format!(
            "{} is not implemented in this build",
            self.kind
        )))
    }
}

/// A singleton task without its body yet: its ticks do nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingSingleton {
    name: &'static str,
    interval: Duration,
}

impl PendingSingleton {
    pub const fn new(name: &'static str, interval: Duration) -> Self {
        Self { name, interval }
    }
}

#[async_trait]
impl SingletonTask for PendingSingleton {
    fn name(&self) -> &str {
        self.name
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::job_queue::JobState;

    use rustdrive_domain::{JobId, TenantId, Timestamp};
    use uuid::Uuid;

    #[tokio::test]
    async fn a_pending_job_is_retried_and_names_its_kind() {
        let handler = PendingJob::new("ipfs.pin");
        assert_eq!(handler.kind(), "ipfs.pin");
        let job = Job {
            id: JobId::from_uuid(Uuid::from_u128(1)),
            tenant: TenantId::from_uuid(Uuid::from_u128(2)),
            kind: "ipfs.pin".into(),
            payload: serde_json::json!({}),
            state: JobState::Running,
            attempts: 1,
            max_attempts: 5,
            run_at: Timestamp::UNIX_EPOCH,
            locked_by: None,
            locked_until: None,
            last_error: None,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
            traceparent: None,
        };
        let err = handler.run(&job).await.unwrap_err();
        assert!(err.retryable);
        assert!(err.message.contains("ipfs.pin"), "{err}");
        let task = PendingSingleton::new("ipfs.orphan_sweep", Duration::from_secs(60));
        assert_eq!(task.name(), "ipfs.orphan_sweep");
        assert_eq!(task.interval(), Duration::from_secs(60));
    }
}
