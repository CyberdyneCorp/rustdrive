//! What a job kind's handler implements.

use std::fmt;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::job_queue::Job;

/// Runs the jobs of one kind. Handlers hold their own dependencies (usually `Services`).
///
/// A job may run more than once (a worker can die after the work but before acknowledging it,
/// or lose its lease), so handlers must be idempotent.
#[async_trait]
pub trait JobHandler: Send + Sync + fmt::Debug {
    /// The kind this handler runs, e.g. `trash.purge`.
    fn kind(&self) -> &str;

    async fn run(&self, job: &Job) -> Result<(), JobError>;
}

/// Why a job attempt failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct JobError {
    pub message: String,
    /// `false` dead-letters the job at once instead of retrying it.
    pub retryable: bool,
}

impl JobError {
    /// A failure worth retrying (a dependency was down, a conflict).
    pub fn retry(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }

    /// A failure retrying cannot fix (a malformed payload, an unknown kind).
    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }
}

/// Use-case errors are retried; the job dead-letters once its attempts are used up.
impl From<AppError> for JobError {
    fn from(err: AppError) -> Self {
        Self::retry(format!("{}: {}", err.code().as_str(), err.detail()))
    }
}
