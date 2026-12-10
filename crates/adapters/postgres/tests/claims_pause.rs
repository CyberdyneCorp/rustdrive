//! Paused job claims (phase 9, decision L16, task 5.3): an online move's `quiescing` pauses the
//! tenant's claims on its source (`tenant_residency.claims_paused_at`, 1203) so that the drain
//! under the fence finds no job running.
//!
//! - A queued job of a paused tenant is not claimed; another tenant's job is; a running job of
//!   the paused tenant whose lease expired is still reclaimed (it was already started, and
//!   `quiescing` waits for it either way). Resuming the claims lets the queued job run.
//! - Across a cut-over (the tenant copied to `s1`, `s1` active, `s0` departed with its claims
//!   still paused), the queued job is claimed exactly once, on `s1`, and never on `s0`.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise. Each test creates its
//! own databases and drops them at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::time::Duration;

use rustdrive_application::UnitOfWork;
use rustdrive_application::ports::job_queue::{Claim, Job, KindLimit, NewJob};
use rustdrive_application::ports::shard_move_control::ShardMoveControl;
use rustdrive_application::ports::tenant_mover::TenantMover;
use rustdrive_domain::{JobId, TenantId, Timestamp};
use rustdrive_postgres::catalog::PgShardMoveControl;
use rustdrive_postgres::{Database, PgUnitOfWork};
use uuid::Uuid;

use moves_support::{TestDb, execute, mover, set_residency, shard, shard_db, tenant};

const KIND: &str = "quiesce.test";
const LEASE: Duration = Duration::from_secs(60);
const NOW: Duration = Duration::ZERO;

fn new_job(tenant: TenantId) -> NewJob {
    NewJob {
        id: JobId::from_uuid(Uuid::now_v7()),
        tenant,
        kind: KIND.into(),
        payload: serde_json::json!({}),
        run_at: Timestamp::now_utc() - Duration::from_secs(1),
        max_attempts: 5,
        dedup_key: None,
    }
}

async fn enqueue(db: &Database, job: &NewJob) -> JobId {
    let mut tx = PgUnitOfWork::new(db).begin().await.unwrap();
    let id = tx.jobs().enqueue(job).await.unwrap();
    tx.commit().await.unwrap();
    id
}

/// Claims one job of [`KIND`] at `now`, in its own committed transaction, as a worker does.
async fn claim(db: &Database, worker: &str, now: Timestamp) -> Option<Job> {
    let kinds = [KindLimit {
        kind: KIND.into(),
        max_running: 10,
        max_attempts: 5,
    }];
    let mut tx = PgUnitOfWork::new(db).begin().await.unwrap();
    let job = tx
        .jobs()
        .claim(&Claim {
            worker,
            kinds: &kinds,
            now,
            lease_until: now + LEASE,
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    job
}

/// A tenant with only its `tenants` row, active on `db`.
async fn bare_tenant(db: &TestDb, n: u128) -> TenantId {
    let id = tenant(n);
    let sql = format!(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ('{0}', 'org-{0}', 'Org', '{1:x}', 'k', '\\x00', '\\x00', '\\x00')",
        id.as_uuid(),
        n
    );
    execute(db, &sql).await;
    set_residency(db, id, "active", NOW).await;
    id
}

fn control(shards: &[(&str, &TestDb)]) -> PgShardMoveControl {
    PgShardMoveControl::new(
        shards
            .iter()
            .map(|(id, db)| (shard(id), db.db.clone()))
            .collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn a_paused_tenants_queued_job_waits_and_a_started_one_is_reclaimed() {
    let Some(s0) = shard_db().await else { return };
    let (paused, other) = (bare_tenant(&s0, 0x51).await, bare_tenant(&s0, 0x52).await);
    let control = control(&[("s0", &s0)]);
    let started = enqueue(&s0, &new_job(paused)).await;
    let t0 = Timestamp::now_utc();
    let running = claim(&s0, "w1", t0).await.unwrap();
    assert_eq!(running.id, started, "claimed before the pause");
    let queued = enqueue(&s0, &new_job(paused)).await;
    let neighbour = enqueue(&s0, &new_job(other)).await;

    control
        .pause_claims(&shard("s0"), paused, true)
        .await
        .unwrap();
    let next = claim(&s0, "w2", t0).await.unwrap();
    assert_eq!(next.id, neighbour, "another tenant's job runs");
    assert!(claim(&s0, "w2", t0).await.is_none(), "the queued job waits");
    let mut tx = PgUnitOfWork::new(&s0).begin().await.unwrap();
    assert!(tx.jobs().succeed(next.key(), "w2", t0).await.unwrap());
    tx.commit().await.unwrap();

    // The first job's worker died: its expired lease is reclaimed although claims are paused.
    let expired = t0 + LEASE + Duration::from_secs(1);
    let reclaimed = claim(&s0, "w3", expired).await.unwrap();
    assert_eq!((reclaimed.id, reclaimed.attempts), (started, 2));
    assert!(claim(&s0, "w3", expired).await.is_none());

    control
        .pause_claims(&shard("s0"), paused, false)
        .await
        .unwrap();
    let resumed = claim(&s0, "w4", expired).await.unwrap();
    assert_eq!(resumed.id, queued, "runs once the claims resume");
}

#[tokio::test]
async fn a_paused_tenants_queued_job_runs_once_on_the_destination_after_cut_over() {
    let Some(s0) = shard_db().await else { return };
    let Some(s1) = shard_db().await else { return };
    let moved = bare_tenant(&s0, 0x61).await;
    let control = control(&[("s0", &s0), ("s1", &s1)]);
    let job = enqueue(&s0, &new_job(moved)).await;
    control
        .pause_claims(&shard("s0"), moved, true)
        .await
        .unwrap();
    let now = Timestamp::now_utc();
    assert!(
        claim(&s0, "w1", now).await.is_none(),
        "paused on the source"
    );

    // The cut-over as far as the claim sees it: the rows on `s1`, `s1` active, `s0` departed
    // (its claims still paused: cut-over clears them, but a departed tenant is never claimed).
    set_residency(&s0, moved, "fenced", NOW).await;
    set_residency(&s1, moved, "importing", NOW).await;
    let copier = mover(&[("s0", &s0), ("s1", &s1)], Duration::from_hours(24)).await;
    for table in ["tenants", "jobs"] {
        copier
            .copy_table(&shard("s0"), &shard("s1"), moved, table)
            .await
            .unwrap();
    }
    set_residency(&s1, moved, "active", NOW).await;
    set_residency(&s0, moved, "departed", NOW).await;

    assert!(claim(&s0, "w1", now).await.is_none(), "never on the source");
    let ran = claim(&s1, "w2", now).await.unwrap();
    assert_eq!((ran.id, ran.attempts), (job, 1));
    assert!(claim(&s1, "w3", now).await.is_none(), "exactly once");
    assert!(claim(&s0, "w1", now).await.is_none());
}
