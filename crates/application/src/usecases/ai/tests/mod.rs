//! AI insights over the fakes (tasks 3.1 to 3.4 and 3.7).

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{
    Blob, BlobId, BlobState, Event, EventKind, Insight, InsightOutcome, InsightReason, Node,
    NodeId, SubjectId,
};

use super::testing::{self, ai_job, run_ai_jobs, turn_on};
use super::*;
use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeModelGateway, FakeWorld, GatewayRequest};
use crate::jobs::Finished;
use crate::ports::Clock as _;
use crate::ports::job_queue::Job;
use crate::ports::model_gateway::GatewayError;
use crate::usecases::Services;
use crate::usecases::keys::{KeyManager, ShredTarget};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

mod access;
mod consent;
mod deleting;
mod describable;
mod dropping;
mod job;
mod request;
mod sweep;

const TEXT: &[u8] = b"Dear Ann, the invoice is due in May.";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n a small picture";

/// Alice's drive in an organization that consented, with the fake gateway.
struct Env {
    world: FakeWorld,
    root: Node,
    gateway: Arc<FakeModelGateway>,
    /// Kept between runs, for its breaker.
    job: AiProcessJob,
}

/// The feature on, and no consent.
async fn unconsented() -> Env {
    unconsented_in(FakeWorld::new()).await
}

async fn unconsented_in(mut world: FakeWorld) -> Env {
    turn_on(&mut world.services.settings);
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let gateway = Arc::new(FakeModelGateway::default());
    let job = ai_job(&world.services, gateway.clone());
    Env {
        world,
        root,
        gateway,
        job,
    }
}

async fn env() -> Env {
    env_in(FakeWorld::new()).await
}

async fn env_in(world: FakeWorld) -> Env {
    let env = unconsented_in(world).await;
    testing::consent(env.s(), &env.world.admin_ctx("admin")).await;
    env
}

impl Env {
    fn s(&self) -> &Services {
        &self.world.services
    }

    async fn upload(&self, name: &str, data: &[u8]) -> Node {
        self.upload_in(self.root.id, name, data).await
    }

    async fn upload_in(&self, folder: NodeId, name: &str, data: &[u8]) -> Node {
        let ctx = self.world.ctx("alice");
        upload_bytes(&self.world, &ctx, folder, name, data)
            .await
            .node
    }

    async fn ask(&self, node: NodeId) -> Result<InsightsAnswer, AppError> {
        self.ask_as("alice", node).await
    }

    async fn ask_as(&self, who: &str, node: NodeId) -> Result<InsightsAnswer, AppError> {
        request_insights(self.s(), &self.world.ctx(who), node).await
    }

    async fn read(&self, node: NodeId) -> Result<InsightsAnswer, AppError> {
        read_insights(self.s(), &self.world.ctx("alice"), node).await
    }

    async fn view(&self, node: NodeId) -> InsightsView {
        match self.read(node).await.unwrap() {
            InsightsAnswer::Ready(view) => *view,
            other => panic!("not ready: {other:?}"),
        }
    }

    async fn queue(&self, node: NodeId) {
        let answer = self.ask(node).await.unwrap();
        assert!(matches!(answer, InsightsAnswer::Pending), "{answer:?}");
    }

    async fn run_due(&self) -> Vec<Finished> {
        run_ai_jobs(self.s(), &self.job).await
    }

    /// Asks for `node`'s insights and runs the job.
    async fn make(&self, node: NodeId) -> InsightsView {
        self.queue(node).await;
        assert_eq!(self.run_due().await, [Finished::Succeeded]);
        self.view(node).await
    }

    async fn tick(&self) {
        testing::tick(&testing::sweep(self.s())).await.unwrap();
    }

    async fn jobs(&self) -> Vec<Job> {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.into_values();
        jobs.filter(|j| j.kind == AI_KIND).collect()
    }

    async fn records(&self) -> Vec<Insight> {
        let state = self.world.uow.state().await;
        state.insights.rows.into_values().collect()
    }

    /// The outcome of the only record.
    async fn outcome(&self) -> InsightOutcome {
        let mut records = self.records().await;
        assert_eq!(records.len(), 1, "{records:?}");
        records.remove(0).outcome
    }

    /// The document of the only record.
    async fn document(&self) -> BlobId {
        let records = self.records().await;
        assert_eq!(records.len(), 1, "{records:?}");
        records[0].document().expect("a document")
    }

    async fn blob(&self, id: BlobId) -> Blob {
        self.world.uow.state().await.blobs.blobs[&id].clone()
    }

    async fn is_readable(&self, id: BlobId) -> bool {
        let (s, tenant) = (self.s(), self.world.tenant());
        crate::usecases::keys::testing::read_blob(s.uow.as_ref(), &s.keys, &*s.blobs, tenant, id)
            .await
            .is_ok()
    }

    async fn events(&self, kind: EventKind) -> Vec<Event> {
        self.world.uow.events_of(kind).await
    }

    async fn sent(&self) -> usize {
        self.events(EventKind::AiContentSent).await.len()
    }

    /// The files counted today.
    async fn counted(&self) -> u64 {
        let state = self.world.uow.state().await;
        state.ai_usage.values().map(|day| day.files).sum()
    }

    fn advance(&self, by: Duration) {
        self.world.clock.advance(by);
    }

    async fn shred(&self, target: ShredTarget) {
        let manager = KeyManager::from_services(self.s());
        let (tenant, keys) = (self.world.tenant(), SubjectId::new("keys"));
        manager.shred(tenant, &keys, target).await.unwrap();
    }

    async fn shred_file(&self, file: &Node) {
        let version = file.current_version.unwrap();
        self.shred(ShredTarget::Blob { version }).await;
    }

    async fn folder(&self, name: &str) -> Node {
        use crate::usecases::tree::{CreateFolder, create_folder};
        let cmd = CreateFolder {
            parent: self.root.id,
            name: name.into(),
        };
        let view = create_folder(self.s(), &self.world.ctx("alice"), cmd).await;
        view.unwrap()
    }

    async fn set_confidential(&self, folder: NodeId, confidential: bool) {
        use crate::usecases::upload::set_confidential;
        let ctx = self.world.ctx("alice");
        set_confidential(self.s(), &ctx, folder, confidential)
            .await
            .unwrap();
    }

    async fn trash(&self, node: NodeId) {
        let ctx = self.world.ctx("alice");
        crate::usecases::tree::trash_node(self.s(), &ctx, node)
            .await
            .unwrap();
    }
}

fn code<T: std::fmt::Debug>(answer: Result<T, AppError>) -> ErrorCode {
    answer.expect_err("an error").code()
}

fn unavailable(status: u16) -> GatewayError {
    GatewayError::Unavailable {
        status,
        retry_after: None,
    }
}
