//! `JobQueue`: the durable job queue in the `jobs` table (task 9.1).
//!
//! - **Claims** pick the oldest due job (`queued` and due, or `running` with an expired lease)
//!   with `FOR UPDATE SKIP LOCKED`, so concurrent workers never take the same row. A job whose
//!   lease expired on its last attempt is dead-lettered first instead of being reclaimed, so a
//!   job that kills its worker is not retried forever. A claim lowers the job's `max_attempts`
//!   to its kind's.
//! - **Per-kind caps** hold across every node: before counting running jobs, a claim takes a
//!   transaction-scoped advisory lock per kind it handles (in key order, so claimers never
//!   deadlock). Claims of the same kinds are serialized for the few milliseconds of the claim,
//!   and the count each one sees includes the previous claim. The caller must commit the claim
//!   transaction promptly: the locks are held until then.
//! - **Acknowledgements** (`heartbeat`, `succeed`, `fail`) only touch a job still `running`
//!   under the caller's `worker` name, so a worker whose lease expired and was reclaimed cannot
//!   overwrite the new holder's state.
//! - **Residency** (phase 8, T5): claims and dead-lettering take only jobs of tenants `active`
//!   on this shard, and the claim passes the tenant gate (`rustdrive_gate_tenant`) in its own
//!   transaction, so a fence waits for it and no job of an `importing`, `fenced` or `departed`
//!   tenant starts here. A claim whose job's tenant was fenced meanwhile returns nothing.
//! - **Paused claims** (phase 9, L16): a queued job of a tenant whose claims an online move
//!   paused (`tenant_residency.claims_paused_at`, 1203) is not claimed; it waits, and runs where
//!   the tenant is next active with claims allowed (the destination after cut-over, the source
//!   after an unfence or an abort). A running job whose lease expired is still reclaimed: it
//!   was already started, and the move's `quiescing` waits for it to finish either way.
//! - **Trace context** (phase 7, S13): `enqueue` stores the current span's `traceparent`, so the
//!   worker that runs the job continues the request's trace.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::JobQueue;
use rustdrive_application::ports::job_queue::{Claim, Job, JobKey, JobState, KindStats, NewJob};
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::trace_context;
use rustdrive_domain::{JobId, TenantId, Timestamp};
use serde_json::Value;
use uuid::Uuid;

use crate::error::db_err;
use crate::singleton::{JOB_KIND_NAMESPACE, lock_key};
use crate::tx::PgTx;

/// A `jobs` row as selected.
struct JobRow {
    tenant_id: Uuid,
    id: Uuid,
    kind: String,
    payload: Value,
    state: String,
    attempts: i32,
    max_attempts: i32,
    run_at: Timestamp,
    locked_by: Option<String>,
    locked_until: Option<Timestamp>,
    last_error: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
    traceparent: Option<String>,
}

impl TryFrom<JobRow> for Job {
    type Error = AppError;

    fn try_from(row: JobRow) -> Result<Self, AppError> {
        Ok(Job {
            id: JobId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            kind: row.kind,
            payload: row.payload,
            state: parse_state(&row.state)?,
            attempts: to_u32(row.attempts),
            max_attempts: to_u32(row.max_attempts),
            run_at: row.run_at,
            locked_by: row.locked_by,
            locked_until: row.locked_until,
            last_error: row.last_error,
            created_at: row.created_at,
            updated_at: row.updated_at,
            traceparent: row.traceparent,
        })
    }
}

fn parse_state(state: &str) -> Result<JobState, AppError> {
    match state {
        "queued" => Ok(JobState::Queued),
        "running" => Ok(JobState::Running),
        "succeeded" => Ok(JobState::Succeeded),
        "dead" => Ok(JobState::Dead),
        other => Err(AppError::internal(format!("unknown job state `{other}`"))),
    }
}

/// The columns are `CHECK`ed non-negative.
fn to_u32(n: i32) -> u32 {
    u32::try_from(n).unwrap_or_default()
}

fn to_i32(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// A unique-index violation (SQLSTATE 23505).
fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"))
}

impl PgTx {
    /// The tenant's queued or running job with this kind and dedup key.
    async fn pending_with_key(
        &mut self,
        tenant: TenantId,
        kind: &str,
        key: &str,
    ) -> Result<Option<JobId>, AppError> {
        let id = sqlx::query_scalar!(
            r#"SELECT id FROM jobs
               WHERE tenant_id = $1 AND kind = $2 AND dedup_key = $3
                 AND state IN ('queued', 'running')"#,
            tenant.as_uuid(),
            kind,
            key,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(id.map(JobId::from_uuid))
    }

    /// Inserts `job`; `None` when its dedup key is already taken.
    async fn insert_job(
        &mut self,
        job: &NewJob,
        now: Timestamp,
    ) -> Result<Option<JobId>, AppError> {
        let id = sqlx::query_scalar!(
            r#"INSERT INTO jobs (tenant_id, id, kind, payload, max_attempts, run_at, dedup_key,
                                 created_at, updated_at, traceparent)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9)
               ON CONFLICT (tenant_id, kind, dedup_key)
                   WHERE dedup_key IS NOT NULL AND state IN ('queued', 'running')
                   DO NOTHING
               RETURNING id"#,
            job.tenant.as_uuid(),
            job.id.as_uuid(),
            job.kind,
            job.payload,
            to_i32(job.max_attempts.max(1)),
            job.run_at,
            job.dedup_key,
            now,
            // Well formed only: the column's `CHECK` must never fail a commit over telemetry.
            trace_context::current_valid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(id.map(JobId::from_uuid))
    }

    /// Serializes claims per kind across every node (see the module docs).
    async fn lock_kinds(&mut self, kinds: &[String]) -> Result<(), AppError> {
        let mut keys: Vec<i32> = kinds.iter().map(|k| lock_key(k)).collect();
        keys.sort_unstable();
        keys.dedup();
        for key in keys {
            sqlx::query_scalar!(
                r#"SELECT 1 AS "locked!" FROM pg_advisory_xact_lock($1, $2)"#,
                JOB_KIND_NAMESPACE,
                key,
            )
            .fetch_one(self.conn())
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }

    /// Dead-letters running jobs of the claimed kinds whose lease expired on their last attempt.
    /// The rows are picked in a materialized CTE first, so the tenant gate runs once per picked
    /// row, never once per scanned job (see `residency.rs`).
    async fn bury_expired(
        &mut self,
        kinds: &[String],
        max_attempts: &[i32],
        now: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"WITH expired AS MATERIALIZED (
                   SELECT e.tenant_id, e.id FROM jobs e
                   JOIN unnest($1::text[], $2::int4[]) AS c (kind, max_attempts)
                     ON e.kind = c.kind
                   WHERE e.state = 'running' AND e.locked_until < $3
                     AND e.attempts >= LEAST(e.max_attempts, c.max_attempts)
                     AND e.tenant_id IN (SELECT tenant_id FROM tenant_residency
                                         WHERE state = 'active'))
               UPDATE jobs j
               SET state = 'dead', last_error = 'lease expired on the last attempt',
                   locked_by = NULL, locked_until = NULL, updated_at = $3
               FROM expired x
               WHERE j.tenant_id = x.tenant_id AND j.id = x.id
                 AND j.state = 'running' AND j.locked_until < $3
                 AND rustdrive_gate_tenant(x.tenant_id, false)"#,
            kinds,
            max_attempts,
            now,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// The database's clock, for timestamps the caller does not supply.
    async fn db_now(&mut self) -> Result<Timestamp, AppError> {
        sqlx::query_scalar!(r#"SELECT now() AS "now!""#)
            .fetch_one(self.conn())
            .await
            .map_err(db_err)
    }
}

#[async_trait]
impl JobQueue for PgTx {
    async fn enqueue(&mut self, job: &NewJob) -> Result<JobId, AppError> {
        let now = self.db_now().await?;
        // A dedup race (the holder finishes between the insert and the lookup) is retried once.
        for _ in 0..2 {
            if let Some(id) = self.insert_job(job, now).await? {
                return Ok(id);
            }
            let key = job.dedup_key.as_deref().unwrap_or_default();
            if let Some(id) = self.pending_with_key(job.tenant, &job.kind, key).await? {
                return Ok(id);
            }
        }
        Err(AppError::conflict(
            "a job with the same deduplication key keeps changing state; retry",
        ))
    }

    async fn is_pending(
        &mut self,
        tenant: TenantId,
        kind: &str,
        dedup_key: &str,
    ) -> Result<bool, AppError> {
        let found = self.pending_with_key(tenant, kind, dedup_key).await?;
        Ok(found.is_some())
    }

    async fn claim(&mut self, claim: &Claim<'_>) -> Result<Option<Job>, AppError> {
        if claim.kinds.is_empty() {
            return Ok(None);
        }
        let kinds: Vec<String> = claim.kinds.iter().map(|k| k.kind.clone()).collect();
        let caps: Vec<i32> = claim.kinds.iter().map(|k| to_i32(k.max_running)).collect();
        let attempts: Vec<i32> = claim.kinds.iter().map(|k| to_i32(k.max_attempts)).collect();
        self.lock_kinds(&kinds).await?;
        self.bury_expired(&kinds, &attempts, claim.now).await?;
        let row = sqlx::query_as!(
            JobRow,
            r#"WITH caps AS (
                   SELECT kind, cap, max_attempts
                   FROM unnest($1::text[], $2::int4[], $6::int4[]) AS c (kind, cap, max_attempts)
               ),
               busy AS (
                   SELECT kind, count(*) AS running FROM jobs
                   WHERE state = 'running' AND locked_until >= $3 AND kind = ANY ($1)
                   GROUP BY kind
               ),
               next AS (
                   SELECT j.tenant_id, j.id, c.max_attempts AS kind_max_attempts FROM jobs j
                   JOIN caps c ON c.kind = j.kind
                   LEFT JOIN busy b ON b.kind = j.kind
                   WHERE COALESCE(b.running, 0) < c.cap
                     AND j.tenant_id IN (SELECT tenant_id FROM tenant_residency
                                         WHERE state = 'active')
                     AND (j.state = 'running'
                          OR j.tenant_id NOT IN (SELECT tenant_id FROM tenant_residency
                                                 WHERE claims_paused_at IS NOT NULL))
                     AND ((j.state = 'queued' AND j.run_at <= $3)
                          OR (j.state = 'running' AND j.locked_until < $3
                              AND j.attempts < LEAST(j.max_attempts, c.max_attempts)))
                   ORDER BY j.run_at, j.id
                   LIMIT 1
                   FOR UPDATE OF j SKIP LOCKED
               )
               UPDATE jobs SET state = 'running', attempts = jobs.attempts + 1,
                               max_attempts = LEAST(jobs.max_attempts, next.kind_max_attempts),
                               locked_by = $4, locked_until = $5, updated_at = $3
               FROM next
               WHERE jobs.tenant_id = next.tenant_id AND jobs.id = next.id
                 AND rustdrive_gate_tenant(next.tenant_id, false)
               RETURNING jobs.tenant_id, jobs.id, jobs.kind, jobs.payload, jobs.state,
                         jobs.attempts, jobs.max_attempts, jobs.run_at, jobs.locked_by,
                         jobs.locked_until, jobs.last_error, jobs.created_at, jobs.updated_at,
                         jobs.traceparent"#,
            &kinds,
            &caps,
            claim.now,
            claim.worker,
            claim.lease_until,
            &attempts,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Job::try_from).transpose()
    }

    async fn heartbeat(
        &mut self,
        job: JobKey,
        worker: &str,
        lease_until: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE jobs SET locked_until = $4
               WHERE tenant_id = $1 AND id = $2 AND state = 'running' AND locked_by = $3"#,
            job.tenant.as_uuid(),
            job.id.as_uuid(),
            worker,
            lease_until,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn succeed(
        &mut self,
        job: JobKey,
        worker: &str,
        now: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE jobs SET state = 'succeeded', locked_by = NULL, locked_until = NULL,
                               updated_at = $4
               WHERE tenant_id = $1 AND id = $2 AND state = 'running' AND locked_by = $3"#,
            job.tenant.as_uuid(),
            job.id.as_uuid(),
            worker,
            now,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn fail(
        &mut self,
        job: JobKey,
        worker: &str,
        error: &str,
        retry_at: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<JobState, AppError> {
        let state = sqlx::query_scalar!(
            r#"UPDATE jobs
               SET state = CASE WHEN $5::timestamptz IS NOT NULL AND attempts < max_attempts
                                THEN 'queued' ELSE 'dead' END,
                   run_at = CASE WHEN $5::timestamptz IS NOT NULL AND attempts < max_attempts
                                 THEN $5 ELSE run_at END,
                   last_error = $4, locked_by = NULL, locked_until = NULL, updated_at = $6
               WHERE tenant_id = $1 AND id = $2 AND state = 'running' AND locked_by = $3
               RETURNING state"#,
            job.tenant.as_uuid(),
            job.id.as_uuid(),
            worker,
            error,
            retry_at,
            now,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        state
            .as_deref()
            .map_or_else(|| Err(AppError::not_found()), parse_state)
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        state: JobState,
        kind: Option<&str>,
        page: &PageRequest,
    ) -> Result<Page<Job>, AppError> {
        let after = page
            .after
            .as_ref()
            .map(|c| Uuid::parse_str(&c.0))
            .transpose()
            .map_err(|_| AppError::invalid("invalid page position"))?;
        let rows = sqlx::query_as!(
            JobRow,
            r#"SELECT tenant_id, id, kind, payload, state, attempts, max_attempts, run_at,
                      locked_by, locked_until, last_error, created_at, updated_at, traceparent
               FROM jobs
               WHERE tenant_id = $1 AND state = $2
                 AND ($3::text IS NULL OR kind = $3)
                 AND ($4::uuid IS NULL OR id > $4)
               ORDER BY id
               LIMIT $5"#,
            tenant.as_uuid(),
            state.as_str(),
            kind,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut jobs = rows
            .into_iter()
            .map(Job::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let next = (jobs.len() > page.limit_usize()).then(|| {
            jobs.truncate(page.limit_usize());
            jobs.last().map(|j| PageCursor(j.id.to_string()))
        });
        Ok(Page {
            items: jobs,
            next: next.flatten(),
        })
    }

    /// One grouped scan of the unfinished and dead jobs (the queue metrics refresh it at most
    /// every 15 s per worker node).
    async fn stats(&mut self, now: Timestamp) -> Result<Vec<KindStats>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT kind AS "kind!",
                      count(*) FILTER (WHERE (state = 'queued' AND run_at <= $1)
                                          OR (state = 'running' AND locked_until < $1))
                          AS "ready!",
                      min(CASE WHEN state = 'queued' THEN run_at ELSE locked_until END)
                          FILTER (WHERE (state = 'queued' AND run_at <= $1)
                                     OR (state = 'running' AND locked_until < $1))
                          AS oldest_ready,
                      count(*) FILTER (WHERE state = 'running' AND locked_until >= $1)
                          AS "running!",
                      count(*) FILTER (WHERE state = 'dead') AS "dead!"
               FROM jobs
               WHERE state IN ('queued', 'running', 'dead')
               GROUP BY kind
               ORDER BY kind"#,
            now,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let count = |n: i64| u64::try_from(n).unwrap_or(0);
        Ok(rows
            .into_iter()
            .map(|row| KindStats {
                kind: row.kind,
                ready: count(row.ready),
                oldest_ready: row.oldest_ready,
                running: count(row.running),
                dead: count(row.dead),
            })
            .filter(|s| s.ready + s.running + s.dead > 0)
            .collect())
    }

    /// The batch is chosen once (a materialized CTE): an `IN (… LIMIT …)` subquery may be
    /// evaluated again per row and delete more than the limit.
    async fn prune_succeeded(
        &mut self,
        tenant: TenantId,
        kind: &str,
        before: Timestamp,
        limit: u16,
    ) -> Result<u64, AppError> {
        let done = sqlx::query!(
            r#"WITH doomed AS MATERIALIZED (
                   SELECT id FROM jobs
                   WHERE tenant_id = $1 AND state = 'succeeded' AND kind = $2
                     AND updated_at < $3
                   ORDER BY updated_at, id
                   LIMIT $4
                   FOR UPDATE SKIP LOCKED)
               DELETE FROM jobs j USING doomed d
               WHERE j.tenant_id = $1 AND j.id = d.id"#,
            tenant.as_uuid(),
            kind,
            before,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }

    async fn requeue(
        &mut self,
        tenant: TenantId,
        id: JobId,
        now: Timestamp,
    ) -> Result<Option<Job>, AppError> {
        let row = sqlx::query_as!(
            JobRow,
            r#"UPDATE jobs SET state = 'queued', attempts = 0, run_at = $3, updated_at = $3
               WHERE tenant_id = $1 AND id = $2 AND state = 'dead'
               RETURNING tenant_id, id, kind, payload, state, attempts, max_attempts, run_at,
                         locked_by, locked_until, last_error, created_at, updated_at,
                         traceparent"#,
            tenant.as_uuid(),
            id.as_uuid(),
            now,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(|err| {
            if is_unique_violation(&err) {
                AppError::conflict("an equivalent job is already queued or running")
            } else {
                db_err(err)
            }
        })?;
        row.map(Job::try_from).transpose()
    }
}
