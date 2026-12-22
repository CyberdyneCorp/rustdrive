use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{JobId, TenantId, Timestamp};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::JobQueue;
use crate::ports::job_queue::{Claim, Job, JobKey, JobState, KindLimit, KindStats, NewJob};
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct JobTable {
    pub jobs: BTreeMap<JobId, Job>,
    pub dedup_keys: BTreeMap<JobId, String>,
}

impl JobTable {
    /// The same tenant's queued or running job of the same kind enqueued with `key`.
    fn pending_with_key(&self, tenant: TenantId, kind: &str, key: &str) -> Option<JobId> {
        self.jobs
            .values()
            .filter(|j| j.tenant == tenant && j.kind == kind)
            .filter(|j| matches!(j.state, JobState::Queued | JobState::Running))
            .find(|j| self.dedup_keys.get(&j.id).is_some_and(|k| k == key))
            .map(|j| j.id)
    }

    fn running(&self, kind: &str, now: Timestamp) -> usize {
        self.jobs
            .values()
            .filter(|j| j.kind == kind && holds_lease(j, now))
            .count()
    }

    /// Dead-letters the kind's running jobs whose lease expired on their last attempt.
    fn bury_expired(&mut self, limit: &KindLimit, now: Timestamp) {
        let expired = self.jobs.values_mut().filter(|j| {
            j.kind == limit.kind
                && j.state == JobState::Running
                && !holds_lease(j, now)
                && j.attempts >= j.max_attempts.min(limit.max_attempts)
        });
        for job in expired {
            job.state = JobState::Dead;
            job.last_error = Some(LEASE_EXPIRED_ON_LAST_ATTEMPT.to_owned());
            job.locked_by = None;
            job.locked_until = None;
            job.updated_at = now;
        }
    }

    fn held_by(&mut self, key: JobKey, worker: &str) -> Option<&mut Job> {
        self.jobs.get_mut(&key.id).filter(|j| {
            j.tenant == key.tenant
                && j.state == JobState::Running
                && j.locked_by.as_deref() == Some(worker)
        })
    }
}

/// The error recorded on a job dead-lettered because its lease expired on its last attempt.
const LEASE_EXPIRED_ON_LAST_ATTEMPT: &str = "lease expired on the last attempt";

fn holds_lease(job: &Job, now: Timestamp) -> bool {
    job.state == JobState::Running && job.locked_until.is_some_and(|until| until >= now)
}

/// Due and claimable: queued and due, or running with an expired lease.
fn claimable(job: &Job, now: Timestamp) -> bool {
    match job.state {
        JobState::Queued => job.run_at <= now,
        JobState::Running => !holds_lease(job, now),
        JobState::Succeeded | JobState::Dead => false,
    }
}

/// Since when a claimable job has waited: its `run_at`, or for a running job whose lease
/// expired, the lease's end.
fn ready_since(job: &Job) -> Timestamp {
    match job.state {
        JobState::Running => job.locked_until.unwrap_or(job.run_at),
        _ => job.run_at,
    }
}

#[async_trait]
impl JobQueue for FakeTx {
    async fn enqueue(&mut self, job: &NewJob) -> Result<JobId, AppError> {
        let now = self.now();
        let table = &mut self.state().jobs;
        if let Some(key) = &job.dedup_key
            && let Some(existing) = table.pending_with_key(job.tenant, &job.kind, key)
        {
            return Ok(existing);
        }
        if let Some(key) = &job.dedup_key {
            table.dedup_keys.insert(job.id, key.clone());
        }
        table.jobs.insert(
            job.id,
            Job {
                id: job.id,
                tenant: job.tenant,
                kind: job.kind.clone(),
                payload: job.payload.clone(),
                state: JobState::Queued,
                attempts: 0,
                max_attempts: job.max_attempts,
                run_at: job.run_at,
                locked_by: None,
                locked_until: None,
                last_error: None,
                created_at: now,
                updated_at: now,
                traceparent: crate::trace_context::current_valid(),
            },
        );
        Ok(job.id)
    }

    async fn claim(&mut self, claim: &Claim<'_>) -> Result<Option<Job>, AppError> {
        let table = &mut self.state().jobs;
        for limit in claim.kinds {
            table.bury_expired(limit, claim.now);
        }
        let open = |kind: &str| {
            claim
                .kinds
                .iter()
                .find(|k| k.kind == kind)
                .filter(|k| table.running(kind, claim.now) < k.max_running as usize)
        };
        let next = table
            .jobs
            .values()
            .filter(|j| claimable(j, claim.now))
            .filter_map(|j| open(&j.kind).map(|k| (j, k.max_attempts)))
            .min_by_key(|(j, _)| (j.run_at, j.id))
            .map(|(j, max_attempts)| (j.id, max_attempts));
        let Some((id, kind_max_attempts)) = next else {
            return Ok(None);
        };
        let job = table.jobs.get_mut(&id).ok_or_else(AppError::not_found)?;
        job.state = JobState::Running;
        job.attempts += 1;
        job.max_attempts = job.max_attempts.min(kind_max_attempts);
        job.locked_by = Some(claim.worker.to_owned());
        job.locked_until = Some(claim.lease_until);
        job.updated_at = claim.now;
        Ok(Some(job.clone()))
    }

    async fn heartbeat(
        &mut self,
        key: JobKey,
        worker: &str,
        lease_until: Timestamp,
    ) -> Result<bool, AppError> {
        Ok(match self.state().jobs.held_by(key, worker) {
            Some(job) => {
                job.locked_until = Some(lease_until);
                true
            }
            None => false,
        })
    }

    async fn succeed(
        &mut self,
        key: JobKey,
        worker: &str,
        now: Timestamp,
    ) -> Result<bool, AppError> {
        Ok(match self.state().jobs.held_by(key, worker) {
            Some(job) => {
                job.state = JobState::Succeeded;
                job.locked_by = None;
                job.locked_until = None;
                job.updated_at = now;
                true
            }
            None => false,
        })
    }

    async fn fail(
        &mut self,
        key: JobKey,
        worker: &str,
        error: &str,
        retry_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<JobState, AppError> {
        let job = self
            .state()
            .jobs
            .held_by(key, worker)
            .ok_or_else(AppError::not_found)?;
        job.last_error = Some(error.to_owned());
        job.locked_by = None;
        job.locked_until = None;
        job.updated_at = now;
        match retry_at.filter(|_| job.attempts < job.max_attempts) {
            Some(at) => {
                job.state = JobState::Queued;
                job.run_at = at;
            }
            None => job.state = JobState::Dead,
        }
        Ok(job.state)
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        state: JobState,
        kind: Option<&str>,
        page: &PageRequest,
    ) -> Result<Page<Job>, AppError> {
        let jobs: Vec<Job> = self
            .state()
            .jobs
            .jobs
            .values()
            .filter(|j| j.tenant == tenant && j.state == state)
            .filter(|j| kind.is_none_or(|k| j.kind == k))
            .cloned()
            .collect();
        Ok(paginate(jobs, page))
    }

    async fn stats(&mut self, now: Timestamp) -> Result<Vec<KindStats>, AppError> {
        let mut by_kind: BTreeMap<String, KindStats> = BTreeMap::new();
        for job in self.state().jobs.jobs.values() {
            let ready = claimable(job, now);
            let running = holds_lease(job, now);
            let dead = job.state == JobState::Dead;
            if !(ready || running || dead) {
                continue;
            }
            let stats = by_kind
                .entry(job.kind.clone())
                .or_insert_with(|| KindStats {
                    kind: job.kind.clone(),
                    ready: 0,
                    oldest_ready: None,
                    running: 0,
                    dead: 0,
                });
            if ready {
                let since = ready_since(job);
                stats.ready += 1;
                stats.oldest_ready = Some(stats.oldest_ready.map_or(since, |t| t.min(since)));
            }
            stats.running += u64::from(running);
            stats.dead += u64::from(dead);
        }
        Ok(by_kind.into_values().collect())
    }

    async fn is_pending(
        &mut self,
        tenant: TenantId,
        kind: &str,
        dedup_key: &str,
    ) -> Result<bool, AppError> {
        let table = &self.state().jobs;
        Ok(table.pending_with_key(tenant, kind, dedup_key).is_some())
    }

    async fn prune_succeeded(
        &mut self,
        tenant: TenantId,
        kind: &str,
        before: Timestamp,
        limit: u16,
    ) -> Result<u64, AppError> {
        let table = &mut self.state().jobs;
        let mut done: Vec<(Timestamp, JobId)> = table
            .jobs
            .values()
            .filter(|j| j.tenant == tenant && j.kind == kind && j.state == JobState::Succeeded)
            .filter(|j| j.updated_at < before)
            .map(|j| (j.updated_at, j.id))
            .collect();
        done.sort_unstable();
        done.truncate(usize::from(limit));
        for (_, id) in &done {
            table.jobs.remove(id);
            table.dedup_keys.remove(id);
        }
        Ok(done.len() as u64)
    }

    async fn requeue(
        &mut self,
        tenant: TenantId,
        id: JobId,
        now: Timestamp,
    ) -> Result<Option<Job>, AppError> {
        let jobs = &mut self.state().jobs.jobs;
        let Some(job) = jobs
            .get_mut(&id)
            .filter(|j| j.tenant == tenant && j.state == JobState::Dead)
        else {
            return Ok(None);
        };
        job.state = JobState::Queued;
        job.attempts = 0;
        job.run_at = now;
        job.updated_at = now;
        Ok(Some(job.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;
    use crate::ports::Clock;
    use crate::ports::job_queue::KindLimit;
    use crate::uow::UnitOfWork;
    use uuid::Uuid;

    fn job(world: &FakeWorld, n: u128) -> NewJob {
        NewJob {
            id: JobId::from_uuid(Uuid::from_u128(n)),
            tenant: world.tenant(),
            kind: "k".into(),
            payload: serde_json::json!({}),
            run_at: world.clock.now(),
            max_attempts: 2,
            dedup_key: None,
        }
    }

    #[tokio::test]
    async fn claims_respect_the_per_kind_cap_and_failures_dead_letter() {
        let world = FakeWorld::new();
        let now = world.clock.now();
        let lease = now + time::Duration::seconds(30);
        let kinds = [KindLimit {
            kind: "k".into(),
            max_running: 1,
            max_attempts: 5,
        }];
        let claim = |w: &'static str| Claim {
            worker: w,
            kinds: &kinds,
            now,
            lease_until: lease,
        };
        let mut tx = world.uow.begin().await.unwrap();
        for n in 1..=2 {
            tx.jobs().enqueue(&job(&world, n)).await.unwrap();
        }
        let first = tx.jobs().claim(&claim("w1")).await.unwrap().unwrap();
        assert!(
            tx.jobs().claim(&claim("w2")).await.unwrap().is_none(),
            "cap of 1"
        );

        let state = tx
            .jobs()
            .fail(first.key(), "w1", "boom", Some(now), now)
            .await
            .unwrap();
        assert_eq!(state, JobState::Queued);
        let again = tx.jobs().claim(&claim("w1")).await.unwrap().unwrap();
        assert_eq!((again.id, again.attempts), (first.id, 2));
        let state = tx
            .jobs()
            .fail(first.key(), "w1", "boom", Some(now), now)
            .await
            .unwrap();
        assert_eq!(state, JobState::Dead, "attempts used up");
    }

    #[tokio::test]
    async fn dedup_keys_are_scoped_to_the_tenant() {
        let world = FakeWorld::new();
        let other = TenantId::from_uuid(Uuid::from_u128(0xB));
        let keyed = |n, tenant| NewJob {
            tenant,
            dedup_key: Some("rotate".into()),
            ..job(&world, n)
        };
        let mut tx = world.uow.begin().await.unwrap();
        let a = tx.jobs().enqueue(&keyed(1, world.tenant())).await.unwrap();
        let again = tx.jobs().enqueue(&keyed(2, world.tenant())).await.unwrap();
        let b = tx.jobs().enqueue(&keyed(3, other)).await.unwrap();

        assert_eq!(again, a, "same tenant, kind and key is merged");
        assert_eq!(
            b,
            JobId::from_uuid(Uuid::from_u128(3)),
            "other tenant gets its own job"
        );
    }

    #[tokio::test]
    async fn acknowledgements_need_the_owning_tenant() {
        let world = FakeWorld::new();
        let now = world.clock.now();
        let kinds = [KindLimit {
            kind: "k".into(),
            max_running: 1,
            max_attempts: 5,
        }];
        let claim = Claim {
            worker: "w1",
            kinds: &kinds,
            now,
            lease_until: now,
        };
        let mut tx = world.uow.begin().await.unwrap();
        tx.jobs().enqueue(&job(&world, 1)).await.unwrap();
        let held = tx.jobs().claim(&claim).await.unwrap().unwrap();
        let foreign = JobKey {
            tenant: TenantId::from_uuid(Uuid::from_u128(0xB)),
            ..held.key()
        };

        assert!(!tx.jobs().heartbeat(foreign, "w1", now).await.unwrap());
        assert!(!tx.jobs().succeed(foreign, "w1", now).await.unwrap());
        assert!(tx.jobs().succeed(held.key(), "w1", now).await.unwrap());
    }

    #[tokio::test]
    async fn an_expired_lease_on_the_last_attempt_is_dead_lettered_not_reclaimed() {
        let world = FakeWorld::new();
        let now = world.clock.now();
        let later = now + time::Duration::seconds(60);
        let kinds = [KindLimit {
            kind: "k".into(),
            max_running: 1,
            max_attempts: 1,
        }];
        let claim = |at| Claim {
            worker: "w1",
            kinds: &kinds,
            now: at,
            lease_until: at + time::Duration::seconds(30),
        };
        let mut tx = world.uow.begin().await.unwrap();
        tx.jobs().enqueue(&job(&world, 1)).await.unwrap();
        let held = tx.jobs().claim(&claim(now)).await.unwrap().unwrap();
        assert_eq!(held.max_attempts, 1, "lowered to the kind's limit");

        assert!(tx.jobs().claim(&claim(later)).await.unwrap().is_none());
        let page = PageRequest::first(10);
        let dead = tx
            .jobs()
            .list(world.tenant(), JobState::Dead, None, &page)
            .await
            .unwrap();
        assert_eq!(dead.items.len(), 1);
        assert_eq!(
            dead.items[0].last_error.as_deref(),
            Some(LEASE_EXPIRED_ON_LAST_ATTEMPT)
        );
    }

    #[tokio::test]
    async fn prune_deletes_only_a_tenants_old_succeeded_jobs_of_a_kind() {
        let world = FakeWorld::new();
        let (a, b) = (world.tenant(), world.other_tenant());
        let start = world.clock.now();
        let mut ids = Vec::new();
        for (n, (tenant, kind)) in [(a, "t"), (a, "t"), (a, "t"), (a, "o"), (b, "t")]
            .into_iter()
            .enumerate()
        {
            let id = JobId::from_uuid(Uuid::from_u128(100 + n as u128));
            let shared = world.uow.shared_state();
            shared.lock().await.jobs.jobs.insert(
                id,
                Job {
                    id,
                    tenant,
                    kind: kind.into(),
                    payload: serde_json::json!({}),
                    state: JobState::Succeeded,
                    attempts: 1,
                    max_attempts: 3,
                    run_at: start,
                    locked_by: None,
                    locked_until: None,
                    last_error: None,
                    created_at: start,
                    updated_at: start + std::time::Duration::from_secs(n as u64),
                    traceparent: None,
                },
            );
            ids.push(id);
        }
        let mut tx = world.uow.begin().await.unwrap();
        let cut = start + std::time::Duration::from_secs(10);
        assert_eq!(tx.jobs().prune_succeeded(a, "t", cut, 2).await.unwrap(), 2);
        assert_eq!(
            tx.jobs().prune_succeeded(a, "t", start, 9).await.unwrap(),
            0
        );
        tx.commit().await.unwrap();
        let left: Vec<JobId> = world.uow.state().await.jobs.jobs.into_keys().collect();
        assert_eq!(left, ids[2..]);
    }
}
