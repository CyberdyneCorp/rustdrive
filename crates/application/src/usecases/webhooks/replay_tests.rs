//! Replay over the fakes (task 3.5; decision C11): a new generation, a `webhook.replay` job, and
//! one delivery with one `webhook.deliver` job per matching event after the cursor.

use rustdrive_domain::{
    EventKind, EventSeq, NewEvent, Node, WebhookFilter, WebhookId, WebhookStatus,
};
use uuid::Uuid;

use super::*;
use crate::error::ErrorCode;
use crate::fakes::FakeWorld;
use crate::usecases::tree::{CreateFolder, create_folder};
use crate::usecases::webhooks::deliver::DeliverJob;
use crate::usecases::webhooks::manage::tests::{Setup, create, manager, setup};
use crate::usecases::webhooks::manage::{WebhookPatch, update_webhook};

/// Appends `kind` on `node` and returns its sequence number.
async fn append(world: &FakeWorld, kind: EventKind, node: &Node, mime: Option<&str>) -> EventSeq {
    let mut event = NewEvent::new(world.tenant(), kind, None).node(node);
    if let Some(mime) = mime {
        event = event.field("mime_type", mime);
    }
    let mut tx = world.uow.begin().await.unwrap();
    tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
    EventSeq(world.uow.state().await.events.last_seq)
}

async fn subfolder(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    let cmd = CreateFolder {
        parent: parent.id,
        name: name.into(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
}

fn handler(world: &FakeWorld) -> ReplayJob {
    let s = &world.services;
    ReplayJob::new(s.uow.clone(), s.ids.clone(), s.clock.clone())
}

async fn jobs_of(world: &FakeWorld, kind: &str) -> Vec<Job> {
    let state = world.uow.state().await;
    state
        .jobs
        .jobs
        .values()
        .filter(|j| j.kind == kind)
        .cloned()
        .collect()
}

/// Runs every queued replay job.
async fn run_replays(world: &FakeWorld) {
    for job in jobs_of(world, ReplayJob::KIND).await {
        handler(world).run(&job).await.unwrap();
    }
}

/// The delivered event sequence numbers of `generation`, in order.
async fn delivered(world: &FakeWorld, id: WebhookId, generation: u32) -> Vec<EventSeq> {
    let state = world.uow.state().await;
    let mut seqs: Vec<EventSeq> = state
        .webhook_deliveries
        .deliveries
        .values()
        .filter(|d| d.subscription == id && d.generation == generation)
        .map(|d| d.event_seq)
        .collect();
    seqs.sort();
    seqs
}

fn folder_filter(s: &Setup) -> WebhookFilter {
    WebhookFilter {
        folders: vec![s.folder.id],
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    }
}

#[tokio::test]
async fn a_replay_redelivers_every_matching_event_after_the_cursor() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let webhook = create(&s, &alice, folder_filter(&s)).await;
    let inner = subfolder(w, &s.folder, "Inner").await;
    let root = w
        .uow
        .state()
        .await
        .tree
        .find(w.tenant(), s.folder.parent.unwrap())
        .cloned();
    let root = root.unwrap();

    let cursor = append(w, EventKind::FileCreated, &s.folder, None).await;
    let after_cursor = append(w, EventKind::FileCreated, &s.folder, None).await;
    append(w, EventKind::FileRenamed, &s.folder, None).await;
    append(w, EventKind::FileCreated, &root, None).await;
    let in_subtree = append(w, EventKind::FileCreated, &inner, None).await;

    let replay = replay_webhook(&w.services, &alice, webhook.id, cursor)
        .await
        .unwrap();
    assert_eq!(replay.generation, 1);
    assert_eq!(replay.up_to, in_subtree);
    let stored = super::super::manage::get_webhook(&w.services, &alice, webhook.id).await;
    assert_eq!(stored.unwrap().generation, 1);
    assert_eq!(jobs_of(w, ReplayJob::KIND).await.len(), 1);
    let events = w.uow.events_of(EventKind::WebhookReplayed).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].actor, Some(alice.subject.clone()));
    assert_eq!(events[0].payload["subscription_id"], webhook.id.to_string());
    assert_eq!(events[0].payload["from_seq"], cursor.0);

    // An event committed after the request is the dispatcher's, not the replay's.
    append(w, EventKind::FileCreated, &s.folder, None).await;
    run_replays(w).await;
    assert_eq!(
        delivered(w, webhook.id, 1).await,
        [after_cursor, in_subtree]
    );
    let deliver = jobs_of(w, DeliverJob::KIND).await;
    assert_eq!(deliver.len(), 2, "one attempt queued per delivery");
    let state = w.uow.state().await;
    for job in &deliver {
        let id: Uuid = job.payload["delivery"].as_str().unwrap().parse().unwrap();
        let key = (w.tenant(), rustdrive_domain::DeliveryId::from_uuid(id));
        let delivery = &state.webhook_deliveries.deliveries[&key];
        assert_eq!(
            delivery.webhook_id,
            webhook_id(webhook.id, delivery.event_seq)
        );
    }

    // A retried job walks again and enqueues nothing twice.
    run_replays(w).await;
    assert_eq!(delivered(w, webhook.id, 1).await.len(), 2);
    assert_eq!(jobs_of(w, DeliverJob::KIND).await.len(), 2);
}

#[tokio::test]
async fn events_before_the_subscription_and_hidden_kinds_are_not_replayed() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let before = append(w, EventKind::FileCreated, &s.folder, None).await;
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    append(w, EventKind::FileStarred, &s.folder, None).await;
    let after = append(w, EventKind::FileCreated, &s.folder, None).await;
    replay_webhook(&w.services, &alice, webhook.id, EventSeq(0))
        .await
        .unwrap();
    run_replays(w).await;
    let seqs = delivered(w, webhook.id, 1).await;
    assert_eq!(
        seqs,
        [after],
        "not {before:?}, nor the hidden or actor-only kinds"
    );
}

#[tokio::test]
async fn mime_filters_use_the_event_field_or_the_current_node() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let filter = WebhookFilter {
        mime_types: vec!["image/*".into()],
        ..WebhookFilter::default()
    };
    let webhook = create(&s, &alice, filter).await;
    let start = EventSeq(w.uow.state().await.events.last_seq);
    let png = append(w, EventKind::FileCreated, &s.folder, Some("image/png")).await;
    append(w, EventKind::FileCreated, &s.folder, Some("text/plain")).await;
    append(w, EventKind::FileCreated, &s.folder, None).await;
    replay_webhook(&w.services, &alice, webhook.id, start)
        .await
        .unwrap();
    run_replays(w).await;
    assert_eq!(
        delivered(w, webhook.id, 1).await,
        [png],
        "a folder has no MIME type"
    );
}

#[tokio::test]
async fn a_long_range_is_walked_in_batches() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    let start = EventSeq(w.uow.state().await.events.last_seq);
    let total = usize::from(BATCH) + 5;
    for _ in 0..total {
        append(w, EventKind::FileCreated, &s.folder, None).await;
    }
    replay_webhook(&w.services, &alice, webhook.id, start)
        .await
        .unwrap();
    run_replays(w).await;
    assert_eq!(delivered(w, webhook.id, 1).await.len(), total);
}

#[tokio::test]
async fn only_the_owner_replays_an_active_subscription() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let webhook = create(&s, &alice, WebhookFilter::default()).await;

    let bob = manager(w, "bob");
    let err = replay_webhook(&w.services, &bob, webhook.id, EventSeq(0))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let plain = w.ctx("alice");
    let err = replay_webhook(&w.services, &plain, webhook.id, EventSeq(0))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let admin = w.admin_ctx("root");
    replay_webhook(&w.services, &admin, webhook.id, EventSeq(0))
        .await
        .unwrap();

    let disable = WebhookPatch {
        active: Some(false),
        ..WebhookPatch::default()
    };
    let disabled = update_webhook(&w.services, &s.egress, &alice, webhook.id, disable)
        .await
        .unwrap();
    assert_eq!(disabled.status, WebhookStatus::Disabled);
    let err = replay_webhook(&w.services, &alice, webhook.id, EventSeq(0))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert_eq!(w.uow.events_of(EventKind::WebhookReplayed).await.len(), 1);
}

/// Claims and completes the queued replay job, as a worker would.
async fn finish_replay(world: &FakeWorld) {
    use crate::ports::job_queue::{Claim, KindLimit};
    let now = world.clock.now();
    let kinds = [KindLimit {
        kind: ReplayJob::KIND.into(),
        max_running: 2,
        max_attempts: 5,
    }];
    let claim = Claim {
        worker: "w1",
        kinds: &kinds,
        now,
        lease_until: now + time::Duration::minutes(1),
    };
    let mut tx = world.uow.begin().await.unwrap();
    let job = tx.jobs().claim(&claim).await.unwrap().unwrap();
    assert!(tx.jobs().succeed(job.key(), "w1", now).await.unwrap());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_second_replay_while_one_is_unfinished_is_a_conflict() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    replay_webhook(&w.services, &alice, webhook.id, EventSeq(0))
        .await
        .unwrap();

    let err = replay_webhook(&w.services, &alice, webhook.id, EventSeq(0))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    let stored = super::super::manage::get_webhook(&w.services, &alice, webhook.id).await;
    assert_eq!(stored.unwrap().generation, 1, "the generation is unchanged");
    assert_eq!(jobs_of(w, ReplayJob::KIND).await.len(), 1);
    assert_eq!(w.uow.events_of(EventKind::WebhookReplayed).await.len(), 1);

    finish_replay(w).await;
    let replay = replay_webhook(&w.services, &alice, webhook.id, EventSeq(0))
        .await
        .unwrap();
    assert_eq!(replay.generation, 2, "a finished replay frees the slot");
}

#[tokio::test]
async fn the_job_stops_for_a_deleted_or_disabled_subscription() {
    let s = setup().await;
    let w = &s.world;
    let alice = manager(w, "alice");
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    let start = EventSeq(w.uow.state().await.events.last_seq);
    append(w, EventKind::FileCreated, &s.folder, None).await;
    replay_webhook(&w.services, &alice, webhook.id, start)
        .await
        .unwrap();
    super::super::manage::delete_webhook(&w.services, &alice, webhook.id)
        .await
        .unwrap();
    run_replays(w).await;
    assert_eq!(jobs_of(w, DeliverJob::KIND).await.len(), 0);

    let malformed = Job {
        payload: serde_json::json!({"subscription": "x"}),
        ..jobs_of(w, ReplayJob::KIND).await[0].clone()
    };
    let err = handler(w).run(&malformed).await.unwrap_err();
    assert!(
        !err.retryable,
        "a malformed payload is dead-lettered at once"
    );
}
