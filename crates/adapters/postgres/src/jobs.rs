//! `JobQueue` (stub; owned by W2-JOBS).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::JobQueue;
use rustdrive_application::ports::job_queue::{Claim, Job, JobKey, JobState, NewJob};
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_domain::{JobId, TenantId, Timestamp};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl JobQueue for PgTx {
    async fn enqueue(&mut self, _job: &NewJob) -> Result<JobId, AppError> {
        Err(pending("JobQueue::enqueue"))
    }

    async fn claim(&mut self, _claim: &Claim<'_>) -> Result<Option<Job>, AppError> {
        Err(pending("JobQueue::claim"))
    }

    async fn heartbeat(
        &mut self,
        _job: JobKey,
        _worker: &str,
        _lease_until: Timestamp,
    ) -> Result<bool, AppError> {
        Err(pending("JobQueue::heartbeat"))
    }

    async fn succeed(
        &mut self,
        _job: JobKey,
        _worker: &str,
        _now: Timestamp,
    ) -> Result<bool, AppError> {
        Err(pending("JobQueue::succeed"))
    }

    async fn fail(
        &mut self,
        _job: JobKey,
        _worker: &str,
        _error: &str,
        _retry_at: Option<Timestamp>,
        _now: Timestamp,
    ) -> Result<JobState, AppError> {
        Err(pending("JobQueue::fail"))
    }

    async fn list(
        &mut self,
        _tenant: TenantId,
        _state: JobState,
        _kind: Option<&str>,
        _page: &PageRequest,
    ) -> Result<Page<Job>, AppError> {
        Err(pending("JobQueue::list"))
    }

    async fn requeue(
        &mut self,
        _tenant: TenantId,
        _id: JobId,
        _now: Timestamp,
    ) -> Result<Option<Job>, AppError> {
        Err(pending("JobQueue::requeue"))
    }
}
