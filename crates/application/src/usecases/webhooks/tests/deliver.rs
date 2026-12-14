//! Task 3.4: signed attempts, the owner's authorization, the retry schedule and the failure
//! window.

use std::time::Duration;

use http::{HeaderMap, HeaderName, HeaderValue};
use rustdrive_domain::{
    AttemptStatus, BlockClass, DeliveryState, DisabledReason, DriveRole, EgressAllowlist,
    EventKind, HostPattern, Role, SubjectId, WebhookFilter, WebhookStatus,
};
use serde_json::json;

use super::{CONTENT, Env, TARGET, states};
use crate::error::ErrorCode;
use crate::ports::egress_client::{EgressError, EgressMethod};
use crate::ports::job_queue::Job;
use crate::ports::{Clock, PageRequest};
use crate::uow::UnitOfWork;
use crate::usecases::webhooks::sign;

fn created_only() -> WebhookFilter {
    WebhookFilter {
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    }
}

/// One subscription of alice to `file.created` and one upload: one queued attempt.
async fn one_delivery(env: &Env) -> rustdrive_domain::Webhook {
    let (sub, _) = env.subscribe("alice", created_only()).await;
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    assert_eq!(env.queued().await.len(), 1);
    sub
}

async fn only_job(env: &Env) -> Job {
    let jobs = env.queued().await;
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    jobs.into_iter().next().unwrap()
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
    let found = headers.iter().find(|(n, _)| n == name);
    found.map_or_else(|| panic!("no {name} header"), |(_, v)| v.as_str())
}

#[tokio::test]
async fn deliveries_verify_with_the_reference_verifier_and_carry_no_content() {
    let env = Env::new().await;
    let (sub, secret) = env.subscribe("alice", created_only()).await;
    let up = env
        .upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    env.run_queued().await;

    let requests = env.egress.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, EgressMethod::Post);
    assert_eq!(request.url, TARGET);
    let mut headers = HeaderMap::new();
    for (name, value) in &request.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
        headers.insert(name, HeaderValue::from_str(value).unwrap());
    }
    let verifier = standardwebhooks::Webhook::new(secret.expose()).unwrap();
    let now = env.world.clock.now().unix_timestamp();
    verifier
        .verify_with_timestamp(&request.body, &headers, now)
        .expect("the reference verifier accepts the signature");
    let mut tampered = request.body.to_vec();
    tampered.push(b' ');
    assert!(
        verifier
            .verify_with_timestamp(&tampered, &headers, now)
            .is_err()
    );

    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(
        header(&request.headers, sign::HEADER_ID),
        delivery.webhook_id
    );
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["type"], "file.created");
    assert_eq!(body["data"]["fileId"], up.node.id.to_string());
    let content = std::str::from_utf8(CONTENT).unwrap();
    assert!(!String::from_utf8_lossy(&request.body).contains(content));
    assert_eq!(delivery.state, DeliveryState::Delivered);
    assert_eq!(delivery.attempts, 1);
    assert_eq!(env.queued().await.len(), 0);
}

#[tokio::test]
async fn two_503s_then_200_give_three_attempts_with_one_webhook_id() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    env.egress.respond_status(503);
    env.egress.respond_status(503);

    let start = env.world.clock.now();
    for _ in 0..3 {
        let job = only_job(&env).await;
        env.world.clock.set(job.run_at.max(env.world.clock.now()));
        env.run(&job).await.unwrap();
    }
    assert_eq!(env.queued().await.len(), 0);

    let requests = env.egress.requests();
    let ids: Vec<&str> = requests
        .iter()
        .map(|r| header(&r.headers, sign::HEADER_ID))
        .collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    let stamps: Vec<&str> = requests
        .iter()
        .map(|r| header(&r.headers, sign::HEADER_TIMESTAMP))
        .collect();
    assert_ne!(
        stamps[0], stamps[2],
        "each attempt is stamped when it is sent"
    );

    let page = PageRequest::first(10);
    let mut tx = env.world.uow.begin().await.unwrap();
    let log = tx
        .webhook_deliveries()
        .log(env.world.tenant(), sub.id, &page);
    let log = log.await.unwrap().items;
    tx.rollback().await.unwrap();
    let attempts: Vec<_> = log
        .iter()
        .map(|e| {
            let a = e.attempt.as_ref().unwrap();
            (a.number, a.status, a.response_code)
        })
        .collect();
    assert_eq!(
        attempts,
        [
            (3, AttemptStatus::Succeeded, Some(200)),
            (2, AttemptStatus::Failed, Some(503)),
            (1, AttemptStatus::Failed, Some(503)),
        ]
    );
    assert_eq!(log[0].delivery.state, DeliveryState::Delivered);
    let sub = env.webhook(sub.id).await;
    assert_eq!(sub.failing_since, None, "a success clears the failure run");
    assert_eq!(sub.status, WebhookStatus::Active);
    assert!(env.world.clock.now() - start >= time::Duration::seconds(150));
}

#[tokio::test]
async fn retries_follow_the_schedule_on_the_injected_clock() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    for _ in 0..8 {
        env.egress.respond(Err(EgressError::Timeout));
    }
    let mut waits = Vec::new();
    for _ in 0..7 {
        let job = only_job(&env).await;
        env.world.clock.set(job.run_at.max(env.world.clock.now()));
        let ran_at = env.world.clock.now();
        env.run(&job).await.unwrap();
        let next = only_job(&env).await;
        waits.push((next.run_at - ran_at).whole_seconds());
        assert_eq!(
            next.payload["attempt"],
            job.payload["attempt"].as_u64().unwrap() + 1
        );
    }
    assert_eq!(waits, [30, 120, 600, 1800, 3600, 3600, 3600]);
    let sub = env.webhook(sub.id).await;
    assert!(sub.failing_since.is_some());
    assert_eq!(sub.status, WebhookStatus::Active);
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.attempts, 7);
    assert_eq!(delivery.state, DeliveryState::Pending);
}

#[tokio::test]
async fn failures_for_24_hours_disable_the_subscription() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    // A second, newer delivery stays open while the first one fails.
    env.upload(&env.alice, &env.root, "b.txt", "text/plain")
        .await;
    env.dispatch().await;
    for _ in 0..100 {
        env.egress.respond_status(500);
    }
    let first = env.deliveries(&sub).await[0].clone();
    let start = env.world.clock.now();
    let mut runs = 0;
    loop {
        let jobs = env.queued().await;
        let Some(job) = jobs
            .iter()
            .find(|j| j.payload["delivery"] == first.id.to_string())
        else {
            break;
        };
        env.world.clock.set(job.run_at.max(env.world.clock.now()));
        env.run(job).await.unwrap();
        runs += 1;
        assert!(runs < 60, "the subscription was never disabled");
    }
    let elapsed = env.world.clock.now() - start;
    assert!(elapsed >= time::Duration::hours(24), "{elapsed}");
    assert!(elapsed < time::Duration::hours(25), "{elapsed}");

    let sub = env.webhook(sub.id).await;
    assert_eq!(sub.status, WebhookStatus::Disabled);
    assert_eq!(sub.disabled_reason, Some(DisabledReason::DeliveryFailures));
    let deliveries = env.deliveries(&sub).await;
    assert_eq!(states(&deliveries), [DeliveryState::Abandoned; 2]);
    let disabled: Vec<_> = env
        .events_after(sub.start_seq)
        .await
        .into_iter()
        .filter(|e| e.kind == EventKind::WebhookDisabled)
        .collect();
    assert_eq!(disabled.len(), 1);
    assert!(disabled[0].audited);
    assert_eq!(disabled[0].actor, None);
    let payload = &disabled[0].payload;
    assert_eq!(payload["subscription_id"], json!(sub.id.to_string()));
    assert_eq!(payload["owner"], "alice");
    assert_eq!(payload["target_host"], "hooks.example.com");
    assert_eq!(payload["reason"], "delivery_failures");
    assert!(payload.get("webhook_id").is_none(), "{payload:?}");

    // Nothing more is attempted: the other delivery's job abandons nothing twice and sends
    // nothing.
    let sent = env.egress.requests().len();
    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), sent);
    assert_eq!(env.queued().await.len(), 0);
}

#[tokio::test]
async fn an_owner_who_lost_access_is_skipped_unauthorized() {
    let env = Env::new().await;
    let (drive, team_root) = env.world.shared_drive("Team", "bob").await;
    env.world
        .add_member(drive.id, "alice", DriveRole::Member)
        .await;
    let (sub, _) = env.subscribe("alice", created_only()).await;
    let bob = env.world.ctx("bob");
    env.upload(&bob, &team_root, "plan.txt", "text/plain").await;
    env.dispatch().await;
    let mut tx = env.world.uow.begin().await.unwrap();
    let alice = SubjectId::new("alice");
    let removed = tx
        .drives()
        .remove_member(env.world.tenant(), drive.id, &alice);
    assert!(removed.await.unwrap());
    tx.commit().await.unwrap();

    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0, "nothing is sent");
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::SkippedUnauthorized);
    assert_eq!(delivery.attempts, 1);
    let state = env.world.uow.shared_state();
    let attempts = state.lock().await.webhook_deliveries.attempts.clone();
    assert_eq!(attempts[0].status, AttemptStatus::SkippedUnauthorized);
    assert_eq!(env.queued().await.len(), 0, "not retried");
}

#[tokio::test]
async fn an_owner_without_the_permission_is_skipped_unauthorized() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    env.roles.set(env.world.tenant(), "alice", &[Role::Member]);
    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0);
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::SkippedUnauthorized);
}

#[tokio::test]
async fn an_egress_refusal_is_blocked_egress_and_never_retried() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    env.egress
        .block_host("hooks.example.com", BlockClass::PrivateAddress);
    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0);
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::BlockedEgress);
    let state = env.world.uow.shared_state();
    let attempt = state.lock().await.webhook_deliveries.attempts[0].clone();
    assert_eq!(attempt.status, AttemptStatus::BlockedEgress);
    assert_eq!(attempt.error_class.as_deref(), Some("private_address"));
    assert_eq!(env.queued().await.len(), 0);
    assert_eq!(env.webhook(sub.id).await.failing_since, None);
}

#[tokio::test]
async fn a_host_outside_the_tenant_allowlist_is_blocked_egress() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    let only = EgressAllowlist::only(vec![HostPattern::parse("*.example.org").unwrap()]).unwrap();
    let mut tx = env.world.uow.begin().await.unwrap();
    let admin = SubjectId::new("admin");
    let set = tx.egress_settings().set_allowlist(
        env.world.tenant(),
        &only,
        &admin,
        env.world.clock.now(),
    );
    set.await.unwrap();
    tx.commit().await.unwrap();
    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0);
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::BlockedEgress);
}

#[tokio::test]
async fn an_unreachable_role_directory_retries_the_job_without_an_attempt() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    env.roles.go_down();
    let job = only_job(&env).await;
    let err = env.run(&job).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    assert!(
        err.message.contains(ErrorCode::Unavailable.as_str()),
        "{err:?}"
    );
    assert_eq!(env.egress.requests().len(), 0);
    let delivery = &env.deliveries(&sub).await[0];
    assert_eq!(delivery.state, DeliveryState::Pending);
    assert_eq!(delivery.attempts, 0);
    let state = env.world.uow.shared_state();
    assert_eq!(state.lock().await.webhook_deliveries.attempts.len(), 0);
}

#[tokio::test]
async fn a_job_that_runs_twice_sends_once() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    let job = only_job(&env).await;
    env.deliverer_run_twice(&job).await;
    assert_eq!(env.egress.requests().len(), 1);
    assert_eq!(env.deliveries(&sub).await[0].attempts, 1);
}

#[tokio::test]
async fn a_disabled_subscription_abandons_its_delivery_without_sending() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    let mut disabled = env.webhook(sub.id).await;
    disabled.status = WebhookStatus::Disabled;
    disabled.disabled_reason = Some(DisabledReason::Owner);
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.webhooks().update(&disabled).await.unwrap();
    tx.commit().await.unwrap();
    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0);
    assert_eq!(
        states(&env.deliveries(&sub).await),
        [DeliveryState::Abandoned]
    );
}

#[tokio::test]
async fn a_malformed_payload_is_dead_lettered() {
    let env = Env::new().await;
    let mut job = {
        one_delivery(&env).await;
        only_job(&env).await
    };
    for payload in [
        json!({}),
        json!({ "delivery": "x", "attempt": 1 }),
        json!({ "delivery": job.payload["delivery"], "attempt": 0 }),
    ] {
        job.payload = payload;
        let err = env.run(&job).await.unwrap_err();
        assert!(!err.retryable, "{err:?}");
    }
}

#[tokio::test]
async fn a_payload_without_an_attempt_number_is_the_first_attempt() {
    let env = Env::new().await;
    let sub = one_delivery(&env).await;
    let mut job = only_job(&env).await;
    job.payload = json!({ "delivery": job.payload["delivery"] });
    env.run(&job).await.unwrap();
    env.run(&job).await.unwrap();
    assert_eq!(env.egress.requests().len(), 1);
    assert_eq!(
        env.deliveries(&sub).await[0].state,
        DeliveryState::Delivered
    );
}

#[tokio::test]
async fn retries_wait_the_scheduled_time_after_each_failure() {
    let env = Env::new().await;
    one_delivery(&env).await;
    env.egress.respond_status(500);
    let job = only_job(&env).await;
    let now = env.world.clock.now();
    env.run(&job).await.unwrap();
    let next = only_job(&env).await;
    assert_eq!(next.run_at, now + Duration::from_secs(30));
}

impl Env {
    /// Runs `job` twice without marking it done, as after a worker lost its lease.
    async fn deliverer_run_twice(&self, job: &Job) {
        use crate::jobs::JobHandler;
        let deliverer = self.deliverer();
        deliverer.run(job).await.unwrap();
        deliverer.run(job).await.unwrap();
    }
}

/// Phase 7 (S12): every recorded attempt counts by outcome, and an automatic disabling once.
#[tokio::test]
async fn outcomes_and_automatic_disabling_are_counted() {
    use crate::metrics::testing::recorded;
    use crate::metrics::{WEBHOOK_AUTO_DISABLED, WEBHOOK_DELIVERIES};

    let env = Env::new().await;
    // Boxed: the uploads it awaits make the future too large for the stack lint.
    let ((), got) = recorded(Box::pin(async {
        one_delivery(&env).await;
        env.egress.respond_status(503);
        env.run(&only_job(&env).await).await.unwrap();
        let retry = only_job(&env).await;
        env.world.clock.set(retry.run_at);
        env.run(&retry).await.unwrap();

        env.upload(&env.alice, &env.root, "b.txt", "text/plain")
            .await;
        env.dispatch().await;
        env.egress.respond_status(500);
        env.egress.respond_status(500);
        env.run(&only_job(&env).await).await.unwrap();
        let retry = only_job(&env).await;
        env.world.clock.set(retry.run_at + Duration::from_hours(25));
        env.run(&retry).await.unwrap();
    }))
    .await;
    let outcome = |o| got.value(WEBHOOK_DELIVERIES, &[("outcome", o)]);
    assert_eq!(outcome("succeeded"), Some(1.0));
    assert_eq!(outcome("failed"), Some(3.0));
    assert_eq!(
        outcome("abandoned"),
        None,
        "the disabling attempt counts as failed"
    );
    assert_eq!(got.value(WEBHOOK_AUTO_DISABLED, &[]), Some(1.0));
}
