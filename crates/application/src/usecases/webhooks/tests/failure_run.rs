//! The failure run (`failing_since`, decision C10): only failures that persist for the whole
//! window disable a subscription, also when an earlier run ended without a success.

use std::time::Duration;

use rustdrive_domain::{DeliveryState, EventKind, Role, Webhook, WebhookFilter, WebhookStatus};

use super::Env;
use crate::ports::Clock;
use crate::ports::job_queue::Job;
use crate::uow::UnitOfWork;

fn created_only() -> WebhookFilter {
    WebhookFilter {
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    }
}

/// Uploads `name` and dispatches its delivery.
async fn new_delivery(env: &Env, name: &str) {
    env.upload(&env.alice, &env.root, name, "text/plain").await;
    env.dispatch().await;
}

/// Runs the queued attempt of the `index`th delivery (by event) of `sub`, at its due time.
async fn run_attempt_of(env: &Env, sub: &Webhook, index: usize) {
    let delivery = env.deliveries(sub).await[index].id.to_string();
    let jobs = env.queued().await;
    let job: &Job = jobs
        .iter()
        .find(|j| j.payload["delivery"] == delivery.as_str())
        .expect("a queued attempt");
    env.world.clock.set(job.run_at.max(env.world.clock.now()));
    env.run(job).await.unwrap();
}

fn hours(n: u64) -> Duration {
    Duration::from_hours(n)
}

#[tokio::test]
async fn a_run_that_ended_in_a_skip_does_not_disable_the_subscription_later() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    new_delivery(&env, "a.txt").await;
    env.egress.respond_status(503);
    run_attempt_of(&env, &sub, 0).await;
    assert!(env.webhook(sub.id).await.failing_since.is_some());

    // The owner loses the permission: the retry is skipped and ends the run.
    env.roles.set(env.world.tenant(), "alice", &[Role::Member]);
    run_attempt_of(&env, &sub, 0).await;
    let skipped = env.deliveries(&sub).await[0].clone();
    assert_eq!(skipped.state, DeliveryState::SkippedUnauthorized);
    assert_eq!(env.webhook(sub.id).await.failing_since, None);

    // Two days later one blip on a new delivery starts a new run.
    env.roles.set(env.world.tenant(), "alice", &[Role::Admin]);
    env.world.clock.advance(hours(48));
    new_delivery(&env, "b.txt").await;
    env.egress.respond_status(503);
    run_attempt_of(&env, &sub, 1).await;
    let after = env.webhook(sub.id).await;
    assert_eq!(after.status, WebhookStatus::Active);
    assert_eq!(after.failing_since, Some(env.world.clock.now()));
    assert_eq!(env.deliveries(&sub).await[1].state, DeliveryState::Pending);
}

#[tokio::test]
async fn a_stale_failing_since_restarts_at_the_next_first_failure() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    // A run left behind with no failing delivery (say, its job was dead-lettered).
    let mut stale = env.webhook(sub.id).await;
    stale.failing_since = Some(env.world.clock.now());
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.webhooks().update(&stale).await.unwrap();
    tx.commit().await.unwrap();
    env.world.clock.advance(hours(48));

    new_delivery(&env, "a.txt").await;
    env.egress.respond_status(500);
    run_attempt_of(&env, &sub, 0).await;
    let after = env.webhook(sub.id).await;
    assert_eq!(after.status, WebhookStatus::Active);
    assert_eq!(after.failing_since, Some(env.world.clock.now()));
}

#[tokio::test]
async fn a_first_failure_joins_the_run_another_delivery_keeps_failing() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    new_delivery(&env, "a.txt").await;
    env.egress.respond_status(500);
    run_attempt_of(&env, &sub, 0).await;
    let since = env.webhook(sub.id).await.failing_since.unwrap();

    // The first delivery still waits for its retry when a newer one fails a day later.
    env.world.clock.advance(hours(24));
    new_delivery(&env, "b.txt").await;
    env.egress.respond_status(500);
    run_attempt_of(&env, &sub, 1).await;
    let after = env.webhook(sub.id).await;
    assert_eq!(after.status, WebhookStatus::Disabled, "{since}");
    let states = super::states(&env.deliveries(&sub).await);
    assert_eq!(states, [DeliveryState::Abandoned; 2]);
}

#[tokio::test]
async fn a_blocked_delivery_keeps_the_run_of_another_failing_delivery() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    new_delivery(&env, "a.txt").await;
    new_delivery(&env, "b.txt").await;
    env.egress.respond_status(500);
    run_attempt_of(&env, &sub, 0).await;
    let since = env.webhook(sub.id).await.failing_since;
    assert!(since.is_some());

    env.egress.block_host(
        "hooks.example.com",
        rustdrive_domain::BlockClass::PrivateAddress,
    );
    run_attempt_of(&env, &sub, 1).await;
    assert_eq!(
        env.deliveries(&sub).await[1].state,
        DeliveryState::BlockedEgress
    );
    assert_eq!(
        env.webhook(sub.id).await.failing_since,
        since,
        "the first delivery is still failing"
    );
}
