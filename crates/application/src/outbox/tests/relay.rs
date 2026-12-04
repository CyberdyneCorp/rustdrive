//! The relay: crashed deliveries, commit order, failures.

use rustdrive_domain::{Node, NodeId, RelationshipOp};

use super::*;
use crate::error::ErrorCode;
use crate::outbox::tuples::{enqueue, parent_of, reparent, writes};
use crate::ports::OutboxId;
use crate::uow::UnitOfWork;

/// Node `n` under `parent` (not stored: only its relationships matter here).
fn node(parent: &Node, n: u128) -> Node {
    Node {
        id: NodeId::from_uuid(uuid::Uuid::from_u128(n)),
        parent: Some(parent.id),
        depth: parent.depth + 1,
        ..parent.clone()
    }
}

async fn commit(world: &FakeWorld, ops: Vec<RelationshipOp>) -> OutboxId {
    let mut tx = world.uow.begin().await.unwrap();
    let ids = enqueue(tx.as_mut(), ops).await.unwrap();
    tx.commit().await.unwrap();
    ids[0]
}

#[tokio::test]
async fn a_crashed_delivery_is_retried_in_commit_order() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let (a, b) = (node(&root, 1), node(&root, 2));
    let file = node(&a, 3);
    let created = commit(&world, writes(vec![parent_of(&file).unwrap()])).await;
    // The request path claimed the create and crashed before writing it.
    let mut tx = world.uow.begin().await.unwrap();
    let lease = DeliveryTiming::default().lease;
    let lost = tx
        .outbox()
        .claim(world.tenant(), created, lease)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(lost.is_some());
    // A later move of the same file waits behind it.
    let moved = node(&b, 3);
    commit(&world, reparent(&moved, a.id).unwrap()).await;

    world.clock.advance(DeliveryTiming::default().write_timeout);
    run(Arc::new(relay_of(&world, graph.clone())))
        .await
        .unwrap();
    assert!(
        graph.written().is_empty(),
        "the lease still holds the first"
    );

    run_relay(&world, &graph).await;
    let sent = graph.written();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].ops(), writes(vec![parent_of(&file).unwrap()]));
    assert_eq!(parents(&world, file.id), [parent_of(&moved).unwrap()]);
    assert_eq!(
        states(&world).await,
        [OutboxState::Delivered, OutboxState::Delivered]
    );
}

#[tokio::test]
async fn a_rejected_entry_is_marked_failed_and_holds_nothing_back() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let (x, y) = (node(&root, 1), node(&root, 2));
    commit(&world, writes(vec![parent_of(&x).unwrap()])).await;
    commit(&world, reparent(&node(&y, 1), root.id).unwrap()).await;
    commit(&world, writes(vec![parent_of(&y).unwrap()])).await;
    graph.then(Script::Fail(RebacError::Rejected("bad".into())));
    world.clock.advance(DeliveryTiming::default().lease);

    let err = run(Arc::new(relay_of(&world, graph.clone()))).await;

    assert_eq!(err.unwrap_err().code(), ErrorCode::Internal, "reported");
    let entries = entries(&world).await;
    let summary: Vec<_> = entries.iter().map(|e| (e.state, e.attempts)).collect();
    let (failed, delivered) = (OutboxState::Failed, OutboxState::Delivered);
    assert_eq!(summary, [(failed, 1), (delivered, 0), (delivered, 0)]);
    assert!(entries.iter().all(|e| e.lease.is_none()));
    run_relay(&world, &graph).await;
    assert_eq!(
        graph.written().len(),
        2,
        "a failed entry is never sent again"
    );
}

#[tokio::test]
async fn rejected_entries_filling_whole_rounds_do_not_stall_the_rest() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    for n in 1..=5 {
        commit(&world, writes(vec![parent_of(&node(&root, n)).unwrap()])).await;
    }
    for _ in 0..4 {
        graph.then(Script::Fail(RebacError::Rejected("bad".into())));
    }
    world.clock.advance(DeliveryTiming::default().lease);
    let relay = Arc::new(relay_of(&world, graph.clone()).with_batch(2));

    assert!(run(relay.clone()).await.is_err(), "the first round failed");
    assert!(run(relay.clone()).await.is_err(), "so did the second");
    run(relay).await.unwrap();

    let states = states(&world).await;
    assert_eq!(states[..4], [OutboxState::Failed; 4]);
    assert_eq!(states[4], OutboxState::Delivered);
}

#[tokio::test]
async fn an_unknown_outcome_backs_off_and_holds_back_its_objects() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let (a, b) = (node(&root, 1), node(&root, 2));
    let file = node(&a, 3);
    commit(&world, writes(vec![parent_of(&file).unwrap()])).await;
    commit(&world, reparent(&node(&b, 3), a.id).unwrap()).await;
    commit(&world, writes(vec![parent_of(&a).unwrap()])).await;
    graph.then(down());
    world.clock.advance(DeliveryTiming::default().lease);
    let relay = Arc::new(relay_of(&world, graph.clone()));
    assert!(run(relay.clone()).await.is_err());

    // Inside the backoff the entry and the move behind it wait; the other object does not.
    run(relay.clone()).await.unwrap();
    let pending = OutboxState::Pending;
    assert_eq!(
        states(&world).await,
        [pending, pending, OutboxState::Delivered]
    );
    assert_eq!(entries(&world).await[0].attempts, 1);

    world.clock.advance(crate::outbox::retry_after(0));
    run(relay).await.unwrap();
    assert!(
        states(&world)
            .await
            .iter()
            .all(|s| *s == OutboxState::Delivered)
    );
    assert_eq!(parents(&world, file.id), [parent_of(&node(&b, 3)).unwrap()]);
}

#[tokio::test]
async fn a_round_that_delivered_announces_it_once_per_tenant() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    for n in 1..=3 {
        commit(&world, writes(vec![parent_of(&node(&root, n)).unwrap()])).await;
    }
    let bus = Arc::new(crate::fakes::FakeEventBus::default());
    let mut wakeups = crate::ports::EventBus::subscribe(bus.as_ref())
        .await
        .unwrap();
    world.clock.advance(DeliveryTiming::default().lease);
    let relay = relay_of(&world, graph.clone()).with_bus(bus.clone());

    run(Arc::new(relay)).await.unwrap();

    let announced = world
        .uow
        .events_of(rustdrive_domain::EventKind::RelationshipsDelivered)
        .await;
    assert_eq!(announced.len(), 1);
    assert_eq!(announced[0].payload["entries"], 3);
    let woken = futures::StreamExt::next(&mut wakeups).await;
    assert_eq!(woken, Some(crate::ports::Wake::Committed(announced[0].seq)));
}

#[tokio::test]
async fn an_unreachable_graph_ends_the_pass_and_releases_the_rest() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    for n in 1..=3 {
        commit(&world, writes(vec![parent_of(&node(&root, n)).unwrap()])).await;
    }
    graph.then(down());
    world.clock.advance(DeliveryTiming::default().lease);

    let err = run(Arc::new(relay_of(&world, graph.clone()))).await;

    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
    let entries = entries(&world).await;
    assert!(entries.iter().all(|e| e.state == OutboxState::Pending));
    assert!(entries.iter().all(|e| e.lease.is_none()));
    assert_eq!(entries[0].attempts, 1);
    assert_eq!(entries[1].attempts, 0, "released without an attempt");

    run_relay(&world, &graph).await;
    assert!(
        states(&world)
            .await
            .iter()
            .all(|s| *s == OutboxState::Delivered)
    );
}

#[tokio::test]
async fn the_relay_works_through_more_entries_than_one_round() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    for n in 1..=5 {
        commit(&world, writes(vec![parent_of(&node(&root, n)).unwrap()])).await;
    }
    world.clock.advance(DeliveryTiming::default().lease);

    run(Arc::new(relay_of(&world, graph.clone()).with_batch(2)))
        .await
        .unwrap();

    assert_eq!(graph.written().len(), 5);
}
