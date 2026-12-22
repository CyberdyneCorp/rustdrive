//! The durable job queue (D6). Reached through [`crate::uow::Tx::jobs`], so a use case enqueues
//! follow-up work in the same transaction as its state change: the job exists if and only if
//! the change committed.
//!
//! Workers claim with `SKIP LOCKED` under a lease, renew it by heartbeat, and either succeed or
//! fail; failures back off until `max_attempts`, then the job is dead-lettered. So is a job
//! whose lease expires on its last attempt (its worker died or lost the database).

use async_trait::async_trait;
use rustdrive_domain::{JobId, TenantId, Timestamp};
use serde_json::Value;

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    /// Failed `max_attempts` times; waits for an admin requeue.
    Dead,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Succeeded => "succeeded",
            JobState::Dead => "dead",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewJob {
    pub id: JobId,
    pub tenant: TenantId,
    /// Handler name, e.g. `trash.purge` or `keys.rotate`.
    pub kind: String,
    pub payload: Value,
    pub run_at: Timestamp,
    /// Upper bound on this job's attempts. The kind's limit (set where the worker registers
    /// its handler, `jobs.max_attempts` by default) also applies: the first claim lowers the
    /// stored value to the kind's limit. Pass `u32::MAX` to use the kind's limit alone.
    pub max_attempts: u32,
    /// At most one queued or running job per `(tenant, kind, dedup_key)`; another tenant's job
    /// with the same key never absorbs this one.
    pub dedup_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: JobId,
    pub tenant: TenantId,
    pub kind: String,
    pub payload: Value,
    pub state: JobState,
    pub attempts: u32,
    pub max_attempts: u32,
    pub run_at: Timestamp,
    pub locked_by: Option<String>,
    pub locked_until: Option<Timestamp>,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// The W3C `traceparent` of the span that enqueued the job (phase 7, S13), captured by the
    /// queue adapter; the runner continues that trace. `None` when enqueued outside a trace.
    pub traceparent: Option<String>,
}

impl Job {
    /// The key a worker acknowledges this job by.
    pub fn key(&self) -> JobKey {
        JobKey {
            tenant: self.tenant,
            id: self.id,
        }
    }
}

/// A job's primary key. Acknowledgements carry the tenant so they hit `(tenant_id, id)`
/// instead of scanning for the ID across tenants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobKey {
    pub tenant: TenantId,
    pub id: JobId,
}

/// A kind a worker handles, with the cluster-wide cap on its running jobs and the most
/// attempts one of its jobs gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindLimit {
    pub kind: String,
    pub max_running: u32,
    pub max_attempts: u32,
}

/// The cluster-wide queue of one kind at a moment (the queue metrics, phase 7 S12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindStats {
    pub kind: String,
    /// Claimable: queued and due, or running under an expired lease (its worker died).
    pub ready: u64,
    /// Since when the oldest ready job has waited: its `run_at`, or the end of an expired
    /// lease.
    pub oldest_ready: Option<Timestamp>,
    /// Running under a lease that has not expired.
    pub running: u64,
    /// Dead-lettered.
    pub dead: u64,
}

/// A worker's claim request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim<'a> {
    pub worker: &'a str,
    pub kinds: &'a [KindLimit],
    pub now: Timestamp,
    pub lease_until: Timestamp,
}

#[async_trait]
pub trait JobQueue: Send {
    /// Enqueues `job`; when the same tenant already has a queued or running job of this kind
    /// with the same `dedup_key`, returns that job's ID instead.
    async fn enqueue(&mut self, job: &NewJob) -> Result<JobId, AppError>;

    /// Whether the tenant has a queued or running job of `kind` enqueued with `dedup_key`.
    async fn is_pending(
        &mut self,
        tenant: TenantId,
        kind: &str,
        dedup_key: &str,
    ) -> Result<bool, AppError>;

    /// Claims the oldest due job of the given kinds whose kind is under its running cap (an
    /// expired lease counts as not running). `None` when nothing is due.
    ///
    /// First dead-letters every running job of these kinds whose lease expired on its last
    /// attempt, so a job that kills its worker is not retried forever. The claimed job's
    /// `max_attempts` becomes the lower of its own and its kind's.
    async fn claim(&mut self, claim: &Claim<'_>) -> Result<Option<Job>, AppError>;

    /// Extends the lease; `false` if the job is no longer held by `worker`.
    async fn heartbeat(
        &mut self,
        job: JobKey,
        worker: &str,
        lease_until: Timestamp,
    ) -> Result<bool, AppError>;

    /// Marks the job done; `false` if the job is no longer held by `worker`.
    async fn succeed(
        &mut self,
        job: JobKey,
        worker: &str,
        now: Timestamp,
    ) -> Result<bool, AppError>;

    /// Records a failed attempt: queued again at `retry_at`, or dead when `retry_at` is `None`
    /// or the attempts are used up. Returns the new state; `NotFound` if the job is no longer
    /// held by `worker`.
    async fn fail(
        &mut self,
        job: JobKey,
        worker: &str,
        error: &str,
        retry_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<JobState, AppError>;

    async fn list(
        &mut self,
        tenant: TenantId,
        state: JobState,
        kind: Option<&str>,
        page: &PageRequest,
    ) -> Result<Page<Job>, AppError>;

    /// Every tenant's ready, running and dead jobs at `now`, grouped by kind, in one query.
    /// Kinds with none of them are left out.
    async fn stats(&mut self, now: Timestamp) -> Result<Vec<KindStats>, AppError>;

    /// Deletes up to `limit` of the tenant's succeeded jobs of `kind` last updated before
    /// `before`, oldest first; returns how many. Kinds that run once per thing viewed (the
    /// `thumbnail` job) keep their table small with it.
    async fn prune_succeeded(
        &mut self,
        tenant: TenantId,
        kind: &str,
        before: Timestamp,
        limit: u16,
    ) -> Result<u64, AppError>;

    /// Moves a dead job back to queued with fresh attempts; `None` if not found or not dead.
    async fn requeue(
        &mut self,
        tenant: TenantId,
        id: JobId,
        now: Timestamp,
    ) -> Result<Option<Job>, AppError>;
}
