//! The Postgres job queue and singleton locks (tasks 9.1, 9.2).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::job_queue::{Claim, Job, JobState, KindLimit, NewJob};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{JobId, TenantId, Timestamp};
use rustdrive_postgres::{Database, DbSettings, PgSingletonLock, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

/// A migrated fresh database and its URL (for a second pool acting as another node).
async fn fresh_db(max_connections: u32) -> Option<(TestDb, String)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_jobs_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    let db = pool(&url, max_connections);
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    db.migrate().await.unwrap();
    Some((db, url))
}

/// A pool on `url`: each one acts as a separate node.
fn pool(url: &str, max_connections: u32) -> Database {
    Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections,
    })
    .unwrap()
}

async fn seed_tenant(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(format!("{n:x}"))
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

fn new_job(tenant: TenantId, kind: &str, max_attempts: u32) -> NewJob {
    NewJob {
        id: JobId::from_uuid(Uuid::now_v7()),
        tenant,
        kind: kind.into(),
        payload: serde_json::json!({"n": 1}),
        run_at: Timestamp::now_utc() - Duration::from_secs(1),
        max_attempts,
        dedup_key: None,
    }
}

async fn enqueue(uow: &PgUnitOfWork, job: &NewJob) -> JobId {
    let mut tx = uow.begin().await.unwrap();
    let id = tx.jobs().enqueue(job).await.unwrap();
    tx.commit().await.unwrap();
    id
}

fn limits(kind: &str, max_running: u32) -> Vec<KindLimit> {
    vec![KindLimit {
        kind: kind.into(),
        max_running,
        max_attempts: 100,
    }]
}

/// Claims in its own committed transaction, as the worker does.
async fn claim(
    uow: &PgUnitOfWork,
    worker: &str,
    kinds: &[KindLimit],
    now: Timestamp,
    lease: Duration,
) -> Option<Job> {
    let mut tx = uow.begin().await.unwrap();
    let job = tx
        .jobs()
        .claim(&Claim {
            worker,
            kinds,
            now,
            lease_until: now + lease,
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();
    job
}

const LEASE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn enqueue_follows_its_transaction_and_dedups_per_tenant() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);

    let mut tx = uow.begin().await.unwrap();
    tx.jobs().enqueue(&new_job(tenant, "k", 3)).await.unwrap();
    tx.rollback().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0, "a rolled-back change leaves no job");

    let keyed = |n: &str| NewJob {
        dedup_key: Some(n.into()),
        ..new_job(tenant, "k", 3)
    };
    let first = enqueue(&uow, &keyed("rotate")).await;
    let again = enqueue(&uow, &keyed("rotate")).await;
    let other = enqueue(&uow, &keyed("other")).await;
    assert_eq!(again, first);
    assert_ne!(other, first);

    let job = claim(&uow, "w1", &limits("k", 5), Timestamp::now_utc(), LEASE).await;
    assert_eq!(job.unwrap().payload, serde_json::json!({"n": 1}));
}

/// A key is pending while its job is queued or runs, for its tenant and kind only.
#[tokio::test]
async fn a_key_is_pending_until_its_job_ended() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let (tenant, other) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let pending = async |tenant, kind: &str, key: &str| {
        let mut tx = uow.begin().await.unwrap();
        tx.jobs().is_pending(tenant, kind, key).await.unwrap()
    };
    assert!(!pending(tenant, "k", "one").await);
    let job = NewJob {
        dedup_key: Some("one".into()),
        ..new_job(tenant, "k", 3)
    };
    enqueue(&uow, &job).await;
    assert!(pending(tenant, "k", "one").await, "ready");
    assert!(!pending(other, "k", "one").await, "another tenant's");
    assert!(!pending(tenant, "j", "one").await, "another kind");
    assert!(!pending(tenant, "k", "two").await, "another key");
    let now = Timestamp::now_utc();
    let claimed = claim(&uow, "w1", &limits("k", 5), now, LEASE).await;
    assert!(pending(tenant, "k", "one").await, "running");
    let mut tx = uow.begin().await.unwrap();
    let done = tx.jobs().succeed(claimed.unwrap().key(), "w1", now).await;
    assert!(done.unwrap());
    tx.commit().await.unwrap();
    assert!(!pending(tenant, "k", "one").await, "succeeded");
}

#[tokio::test]
async fn racing_workers_claim_each_job_exactly_once() {
    let Some((db, _)) = fresh_db(12).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    let mut queued = BTreeSet::new();
    for _ in 0..40 {
        queued.insert(enqueue(&uow, &new_job(tenant, "k", 3)).await);
    }

    let mut workers = tokio::task::JoinSet::new();
    for w in 0..8 {
        let uow = uow.clone();
        workers.spawn(async move {
            let kinds = limits("k", 1000);
            let mut mine = Vec::new();
            while let Some(job) =
                claim(&uow, &format!("w{w}"), &kinds, Timestamp::now_utc(), LEASE).await
            {
                mine.push(job.id);
            }
            mine
        });
    }
    let mut claimed = Vec::new();
    while let Some(mine) = workers.join_next().await {
        claimed.extend(mine.unwrap());
    }
    let unique: BTreeSet<JobId> = claimed.iter().copied().collect();
    assert_eq!(claimed.len(), 40, "no job claimed twice");
    assert_eq!(unique, queued, "every job claimed");
}

#[tokio::test]
async fn an_expired_lease_is_reclaimed_and_the_old_holder_is_shut_out() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    enqueue(&uow, &new_job(tenant, "k", 3)).await;
    let kinds = limits("k", 1);
    let t0 = Timestamp::now_utc();
    let lease = Duration::from_secs(5);

    let stale = claim(&uow, "w1", &kinds, t0, lease).await.unwrap();
    assert!(
        claim(&uow, "w2", &kinds, t0 + Duration::from_secs(4), lease)
            .await
            .is_none(),
        "still leased"
    );
    let later = t0 + Duration::from_secs(6);
    let taken = claim(&uow, "w2", &kinds, later, lease).await.unwrap();
    assert_eq!((taken.id, taken.attempts), (stale.id, 2));
    assert_eq!(taken.locked_by.as_deref(), Some("w2"));

    let mut tx = uow.begin().await.unwrap();
    assert!(
        !tx.jobs()
            .heartbeat(stale.key(), "w1", later + lease)
            .await
            .unwrap()
    );
    assert!(!tx.jobs().succeed(stale.key(), "w1", later).await.unwrap());
    let err = tx
        .jobs()
        .fail(stale.key(), "w1", "late", None, later)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert!(
        tx.jobs()
            .heartbeat(taken.key(), "w2", later + lease)
            .await
            .unwrap()
    );
    assert!(tx.jobs().succeed(taken.key(), "w2", later).await.unwrap());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_lease_expiring_on_the_last_attempt_dead_letters_the_job() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    // The job allows 100 attempts, but its kind only one.
    let id = enqueue(&uow, &new_job(tenant, "k", 100)).await;
    let kinds = vec![KindLimit {
        kind: "k".into(),
        max_running: 1,
        max_attempts: 1,
    }];
    let t0 = Timestamp::now_utc();
    let lease = Duration::from_secs(5);

    let held = claim(&uow, "w1", &kinds, t0, lease).await.unwrap();
    assert_eq!(
        (held.attempts, held.max_attempts),
        (1, 1),
        "lowered to the kind's"
    );
    // The worker dies: its lease runs out without a heartbeat.
    let later = t0 + Duration::from_secs(6);
    assert!(
        claim(&uow, "w2", &kinds, later, lease).await.is_none(),
        "not reclaimed"
    );

    let mut tx = uow.begin().await.unwrap();
    let dead = tx
        .jobs()
        .list(tenant, JobState::Dead, None, &PageRequest::first(10))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(dead.items.len(), 1);
    let job = &dead.items[0];
    assert_eq!(
        (job.id, job.attempts, job.locked_by.as_deref()),
        (id, 1, None)
    );
    assert_eq!(
        job.last_error.as_deref(),
        Some("lease expired on the last attempt")
    );
    assert!(
        claim(&uow, "w2", &kinds, later + Duration::from_secs(60), lease)
            .await
            .is_none(),
        "never claimed again"
    );
}

#[tokio::test]
async fn an_expired_lease_with_attempts_left_is_reclaimed_not_buried() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    enqueue(&uow, &new_job(tenant, "k", 2)).await;
    let kinds = limits("k", 1);
    let t0 = Timestamp::now_utc();
    let lease = Duration::from_secs(5);

    claim(&uow, "w1", &kinds, t0, lease).await.unwrap();
    let t1 = t0 + Duration::from_secs(6);
    let second = claim(&uow, "w2", &kinds, t1, lease).await.unwrap();
    assert_eq!((second.attempts, second.max_attempts), (2, 2));
    let t2 = t1 + Duration::from_secs(6);
    assert!(claim(&uow, "w3", &kinds, t2, lease).await.is_none());

    let mut tx = uow.begin().await.unwrap();
    let dead = tx
        .jobs()
        .list(tenant, JobState::Dead, None, &PageRequest::first(10))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(dead.items.len(), 1, "the job's own limit applies too");
}

#[tokio::test]
async fn a_kind_limited_to_two_never_runs_more_than_two_across_four_workers() {
    let Some((db, _)) = fresh_db(12).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    for _ in 0..10 {
        enqueue(&uow, &new_job(tenant, "limited", 3)).await;
    }
    enqueue(&uow, &new_job(tenant, "free", 3)).await;

    // Rounds of four racing workers; between rounds the running jobs finish.
    let mut finished = 0;
    while finished < 10 {
        let mut workers = tokio::task::JoinSet::new();
        for w in 0..4 {
            let uow = uow.clone();
            workers.spawn(async move {
                let kinds = limits("limited", 2);
                claim(&uow, &format!("w{w}"), &kinds, Timestamp::now_utc(), LEASE).await
            });
        }
        let mut round = Vec::new();
        while let Some(job) = workers.join_next().await {
            round.extend(job.unwrap());
        }
        let running: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = 'limited' AND state = 'running'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(running <= 2, "{running} running at once");
        assert_eq!(round.len(), 2, "both slots filled");
        let mut tx = uow.begin().await.unwrap();
        for job in &round {
            let worker = job.locked_by.clone().unwrap();
            assert!(
                tx.jobs()
                    .succeed(job.key(), &worker, Timestamp::now_utc())
                    .await
                    .unwrap()
            );
        }
        tx.commit().await.unwrap();
        finished += round.len();
    }

    let other = claim(&uow, "w9", &limits("free", 1), Timestamp::now_utc(), LEASE).await;
    assert!(other.is_some(), "other kinds have their own cap");
}

#[tokio::test]
async fn a_job_failing_every_attempt_is_dead_lettered_and_can_be_requeued() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let foreign = seed_tenant(&db, 0xB).await;
    let uow = PgUnitOfWork::new(&db);
    let id = enqueue(&uow, &new_job(tenant, "k", 2)).await;
    let kinds = limits("k", 1);

    for (attempt, expected) in [(1, JobState::Queued), (2, JobState::Dead)] {
        let now = Timestamp::now_utc();
        let job = claim(&uow, "w1", &kinds, now, LEASE).await.unwrap();
        assert_eq!(job.attempts, attempt);
        let mut tx = uow.begin().await.unwrap();
        let state = tx
            .jobs()
            .fail(job.key(), "w1", &format!("boom {attempt}"), Some(now), now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(state, expected);
    }
    assert!(
        claim(&uow, "w1", &kinds, Timestamp::now_utc(), LEASE)
            .await
            .is_none()
    );

    let mut tx = uow.begin().await.unwrap();
    let page = PageRequest::first(10);
    let dead = tx
        .jobs()
        .list(tenant, JobState::Dead, None, &page)
        .await
        .unwrap();
    assert_eq!(dead.items.len(), 1);
    assert_eq!(dead.items[0].last_error.as_deref(), Some("boom 2"));
    let none = tx
        .jobs()
        .list(foreign, JobState::Dead, None, &page)
        .await
        .unwrap();
    assert!(none.items.is_empty(), "tenant-scoped");

    let now = Timestamp::now_utc();
    assert!(tx.jobs().requeue(foreign, id, now).await.unwrap().is_none());
    let requeued = tx.jobs().requeue(tenant, id, now).await.unwrap().unwrap();
    assert_eq!((requeued.state, requeued.attempts), (JobState::Queued, 0));
    assert!(
        tx.jobs().requeue(tenant, id, now).await.unwrap().is_none(),
        "not dead"
    );
    tx.commit().await.unwrap();
    assert!(
        claim(&uow, "w1", &kinds, Timestamp::now_utc(), LEASE)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn a_failure_without_retry_time_dead_letters_at_once() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    enqueue(&uow, &new_job(tenant, "k", 5)).await;
    let now = Timestamp::now_utc();
    let job = claim(&uow, "w1", &limits("k", 1), now, LEASE)
        .await
        .unwrap();
    let mut tx = uow.begin().await.unwrap();
    let state = tx
        .jobs()
        .fail(job.key(), "w1", "bad", None, now)
        .await
        .unwrap();
    assert_eq!(state, JobState::Dead);
}

#[tokio::test]
async fn requeue_conflicts_with_a_pending_job_of_the_same_dedup_key() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    let keyed = || NewJob {
        dedup_key: Some("rotate".into()),
        ..new_job(tenant, "k", 1)
    };
    let dead = enqueue(&uow, &keyed()).await;
    let now = Timestamp::now_utc();
    let job = claim(&uow, "w1", &limits("k", 1), now, LEASE)
        .await
        .unwrap();
    let mut tx = uow.begin().await.unwrap();
    tx.jobs()
        .fail(job.key(), "w1", "x", None, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let fresh = enqueue(&uow, &keyed()).await;
    assert_ne!(fresh, dead, "the dead job no longer holds the key");

    let mut tx = uow.begin().await.unwrap();
    let err = tx.jobs().requeue(tenant, dead, now).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn listing_pages_by_id_and_filters_by_kind() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    let mut ids = Vec::new();
    for kind in ["a", "a", "a", "b"] {
        ids.push(enqueue(&uow, &new_job(tenant, kind, 1)).await);
    }
    let mut tx = uow.begin().await.unwrap();
    let first = tx
        .jobs()
        .list(tenant, JobState::Queued, Some("a"), &PageRequest::first(2))
        .await
        .unwrap();
    let next = first.next.clone().unwrap();
    let second = tx
        .jobs()
        .list(
            tenant,
            JobState::Queued,
            Some("a"),
            &PageRequest::after(next, 2),
        )
        .await
        .unwrap();
    let listed: Vec<JobId> = first
        .items
        .iter()
        .chain(&second.items)
        .map(|j| j.id)
        .collect();
    assert_eq!(listed, ids[..3]);
    assert!(second.next.is_none());

    let bad = PageRequest::after(rustdrive_application::ports::PageCursor("x".into()), 2);
    let err = tx
        .jobs()
        .list(tenant, JobState::Queued, None, &bad)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn two_nodes_hold_each_singleton_on_one_only() {
    let Some((db, url)) = fresh_db(4).await else {
        return;
    };
    let a = PgSingletonLock::new(&db);
    let b = PgSingletonLock::new(&pool(&url, 2));

    let mut held = a.try_acquire("trash.purge").await.unwrap().unwrap();
    assert!(b.try_acquire("trash.purge").await.unwrap().is_none());
    assert!(
        a.try_acquire("trash.purge").await.unwrap().is_none(),
        "not reentrant across sessions"
    );
    let other = b.try_acquire("upload.expiry").await.unwrap();
    assert!(other.is_some(), "each name is its own lock");
    assert!(held.still_held().await);

    held.release().await.unwrap();
    let mut taken = b.try_acquire("trash.purge").await.unwrap().unwrap();
    assert!(taken.still_held().await);
    assert!(a.try_acquire("trash.purge").await.unwrap().is_none());

    // Dropping without release ends the session, which frees the lock.
    drop(taken);
    let mut again = None;
    for _ in 0..50 {
        again = a.try_acquire("trash.purge").await.unwrap();
        if again.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(again.is_some(), "a dropped guard released the lock");
}

#[tokio::test]
async fn a_singleton_whose_session_dies_reports_the_lock_lost() {
    let Some((db, url)) = fresh_db(4).await else {
        return;
    };
    let a = PgSingletonLock::new(&db);
    let mut held = a.try_acquire("audit.writer").await.unwrap().unwrap();

    sqlx::query(
        // Only this test's database: other tests (and other suites) share the server.
        "SELECT pg_terminate_backend(l.pid) FROM pg_locks l
         JOIN pg_database d ON d.oid = l.database
         WHERE l.locktype = 'advisory' AND l.objsubid = 2 AND d.datname = current_database()
           AND l.pid <> pg_backend_pid()",
    )
    .execute(pool(&url, 2).pool())
    .await
    .unwrap();

    assert!(!held.still_held().await);
    let b = PgSingletonLock::new(&pool(&url, 2));
    assert!(b.try_acquire("audit.writer").await.unwrap().is_some());
}

#[tokio::test]
async fn advisory_locks_of_jobs_and_singletons_do_not_block_each_other() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    enqueue(&uow, &new_job(tenant, "trash.purge", 1)).await;
    let lock = Arc::new(PgSingletonLock::new(&db));
    let _held = lock.try_acquire("trash.purge").await.unwrap().unwrap();
    let job = tokio::time::timeout(
        Duration::from_secs(5),
        claim(
            &uow,
            "w1",
            &limits("trash.purge", 1),
            Timestamp::now_utc(),
            LEASE,
        ),
    )
    .await
    .expect("claim is not blocked by a singleton of the same name");
    assert!(job.is_some());
}

/// The queue metrics' grouped scan (phase 7, S12): ready (due, or under an expired lease, as
/// `claim` sees them), running under a live lease, dead; future and succeeded jobs count
/// nowhere.
#[tokio::test]
async fn stats_group_ready_running_and_dead_jobs_by_kind_across_tenants() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let now = Timestamp::now_utc();
    let mut oldest = new_job(a, "ready", 5);
    oldest.run_at = now - Duration::from_secs(30);
    enqueue(&uow, &oldest).await;
    enqueue(&uow, &new_job(b, "ready", 5)).await;
    let mut later = new_job(a, "ready", 5);
    later.run_at = now + Duration::from_secs(3600);
    enqueue(&uow, &later).await;
    for tenant in [a, b] {
        enqueue(&uow, &new_job(tenant, "busy", 5)).await;
    }
    claim(&uow, "w1", &limits("busy", 5), now, LEASE)
        .await
        .unwrap();
    let expired = claim(&uow, "w2", &limits("busy", 5), now, Duration::ZERO).await;
    assert!(expired.is_some());
    enqueue(&uow, &new_job(a, "doomed", 5)).await;
    let doomed = claim(&uow, "w1", &limits("doomed", 1), now, LEASE)
        .await
        .unwrap();
    let mut tx = uow.begin().await.unwrap();
    tx.jobs()
        .fail(doomed.key(), "w1", "bad", None, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let at = now + Duration::from_secs(1);
    let mut tx = uow.begin().await.unwrap();
    let stats = tx.jobs().stats(at).await.unwrap();
    tx.rollback().await.unwrap();
    let get = |kind: &str| stats.iter().find(|s| s.kind == kind).cloned().unwrap();
    let ready = get("ready");
    assert_eq!((ready.ready, ready.running, ready.dead), (2, 0, 0));
    assert_eq!(
        ready.oldest_ready.map(Timestamp::unix_timestamp),
        Some(oldest.run_at.unix_timestamp())
    );
    let busy = get("busy");
    assert_eq!(
        (busy.ready, busy.running, busy.dead),
        (1, 1, 0),
        "the expired lease is claimable work again, not running"
    );
    assert_eq!(
        busy.oldest_ready.map(Timestamp::unix_timestamp),
        Some(now.unix_timestamp()),
        "it has waited since its lease ended"
    );
    let doomed = get("doomed");
    assert_eq!((doomed.ready, doomed.running, doomed.dead), (0, 0, 1));
    assert_eq!(stats.len(), 3);
}

/// Thumbnails TH13: the oldest succeeded jobs of one tenant and kind, updated before the cut,
/// go; running, queued and dead ones, other kinds and other tenants stay.
#[tokio::test]
async fn prune_deletes_only_a_tenants_old_succeeded_jobs_of_a_kind() {
    let Some((db, _)) = fresh_db(4).await else {
        return;
    };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let start = Timestamp::now_utc();
    let mut done = Vec::new();
    for (n, (tenant, kind)) in [
        (a, "thumbnail"),
        (a, "thumbnail"),
        (a, "thumbnail"),
        (a, "other"),
        (b, "thumbnail"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = enqueue(&uow, &new_job(tenant, kind, 3)).await;
        let at = start + Duration::from_secs(n as u64);
        let job = claim(&uow, "w", &limits(kind, 5), at, LEASE).await.unwrap();
        let mut tx = uow.begin().await.unwrap();
        assert!(tx.jobs().succeed(job.key(), "w", at).await.unwrap());
        tx.commit().await.unwrap();
        done.push(id);
    }
    let queued = enqueue(&uow, &new_job(a, "thumbnail", 3)).await;
    let cut = start + Duration::from_secs(10);
    let mut tx = uow.begin().await.unwrap();
    let pruned = tx
        .jobs()
        .prune_succeeded(a, "thumbnail", cut, 2)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(pruned, 2);
    let left: BTreeSet<Uuid> = sqlx::query_scalar("SELECT id FROM jobs")
        .fetch_all(db.pool())
        .await
        .unwrap()
        .into_iter()
        .collect();
    let expected: BTreeSet<Uuid> = [done[2], done[3], done[4], queued]
        .into_iter()
        .map(|id| id.as_uuid())
        .collect();
    assert_eq!(left, expected, "the two oldest of A's thumbnail jobs went");
    let mut tx = uow.begin().await.unwrap();
    let early = tx
        .jobs()
        .prune_succeeded(a, "thumbnail", start, 100)
        .await
        .unwrap();
    assert_eq!(early, 0, "nothing finished before the start");
}
