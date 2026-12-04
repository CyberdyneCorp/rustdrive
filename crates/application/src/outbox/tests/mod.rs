//! Outbox delivery, compensation, relay and backfill over the fakes.

mod backfill;
mod delivery;
mod relay;
mod usecases;

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rustdrive_domain::{
    BulkCheck, Check, Lookup, NodeId, Relation, Relationship, RelationshipBatch, SubjectId,
};

use super::{DeliveryTiming, OutboxRelay, Relationships};
use crate::fakes::{FakeRebac, FakeSingletonLock, FakeWorld};
use crate::jobs::{SingletonRunner, SingletonTask};
use crate::ports::{
    Decision, LookupPage, OutboxEntry, OutboxState, RebacError, RebacPort, ResourcePage,
};
use crate::usecases::tree::{CreateFolder, create_folder};

/// What the next graph write does.
#[derive(Debug, Clone)]
pub(super) enum Script {
    Pass,
    Fail(RebacError),
    /// The write lands, but the caller sees a timeout.
    LandThenFail,
    /// The write hangs until the test resumes it, then times out without landing: the test
    /// runs a concurrent change between the operation's commit and its compensation.
    Interleave(Arc<Gate>),
}

/// Holds a scripted write until the test has made its concurrent change.
#[derive(Debug, Default)]
pub(super) struct Gate {
    started: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl Gate {
    /// Runs `change` once the held write has started, then lets the write fail.
    pub async fn meanwhile<T>(&self, change: impl Future<Output = T>) -> T {
        self.started.notified().await;
        let out = change.await;
        self.resume.notify_one();
        out
    }
}

/// The fake graph, with scripted write failures and a record of delivered batches.
#[derive(Debug)]
pub(super) struct ScriptedGraph {
    pub rebac: Arc<FakeRebac>,
    script: Mutex<VecDeque<Script>>,
    written: Mutex<Vec<RelationshipBatch>>,
}

impl ScriptedGraph {
    fn new(rebac: Arc<FakeRebac>) -> Self {
        Self {
            rebac,
            script: Mutex::new(VecDeque::new()),
            written: Mutex::new(Vec::new()),
        }
    }

    /// Scripts the next write.
    pub fn then(&self, script: Script) {
        self.script.lock().unwrap().push_back(script);
    }

    /// Every batch that reached the graph, in order.
    pub fn written(&self) -> Vec<RelationshipBatch> {
        self.written.lock().unwrap().clone()
    }
}

#[async_trait]
impl RebacPort for ScriptedGraph {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.rebac.check(check).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.rebac.check_bulk(checks).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.rebac.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        let next = self.script.lock().unwrap().pop_front();
        match next {
            Some(Script::Fail(err)) => return Err(err),
            Some(Script::Interleave(gate)) => {
                gate.started.notify_one();
                gate.resume.notified().await;
                return Err(RebacError::Unavailable("timed out".into()));
            }
            _ => {}
        }
        self.rebac.write(batch).await?;
        self.written.lock().unwrap().push(batch.clone());
        match next {
            Some(Script::LandThenFail) => Err(RebacError::Unavailable("timed out".into())),
            _ => Ok(()),
        }
    }
}

/// A world whose use cases deliver to a scripted graph.
pub(super) fn world() -> (FakeWorld, Arc<ScriptedGraph>) {
    let mut world = FakeWorld::new();
    let graph = Arc::new(ScriptedGraph::new(world.rebac.clone()));
    world.services.relationships =
        Relationships::new(graph.clone(), world.uow.clone(), DeliveryTiming::default());
    (world, graph)
}

pub(super) fn down() -> Script {
    Script::Fail(RebacError::Unavailable("fake Pyloros is down".into()))
}

/// Every outbox entry, oldest first.
pub(super) async fn entries(world: &FakeWorld) -> Vec<OutboxEntry> {
    let state = world.uow.state().await;
    state.outbox.entries.values().cloned().collect()
}

pub(super) async fn states(world: &FakeWorld) -> Vec<OutboxState> {
    entries(world).await.iter().map(|e| e.state).collect()
}

/// The `parent` relationships of `node` in the graph.
pub(super) fn parents(world: &FakeWorld, node: NodeId) -> Vec<Relationship> {
    world
        .rebac
        .relationships()
        .into_iter()
        .filter(|r| r.relation() == Relation::Parent && r.object().id() == node.as_uuid())
        .collect()
}

pub(super) fn relay_of(world: &FakeWorld, graph: Arc<ScriptedGraph>) -> OutboxRelay {
    OutboxRelay::new(graph, world.uow.clone(), DeliveryTiming::default())
}

/// Runs one relay pass once every lease and delivery window has passed.
pub(super) async fn run_relay(world: &FakeWorld, graph: &Arc<ScriptedGraph>) {
    world.clock.advance(DeliveryTiming::default().lease);
    run(Arc::new(relay_of(world, graph.clone())))
        .await
        .expect("the relay pass succeeds");
}

/// One step of a singleton on a fresh lock.
pub(super) async fn run(task: Arc<dyn SingletonTask>) -> Result<(), crate::AppError> {
    let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), task);
    runner.step().await.map(drop)
}

pub(super) async fn folder(
    world: &FakeWorld,
    parent: NodeId,
    name: &str,
) -> rustdrive_domain::Node {
    let cmd = CreateFolder {
        parent,
        name: name.to_owned(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
}

pub(super) fn user(name: &str) -> SubjectId {
    SubjectId::new(name)
}
