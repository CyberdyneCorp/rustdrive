//! Task 3.3: each matching event yields exactly one delivery and one job per subscription.

use std::collections::BTreeSet;

use rustdrive_domain::webhook::deliverable;
use rustdrive_domain::{
    DeliveryState, DriveId, EventKind, EventSeq, NewEvent, SubjectId, WebhookFilter,
};
use uuid::Uuid;

use super::{Env, states};
use crate::jobs::SingletonTask;
use crate::ports::SingletonLock;
use crate::uow::UnitOfWork;
use crate::usecases::webhooks::dispatch::BATCH;

#[tokio::test]
async fn each_matching_event_yields_one_delivery_and_one_job_per_subscription() {
    let env = Env::new().await;
    let (all, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let created_only = WebhookFilter {
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    };
    let (created, _) = env.subscribe("alice", created_only).await;
    let up = env
        .upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.rename(&env.alice, &up.node, "b.txt").await;
    env.dispatch().await;

    let expected: Vec<EventSeq> = env
        .events_after(all.start_seq)
        .await
        .iter()
        .filter(|e| deliverable(e.kind))
        .map(|e| e.seq)
        .collect();
    let to_all = env.deliveries(&all).await;
    let seqs: Vec<EventSeq> = to_all.iter().map(|d| d.event_seq).collect();
    assert_eq!(seqs, expected);
    let kinds: BTreeSet<EventKind> = to_all.iter().map(|d| d.event_kind).collect();
    assert!(kinds.contains(&EventKind::FileRenamed), "{kinds:?}");
    let to_created = env.deliveries(&created).await;
    let kinds: Vec<EventKind> = to_created.iter().map(|d| d.event_kind).collect();
    assert_eq!(kinds, [EventKind::FileCreated]);
    let jobs = env.queued().await;
    assert_eq!(jobs.len(), to_all.len() + to_created.len());
    for job in &jobs {
        assert_eq!(job.payload["attempt"], 1);
    }
    for delivery in to_all.iter().chain(&to_created) {
        assert_eq!(delivery.state, DeliveryState::Pending);
        assert_eq!(delivery.generation, 0);
        let sub = delivery.subscription;
        assert_eq!(
            delivery.webhook_id,
            rustdrive_domain::webhook_id(sub, delivery.event_seq)
        );
        let named = jobs
            .iter()
            .filter(|j| j.payload["delivery"] == delivery.id.to_string())
            .count();
        assert_eq!(named, 1, "one job per delivery");
    }

    env.dispatch().await;
    assert_eq!(
        env.queued().await.len(),
        jobs.len(),
        "a second pass adds nothing"
    );
}

#[tokio::test]
async fn a_dispatcher_killed_mid_batch_and_restarted_enqueues_each_job_once() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", WebhookFilter::default()).await;
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.upload(&env.alice, &env.root, "b.txt", "text/plain")
        .await;

    env.world.uow.fail_next_commit();
    assert!(
        env.dispatcher().dispatch_batch().await.is_err(),
        "killed before commit"
    );
    assert_eq!(env.deliveries(&sub).await.len(), 0);
    assert_eq!(env.queued().await.len(), 0);

    env.dispatch().await;
    let deliveries = env.deliveries(&sub).await;
    assert_ne!(deliveries.len(), 0);
    assert_eq!(env.queued().await.len(), deliveries.len());

    // A restarted dispatcher whose position is behind (a second leader, a lost position)
    // inserts nothing twice.
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.webhook_deliveries()
        .set_dispatch_position(sub.start_seq)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    env.dispatch().await;
    assert_eq!(env.deliveries(&sub).await, deliveries);
    assert_eq!(env.queued().await.len(), deliveries.len());
}

#[tokio::test]
async fn filters_select_by_drive_subtree_kind_and_mime() {
    let env = Env::new().await;
    let folder = env.folder(&env.alice, &env.root, "F").await;
    let inner = env.folder(&env.alice, &folder, "inner").await;
    let other_drive = WebhookFilter {
        drives: vec![DriveId::from_uuid(Uuid::from_u128(0xD))],
        ..WebhookFilter::default()
    };
    let (by_drive, _) = env.subscribe("alice", other_drive).await;
    let subtree = WebhookFilter {
        folders: vec![folder.id],
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    };
    let (by_folder, _) = env.subscribe("alice", subtree).await;
    let images = WebhookFilter {
        mime_types: vec!["image/*".into()],
        ..WebhookFilter::default()
    };
    let (by_mime, _) = env.subscribe("alice", images).await;

    let deep = env
        .upload(&env.alice, &inner, "deep.png", "image/png")
        .await;
    let outside = env
        .upload(&env.alice, &env.root, "top.txt", "text/plain")
        .await;
    // A rename carries no MIME field: the node's current MIME type decides.
    env.rename(&env.alice, &deep.node, "renamed.png").await;
    env.dispatch().await;

    assert_eq!(env.deliveries(&by_drive).await.len(), 0);
    let in_folder = env.deliveries(&by_folder).await;
    let nodes: Vec<_> = in_folder.iter().map(|d| d.node).collect();
    assert_eq!(
        nodes,
        [Some(deep.node.id)],
        "the upload below F, not the one outside"
    );
    let images = env.deliveries(&by_mime).await;
    assert!(
        images.iter().all(|d| d.node == Some(deep.node.id)),
        "{images:?}"
    );
    let kinds: BTreeSet<EventKind> = images.iter().map(|d| d.event_kind).collect();
    assert!(kinds.contains(&EventKind::FileCreated), "{kinds:?}");
    assert!(kinds.contains(&EventKind::FileRenamed), "{kinds:?}");
    assert!(!images.iter().any(|d| d.node == Some(outside.node.id)));
}

#[tokio::test]
async fn events_before_start_seq_and_feed_hidden_kinds_are_not_delivered() {
    let env = Env::new().await;
    env.upload(&env.alice, &env.root, "before.txt", "text/plain")
        .await;
    let (sub, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let after = env
        .upload(&env.alice, &env.root, "after.txt", "text/plain")
        .await;
    let mut tx = env.world.uow.begin().await.unwrap();
    let tenant = env.world.tenant();
    let alice = Some(SubjectId::new("alice"));
    let starred = NewEvent::new(tenant, EventKind::FileStarred, alice.clone()).node(&after.node);
    tx.events().append(&starred).await.unwrap();
    let hidden = NewEvent::new(tenant, EventKind::WebhookCreated, alice);
    tx.events().append(&hidden).await.unwrap();
    tx.commit().await.unwrap();
    env.dispatch().await;

    let deliveries = env.deliveries(&sub).await;
    assert_ne!(deliveries.len(), 0);
    for delivery in &deliveries {
        assert!(delivery.event_seq > sub.start_seq);
        assert_eq!(delivery.node, Some(after.node.id));
        assert!(deliverable(delivery.event_kind), "{}", delivery.event_kind);
    }
}

#[tokio::test]
async fn the_first_run_starts_at_the_watermark_without_a_backlog() {
    let env = Env::new().await;
    // Forget the position, as on a cluster's first dispatcher run.
    {
        let state = env.world.uow.shared_state();
        state.lock().await.webhook_deliveries.dispatch_position = None;
    }
    let mut sub = env.subscribe("alice", WebhookFilter::default()).await.0;
    sub.start_seq = EventSeq(0);
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.webhooks().update(&sub).await.unwrap();
    tx.commit().await.unwrap();
    env.upload(&env.alice, &env.root, "old.txt", "text/plain")
        .await;
    env.dispatch().await;
    assert_eq!(env.deliveries(&sub).await.len(), 0);

    env.upload(&env.alice, &env.root, "new.txt", "text/plain")
        .await;
    env.dispatch().await;
    assert_ne!(env.deliveries(&sub).await.len(), 0);
}

#[tokio::test]
async fn a_long_backlog_is_dispatched_in_batches_within_one_tick() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let count = usize::from(BATCH) + 500;
    let mut tx = env.world.uow.begin().await.unwrap();
    for _ in 0..count {
        let event = NewEvent::new(env.world.tenant(), EventKind::FileUpdated, None)
            .node(&env.root)
            .field("description", "x");
        tx.events().append(&event).await.unwrap();
    }
    tx.commit().await.unwrap();

    let dispatcher = env.dispatcher();
    assert!(
        !dispatcher.dispatch_batch().await.unwrap(),
        "one batch is not enough"
    );
    assert_eq!(env.deliveries(&sub).await.len(), usize::from(BATCH));
    let lock = crate::fakes::FakeSingletonLock::default();
    let mut guard = lock.try_acquire(dispatcher.name()).await.unwrap().unwrap();
    dispatcher.tick(guard.as_mut()).await.unwrap();
    let deliveries = env.deliveries(&sub).await;
    assert_eq!(deliveries.len(), count);
    assert!(
        states(&deliveries)
            .iter()
            .all(|s| *s == DeliveryState::Pending)
    );
    assert_eq!(env.queued().await.len(), count);
}

/// Phase 8 (T5): the dispatcher is a drain task. It dispatches a `fenced` tenant's events, so
/// they are delivered before the tenant moves, and passes over a tenant the shard does not
/// hold (its events were dispatched where it was `active`).
#[tokio::test]
async fn a_fenced_tenant_is_dispatched_and_a_tenant_not_here_is_passed_over() {
    use crate::fakes::FakeResidency;

    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let tenant = env.world.tenant();
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    let uow = &env.world.uow;
    uow.set_residency(tenant, Some(FakeResidency::NotHere))
        .await;
    env.dispatch().await;
    assert!(env.deliveries(&sub).await.is_empty(), "not here");
    assert!(env.queued().await.is_empty(), "not here");

    env.upload(&env.alice, &env.root, "b.txt", "text/plain")
        .await;
    uow.set_residency(tenant, Some(FakeResidency::Fenced)).await;
    env.dispatch().await;
    let delivered = env.deliveries(&sub).await;
    assert!(!delivered.is_empty(), "fenced: the drain dispatches");
    assert_eq!(env.queued().await.len(), delivered.len());
}
