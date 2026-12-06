//! Task 3.9: the retention singleton deletes old deliveries with their attempts.

use std::time::Duration;

use rustdrive_domain::{
    AttemptStatus, DeliveryId, DeliveryState, EventKind, Timestamp, WebhookAttempt,
    WebhookDelivery, WebhookFilter, webhook_id,
};

use super::Env;
use crate::fakes::FakeSingletonLock;
use crate::jobs::SingletonTask;
use crate::ports::{Clock, SingletonLock};
use crate::usecases::webhooks::retention::{BATCH, DeliveryRetention};

const RETENTION: Duration = Duration::from_hours(24 * 30);

fn retention(env: &Env) -> DeliveryRetention {
    let s = &env.world.services;
    DeliveryRetention::new(s.uow.clone(), s.clock.clone(), RETENTION)
}

/// Stores `count` deliveries created at `at`, each with one attempt.
async fn seed(env: &Env, sub: &rustdrive_domain::Webhook, count: u32, at: Timestamp, first: u128) {
    let state = env.world.uow.shared_state();
    let mut state = state.lock().await;
    for n in 0..count {
        let id = DeliveryId::from_uuid(uuid::Uuid::from_u128(first + u128::from(n)));
        let seq = rustdrive_domain::EventSeq(i64::from(n) + 1);
        let delivery = WebhookDelivery {
            id,
            tenant: sub.tenant,
            subscription: sub.id,
            event_seq: seq,
            event_kind: EventKind::FileCreated,
            node: None,
            generation: 0,
            webhook_id: webhook_id(sub.id, seq),
            state: DeliveryState::Pending,
            attempts: 1,
            next_attempt_at: Some(at),
            created_at: at,
        };
        state.webhook_deliveries.attempts.push(WebhookAttempt {
            tenant: sub.tenant,
            delivery: id,
            number: 1,
            at,
            status: AttemptStatus::Failed,
            response_code: Some(500),
            error_class: Some("http_status".into()),
        });
        state
            .webhook_deliveries
            .deliveries
            .insert((sub.tenant, id), delivery);
    }
}

#[tokio::test]
async fn old_deliveries_and_their_attempts_are_deleted_and_recent_ones_kept() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let now = env.world.clock.now();
    let old = now - RETENTION - Duration::from_secs(1);
    let recent = now - RETENTION + Duration::from_hours(1);
    seed(&env, &sub, BATCH + 3, old, 0x10_0000).await;
    seed(&env, &sub, 2, recent, 0x20_0000).await;

    let task = retention(&env);
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();

    let kept = env.deliveries(&sub).await;
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|d| d.created_at == recent));
    let state = env.world.uow.shared_state();
    let attempts = state.lock().await.webhook_deliveries.attempts.clone();
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|a| a.at == recent));
    assert_eq!(task.purge_batch().await.unwrap(), 0);
    assert_eq!(env.world.clock.now(), now);
}
