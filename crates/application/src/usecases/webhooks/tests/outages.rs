//! The owner check never fails open: a quarantined node is not delivered, an authorization
//! outage is a job retry (no attempt, nothing sent), and infrastructure retries that run out
//! abandon the delivery instead of leaving it pending without a job.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    Access, AttemptStatus, DeliveryState, DriveId, DriveRole, EventKind, NodeId, WebhookFilter,
};

use super::Env;
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::jobs::{Backoff, JobHandler};
use crate::ports::AuthzPort;
use crate::ports::job_queue::Job;
use crate::uow::UnitOfWork;
use crate::usecases::webhooks::deliver::infra_attempts;

fn created_only() -> WebhookFilter {
    WebhookFilter {
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    }
}

async fn only_job(env: &Env) -> Job {
    let jobs = env.queued().await;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    jobs.into_iter().next().unwrap()
}

/// A graph that cannot answer: every node check fails, and so does the drive check unless
/// `drives_answer` (then no drive is readable as a whole, so the node check is asked).
#[derive(Debug)]
struct DownAuthz {
    drives_answer: bool,
}

fn down() -> AppError {
    AppError::unavailable("the authorization graph is unreachable")
}

#[async_trait]
impl AuthzPort for DownAuthz {
    async fn node_access(&self, _: &RequestContext, _: NodeId) -> Result<Option<Access>, AppError> {
        Err(down())
    }

    async fn drive_access(
        &self,
        _: &RequestContext,
        _: DriveId,
    ) -> Result<Option<Access>, AppError> {
        if self.drives_answer {
            Ok(None)
        } else {
            Err(down())
        }
    }

    async fn readable_drives(
        &self,
        _: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        Err(down())
    }
}

/// Asserts that nothing was attempted: no request, no attempt row, the delivery pending.
async fn assert_untouched(env: &Env) {
    assert_eq!(env.egress.requests().len(), 0);
    let state = env.world.uow.shared_state();
    let state = state.lock().await;
    assert_eq!(state.webhook_deliveries.attempts.len(), 0);
    let delivery = state.webhook_deliveries.deliveries.values().next().unwrap();
    assert_eq!(delivery.state, DeliveryState::Pending);
    assert_eq!(delivery.attempts, 0);
}

#[tokio::test]
async fn a_quarantined_node_is_skipped_without_a_request() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    let up = env
        .upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(env.world.tenant(), up.node.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0, "nothing leaves the system");
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::SkippedUnauthorized);
    let state = env.world.uow.shared_state();
    let attempts = state.lock().await.webhook_deliveries.attempts.clone();
    assert_eq!(attempts[0].status, AttemptStatus::SkippedUnauthorized);
}

#[tokio::test]
async fn an_unreachable_drive_check_retries_the_job() {
    let env = Env::new().await;
    env.subscribe("alice", created_only()).await;
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    let job = only_job(&env).await;
    let authz = Arc::new(DownAuthz {
        drives_answer: false,
    });
    let err = env.deliverer_with(authz).run(&job).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    assert!(err.message.contains(ErrorCode::Unavailable.as_str()));
    assert_untouched(&env).await;
}

#[tokio::test]
async fn an_unreachable_node_check_retries_the_job() {
    let env = Env::new().await;
    let (drive, team_root) = env.world.shared_drive("Team", "bob").await;
    env.world
        .add_member(drive.id, "alice", DriveRole::Member)
        .await;
    env.subscribe("alice", created_only()).await;
    let bob = env.world.ctx("bob");
    env.upload(&bob, &team_root, "plan.txt", "text/plain").await;
    env.dispatch().await;
    let job = only_job(&env).await;
    let authz = Arc::new(DownAuthz {
        drives_answer: true,
    });
    let err = env.deliverer_with(authz).run(&job).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    assert_untouched(&env).await;
}

#[tokio::test]
async fn infrastructure_retries_that_run_out_abandon_the_delivery() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    env.roles.go_down();
    let mut job = only_job(&env).await;

    // Before the last try the job is retried and the delivery stays pending.
    job.max_attempts = 3;
    job.attempts = 2;
    assert!(env.run(&job).await.unwrap_err().retryable);
    assert_untouched(&env).await;

    // The last try abandons the delivery and dead-letters the job with the cause.
    job.attempts = 3;
    let err = env.run(&job).await.unwrap_err();
    assert!(!err.retryable, "{err:?}");
    assert!(
        err.message.contains(ErrorCode::Unavailable.as_str()),
        "{err:?}"
    );
    assert_eq!(env.egress.requests().len(), 0);
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::Abandoned);
    assert_eq!(delivery.next_attempt_at, None);
    let others: Vec<Job> = env
        .queued()
        .await
        .into_iter()
        .filter(|j| j.id != job.id)
        .collect();
    assert_eq!(others.len(), 0, "no other attempt is queued: {others:?}");
}

#[test]
fn infrastructure_retries_span_the_failure_window() {
    let backoff = Backoff::default();
    let window = Duration::from_hours(24);
    let tries = infra_attempts(window, backoff);
    let waited: Duration = (1..tries).map(|n| backoff.delay(n)).sum();
    assert!(waited >= window, "{waited:?}");
    let short: Duration = (1..tries - 1).map(|n| backoff.delay(n)).sum();
    assert!(short < window, "the smallest such number");
    assert_eq!(tries, 33);
    assert_eq!(infra_attempts(Duration::ZERO, backoff), 1);
}
