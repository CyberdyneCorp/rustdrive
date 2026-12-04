//! The `rebac_backfill` job over phase-1 data seeded without any relationship.

use std::collections::BTreeSet;

use async_trait::async_trait;
use rustdrive_domain::{
    Access, DriveRole, Node, NodeKind, ObjectRef, Relationship, RelationshipOp,
};

use super::*;
use crate::outbox::RebacBackfill;
use crate::outbox::tuples::{drive_role, parent_of};
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{BackfillStep, Clock, IdGen};
use crate::uow::UnitOfWork;

/// Phase-1 data: what a phase-1 deployment holds when phase 2 starts.
struct Seeded {
    world: FakeWorld,
    graph: Arc<ScriptedGraph>,
    /// Every relationship the backfill must write.
    expected: BTreeSet<Relationship>,
    /// A file three folders deep in the shared drive.
    deep_file: Node,
    personal_file: Node,
}

/// Inserts a node straight into the fake database, as phase 1 did (no outbox).
async fn insert(world: &FakeWorld, parent: &Node, name: &str, kind: NodeKind) -> Node {
    let new = rustdrive_domain::NewNode {
        id: rustdrive_domain::NodeId::from_uuid(world.ids.next()),
        kind,
        name: rustdrive_domain::NodeName::parse(name).unwrap(),
        created_by: user("alice"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

async fn seed() -> Seeded {
    let (world, graph) = world();
    let mut nodes = Vec::new();
    let (personal, my_root) = world.personal_drive("alice").await;
    let docs = insert(&world, &my_root, "docs", NodeKind::Folder).await;
    let personal_file = insert(&world, &docs, "cv.pdf", NodeKind::File).await;
    nodes.extend([my_root, docs, personal_file.clone()]);

    let (team, team_root) = world.shared_drive("Team", "olga").await;
    world.add_member(team.id, "bob", DriveRole::Member).await;
    let mut parent = team_root.clone();
    nodes.push(team_root);
    for name in ["a", "b", "c"] {
        parent = insert(&world, &parent, name, NodeKind::Folder).await;
        nodes.push(parent.clone());
    }
    let deep_file = insert(&world, &parent, "plan.txt", NodeKind::File).await;
    nodes.push(deep_file.clone());
    let trashed = insert(&world, &parent, "old.txt", NodeKind::File).await;
    let trash = rustdrive_domain::Trash {
        at: world.clock.now(),
        by: user("olga"),
        root: trashed.id,
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree()
        .trash_subtree(world.tenant(), trashed.id, &trash)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    nodes.push(trashed);

    let mut expected: BTreeSet<Relationship> =
        nodes.iter().map(|n| parent_of(n).unwrap()).collect();
    expected.extend(drive_role(&personal, &user("alice"), DriveRole::Organizer).unwrap());
    expected.extend(drive_role(&team, &user("olga"), DriveRole::Organizer).unwrap());
    expected.extend(drive_role(&team, &user("bob"), DriveRole::Member).unwrap());
    Seeded {
        world,
        graph,
        expected,
        deep_file,
        personal_file,
    }
}

fn backfill(world: &FakeWorld) -> Arc<RebacBackfill> {
    Arc::new(RebacBackfill::new(world.uow.clone()).with_page(2))
}

/// Every relationship operation in the outbox, in order.
async fn enqueued(world: &FakeWorld) -> Vec<RelationshipOp> {
    let entries = entries(world).await;
    entries
        .iter()
        .flat_map(|e| e.batch.ops().to_vec())
        .collect()
}

async fn decide(world: &FakeWorld, who: &str, access: Access, node: &Node) -> Decision {
    let check = Check::new(world.tenant(), user(who), access, ObjectRef::node(node)).unwrap();
    world.rebac.check(&check).await.unwrap()
}

#[tokio::test]
async fn the_backfill_gives_phase_1_users_their_phase_1_access() {
    let Seeded {
        world,
        graph,
        expected,
        deep_file,
        personal_file,
    } = seed().await;

    run(backfill(&world)).await.unwrap();
    run_relay(&world, &graph).await;

    let written: BTreeSet<Relationship> = world.rebac.relationships().into_iter().collect();
    assert_eq!(written, expected);
    // A phase-1 member keeps write on everything in the shared drive, without manage.
    assert_eq!(
        decide(&world, "bob", Access::Write, &deep_file).await,
        Decision::Allowed
    );
    assert_eq!(
        decide(&world, "bob", Access::Manage, &deep_file).await,
        Decision::Denied
    );
    assert_eq!(
        decide(&world, "olga", Access::Manage, &deep_file).await,
        Decision::Allowed
    );
    assert_eq!(
        decide(&world, "alice", Access::Manage, &personal_file).await,
        Decision::Allowed
    );
    assert_eq!(
        decide(&world, "bob", Access::Read, &personal_file).await,
        Decision::Denied
    );
}

/// A lock that is lost after `left` checks, as when a worker is killed mid-run.
#[derive(Debug)]
struct Dying {
    left: usize,
}

#[async_trait]
impl SingletonGuard for Dying {
    async fn still_held(&mut self) -> bool {
        self.left = self.left.saturating_sub(1);
        self.left > 0
    }

    async fn release(self: Box<Self>) -> Result<(), crate::AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_killed_backfill_resumes_where_it_stopped_and_enqueues_nothing_twice() {
    let Seeded {
        world, expected, ..
    } = seed().await;
    let job = backfill(&world);

    job.tick(&mut Dying { left: 2 }).await.unwrap();
    let partial = enqueued(&world).await;
    assert!(!partial.is_empty() && partial.len() < expected.len());
    job.tick(&mut Dying { left: 3 }).await.unwrap();
    assert!(enqueued(&world).await.len() > partial.len(), "it went on");
    job.tick(&mut Dying { left: 100 }).await.unwrap();

    let ops = enqueued(&world).await;
    let unique: std::collections::HashSet<&RelationshipOp> = ops.iter().collect();
    assert_eq!(unique.len(), ops.len(), "nothing enqueued twice");
    let writes: BTreeSet<Relationship> = ops.iter().map(|op| op.relationship().clone()).collect();
    assert_eq!(writes, expected);
    let progress = world.uow.state().await.backfill.progress;
    assert!(progress.values().all(|p| p.done));
    assert!(progress.contains_key(&(world.tenant(), BackfillStep::Nodes)));
}

#[tokio::test]
async fn a_finished_backfill_enqueues_nothing_more() {
    let Seeded { world, .. } = seed().await;
    run(backfill(&world)).await.unwrap();
    let first = entries(&world).await.len();

    run(backfill(&world)).await.unwrap();

    assert_eq!(entries(&world).await.len(), first);
}
