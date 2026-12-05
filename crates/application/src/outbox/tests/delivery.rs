//! The request path: delivery, compensation, and entries left to the relay.

use async_trait::async_trait;
use rustdrive_domain::{EventKind, RelationshipBatch};

use super::*;
use crate::error::ErrorCode;
use crate::outbox::tuples::{enqueue, parent_of, reparent, writes};
use crate::outbox::{Compensation, GraphUndo};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::tree::{UpdateNode, update_node};
use crate::{AppError, RequestContext};

async fn create(world: &FakeWorld, name: &str) -> Result<rustdrive_domain::Node, AppError> {
    let (_, root) = world.personal_drive("alice").await;
    let cmd = CreateFolder {
        parent: root.id,
        name: name.to_owned(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd).await
}

async fn named(world: &FakeWorld, name: &str) -> bool {
    let state = world.uow.state().await;
    state.tree.nodes.values().any(|n| n.name.as_str() == name)
}

#[tokio::test]
async fn a_created_node_is_in_the_graph_when_the_request_returns() {
    let (world, graph) = world();
    let node = create(&world, "a").await.unwrap();

    assert_eq!(parents(&world, node.id), [parent_of(&node).unwrap()]);
    assert_eq!(states(&world).await, [OutboxState::Delivered]);
    assert_eq!(graph.written().len(), 1);
}

#[tokio::test]
async fn a_graph_outage_while_creating_leaves_no_node_and_the_relay_cleans_up() {
    let (world, graph) = world();
    graph.then(down());
    graph.then(down());

    let err = create(&world, "a").await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(!named(&world, "a").await, "the folder is removed again");
    let deleted = world.uow.events_of(EventKind::FileDeleted).await;
    assert_eq!(deleted[0].payload["reason"], "compensated");
    // The write's outcome is unknown: its inverse follows it, and the relay retries it.
    let entries = entries(&world).await;
    assert_eq!(
        entries.iter().map(|e| e.state).collect::<Vec<_>>(),
        [OutboxState::Cancelled, OutboxState::Pending]
    );
    assert_eq!(entries[1].batch, entries[0].batch.inverse());
    assert_eq!(entries[1].attempts, 1, "delivered at once, and failed");

    run_relay(&world, &graph).await;
    assert_eq!(states(&world).await[1], OutboxState::Delivered);
    assert_eq!(world.rebac.relationships(), []);
}

#[tokio::test]
async fn a_write_that_landed_before_timing_out_is_undone() {
    let (world, graph) = world();
    graph.then(Script::LandThenFail);

    let err = create(&world, "a").await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert_eq!(graph.written().len(), 2, "the write, then its inverse");
    assert_eq!(world.rebac.relationships(), []);
    assert_eq!(
        states(&world).await,
        [OutboxState::Cancelled, OutboxState::Delivered]
    );
}

#[tokio::test]
async fn a_rejected_write_changed_nothing_and_is_only_cancelled() {
    let (world, graph) = world();
    graph.then(Script::Fail(RebacError::Rejected(
        "unknown relation".into(),
    )));

    let err = create(&world, "a").await.unwrap_err();

    assert_eq!(err.code(), ErrorCode::Internal);
    assert!(!named(&world, "a").await);
    assert_eq!(states(&world).await, [OutboxState::Cancelled]);
}

#[tokio::test]
async fn a_failed_move_moves_the_node_back() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(&world, root.id, "a").await;
    let b = folder(&world, root.id, "b").await;
    let c = folder(&world, a.id, "c").await;
    graph.then(down());

    let cmd = UpdateNode {
        parent: Some(b.id),
        name: Some("renamed".into()),
        ..UpdateNode::new(c.id)
    };
    let err = update_node(&world.services, &world.ctx("alice"), cmd, |_| Ok(()))
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let state = world.uow.state().await;
    let back = &state.tree.nodes[&c.id];
    assert_eq!((back.parent, back.name.as_str()), (Some(a.id), "c"));
    run_relay(&world, &graph).await;
    assert_eq!(parents(&world, c.id), [parent_of(&c).unwrap()]);
}

#[tokio::test]
async fn an_entry_behind_an_older_change_is_left_to_the_relay_and_delivered_in_order() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(&world, root.id, "a").await;
    let c = folder(&world, root.id, "c").await;
    // An older change to `c` is still pending (a crash after its commit).
    let mut tx = world.uow.begin().await.unwrap();
    let older = writes(vec![parent_of(&c).unwrap()]);
    enqueue(tx.as_mut(), older).await.unwrap();
    tx.commit().await.unwrap();
    let before = graph.written().len();

    let cmd = UpdateNode {
        parent: Some(a.id),
        ..UpdateNode::new(c.id)
    };
    update_node(&world.services, &world.ctx("alice"), cmd, |_| Ok(()))
        .await
        .expect("the move is committed; the relay delivers it");

    assert_eq!(
        graph.written().len(),
        before,
        "nothing was sent out of order"
    );
    run_relay(&world, &graph).await;
    let sent = graph.written();
    assert_eq!(sent.len(), before + 2);
    let moved = world.uow.state().await.tree.nodes[&c.id].clone();
    assert_eq!(sent[before + 1].ops(), reparent(&moved, root.id).unwrap());
    assert_eq!(parents(&world, c.id), [parent_of(&moved).unwrap()]);
}

#[tokio::test]
async fn without_a_graph_entries_wait_for_one() {
    let (mut world, _) = world();
    world.services.relationships = Relationships::without_graph(world.uow.clone());

    create(&world, "a").await.unwrap();

    assert_eq!(states(&world).await, [OutboxState::Pending]);
    assert_eq!(world.rebac.calls(), 0);
}

/// A compensation whose transaction fails.
struct Broken;

#[async_trait]
impl Compensation for Broken {
    async fn undo(&self, _: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        Err(AppError::unavailable("the database is gone"))
    }
}

/// Undoes nothing and keeps the graph change.
struct Keep;

#[async_trait]
impl Compensation for Keep {
    async fn undo(&self, _: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        Ok(GraphUndo::Keep)
    }
}

async fn committed(world: &FakeWorld, ctx: &RequestContext) -> Vec<crate::ports::OutboxId> {
    let (_, root) = world.personal_drive("alice").await;
    let node = rustdrive_domain::Node {
        id: rustdrive_domain::NodeId::from_uuid(uuid::Uuid::from_u128(99)),
        parent: Some(root.id),
        depth: 1,
        ..root
    };
    let mut tx = world.uow.begin().await.unwrap();
    let ids = enqueue(tx.as_mut(), writes(vec![parent_of(&node).unwrap()]))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ctx.tenant, world.tenant());
    ids
}

#[tokio::test]
async fn when_compensation_fails_the_change_goes_to_the_relay_instead() {
    let (world, graph) = world();
    let ctx = world.ctx("alice");
    let ids = committed(&world, &ctx).await;
    graph.then(down());

    let err = world
        .services
        .relationships
        .deliver(ctx.tenant, &ids, &Broken)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    let entries = entries(&world).await;
    assert_eq!((entries.len(), entries[0].state), (1, OutboxState::Pending));
    assert_eq!((entries[0].attempts, entries[0].lease), (1, None));
    run_relay(&world, &graph).await;
    assert_eq!(states(&world).await, [OutboxState::Delivered]);
}

#[tokio::test]
async fn a_kept_change_is_retried_by_the_relay() {
    let (world, graph) = world();
    let ctx = world.ctx("alice");
    let ids = committed(&world, &ctx).await;
    graph.then(down());

    let relationships = &world.services.relationships;
    let err = relationships.deliver(ctx.tenant, &ids, &Keep).await;

    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
    assert_eq!(states(&world).await, [OutboxState::Pending]);
    run_relay(&world, &graph).await;
    assert_eq!(states(&world).await, [OutboxState::Delivered]);
}

/// `deliver_in_force` waits for an entry the relay holds, and counts it once the relay has
/// delivered it.
#[tokio::test]
async fn delivering_in_force_waits_for_an_entry_the_relay_holds() {
    let (world, graph) = world();
    let ctx = world.ctx("alice");
    let ids = committed(&world, &ctx).await;
    let mut tx = world.uow.begin().await.unwrap();
    let lease = std::time::Duration::from_secs(30);
    let held = tx.outbox().claim(ctx.tenant, ids[0], lease).await.unwrap();
    tx.commit().await.unwrap();
    let uow = world.uow.clone();
    let relay = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let mut tx = uow.begin().await.unwrap();
        tx.outbox().mark_delivered(&held.unwrap()).await.unwrap();
        tx.commit().await.unwrap();
    });

    let relationships = &world.services.relationships;
    relationships
        .deliver_in_force(ctx.tenant, &ids, &Revert)
        .await
        .unwrap();

    relay.await.unwrap();
    assert_eq!(states(&world).await, [OutboxState::Delivered]);
    assert!(
        graph.written().is_empty(),
        "the relay wrote it, not the request"
    );
}

/// Past the claim lease an entry still held elsewhere is an unknown outcome: compensated, 503.
#[tokio::test(start_paused = true)]
async fn delivering_in_force_gives_up_after_the_lease() {
    let (world, _graph) = world();
    let ctx = world.ctx("alice");
    let ids = committed(&world, &ctx).await;
    let mut tx = world.uow.begin().await.unwrap();
    let lease = std::time::Duration::from_secs(3600);
    tx.outbox().claim(ctx.tenant, ids[0], lease).await.unwrap();
    tx.commit().await.unwrap();

    let relationships = &world.services.relationships;
    let err = relationships
        .deliver_in_force(ctx.tenant, &ids, &Revert)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Unavailable);
    // Its holder may still deliver it, so its inverse follows it.
    let entries = entries(&world).await;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].batch, entries[0].batch.inverse());
}

/// Undoes nothing in the domain and reverts the graph.
struct Revert;

#[async_trait]
impl Compensation for Revert {
    async fn undo(&self, _: &mut dyn Tx) -> Result<GraphUndo, AppError> {
        Ok(GraphUndo::Revert)
    }
}

#[tokio::test]
async fn a_multi_entry_delivery_cancels_the_rest_and_reverts_what_it_sent_newest_first() {
    let (world, graph) = world();
    let (_, root) = world.personal_drive("alice").await;
    let mut tx = world.uow.begin().await.unwrap();
    let mut ids = Vec::new();
    for n in 1..=3u128 {
        let node = rustdrive_domain::Node {
            id: rustdrive_domain::NodeId::from_uuid(uuid::Uuid::from_u128(n)),
            parent: Some(root.id),
            depth: 1,
            ..root.clone()
        };
        let ops = writes(vec![parent_of(&node).unwrap()]);
        ids.extend(enqueue(tx.as_mut(), ops).await.unwrap());
    }
    tx.commit().await.unwrap();
    // The first entry is delivered, the second lands but times out, the third is never sent.
    graph.then(Script::Pass);
    graph.then(Script::LandThenFail);

    let relationships = &world.services.relationships;
    let err = relationships.deliver(world.tenant(), &ids, &Revert).await;

    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
    let entries = entries(&world).await;
    let states: Vec<OutboxState> = entries.iter().map(|e| e.state).collect();
    let (cancelled, delivered) = (OutboxState::Cancelled, OutboxState::Delivered);
    assert_eq!(
        states,
        [delivered, cancelled, cancelled, delivered, delivered]
    );
    let sent: Vec<RelationshipBatch> = graph.written();
    assert_eq!(
        sent,
        [
            entries[0].batch.clone(),
            entries[1].batch.clone(),
            entries[1].batch.inverse(),
            entries[0].batch.inverse(),
        ]
    );
    assert_eq!(world.rebac.relationships(), []);
}

#[test]
fn retries_back_off_exponentially_up_to_five_minutes() {
    use std::time::Duration;
    let waits: Vec<_> = [0, 1, 3, 8, 9, 40].map(crate::outbox::retry_after).into();
    let secs = |s| Duration::from_secs(s);
    assert_eq!(
        waits,
        [secs(1), secs(2), secs(8), secs(256), secs(300), secs(300)]
    );
}
