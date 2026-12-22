//! The dispatcher, the delivery job and the retention singleton over the fakes (tasks 3.3,
//! 3.4, 3.9). They run with either authorization backend (`RUSTDRIVE_TEST_AUTHZ`).

mod ai;
mod confidential;
mod deliver;
mod dispatch;
mod failure_run;
mod insights;
mod outages;
mod quota;
mod receiver_doc;
mod retention;
mod thumbnails;

use std::sync::Arc;

use bytes::Bytes;
use rustdrive_domain::{
    DeliveryState, Event, EventSeq, Node, Role, SubjectId, TargetUrl, Webhook, WebhookDelivery,
    WebhookFilter, WebhookId, WebhookStatus,
};

use super::WebhookSettings;
use super::deliver::{DeliverJob, DeliveryPorts};
use super::dispatch::Dispatcher;
use crate::context::RequestContext;
use crate::fakes::{FakeEgress, FakeRoleDirectory, FakeWorld};
use crate::jobs::{JobError, JobHandler};
use crate::ports::AuthzPort;
use crate::ports::job_queue::{Job, JobState};
use crate::usecases::tree::{CreateFolder, UpdateNode, create_folder, update_node};
use crate::usecases::upload::testing::provision_keys;
use crate::usecases::upload::{SimpleUpload, Uploaded, simple_upload, target_from};
use crate::webhooks::secret::{self, WebhookSecret};

pub const TARGET: &str = "https://hooks.example.com/rd";

/// A world with the dispatcher started, `alice` (an admin, so she holds
/// `drive.webhooks.manage`) and her personal drive.
pub struct Env {
    pub world: FakeWorld,
    pub egress: Arc<FakeEgress>,
    pub roles: Arc<FakeRoleDirectory>,
    pub alice: RequestContext,
    pub root: Node,
}

impl Env {
    pub async fn new() -> Self {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let roles = Arc::new(FakeRoleDirectory::default());
        roles.set(world.tenant(), "alice", &[Role::Admin]);
        let (_, root) = world.personal_drive("alice").await;
        let env = Self {
            alice: world.ctx("alice"),
            egress: Arc::new(FakeEgress::default()),
            roles,
            root,
            world,
        };
        // The first run takes its position at the watermark.
        assert!(env.dispatcher().dispatch_batch().await.unwrap());
        env
    }

    pub fn dispatcher(&self) -> Dispatcher {
        let s = &self.world.services;
        let interval = WebhookSettings::default().dispatch_interval;
        Dispatcher::new(s.uow.clone(), s.clock.clone(), s.ids.clone(), interval)
    }

    pub fn deliverer(&self) -> DeliverJob {
        self.deliverer_with(self.world.services.authz.clone())
    }

    /// [`Self::deliverer`] asking `authz` for read access.
    pub fn deliverer_with(&self, authz: Arc<dyn AuthzPort>) -> DeliverJob {
        let s = &self.world.services;
        DeliverJob::new(DeliveryPorts {
            uow: s.uow.clone(),
            authz,
            keys: s.keys.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            egress: self.egress.clone(),
            roles: self.roles.clone(),
            settings: WebhookSettings::default(),
        })
    }

    /// Dispatches until caught up.
    pub async fn dispatch(&self) {
        let dispatcher = self.dispatcher();
        while !dispatcher.dispatch_batch().await.unwrap() {}
    }

    /// A subscription of `owner` to `filter`, starting at the current watermark.
    pub async fn subscribe(&self, owner: &str, filter: WebhookFilter) -> (Webhook, WebhookSecret) {
        let s = &self.world.services;
        let secret = WebhookSecret::generate(&*s.kms).await.unwrap();
        let id = WebhookId::from_uuid(s.ids.next());
        let tenant = self.world.tenant();
        let mut tx = s.uow.begin().await.unwrap();
        let start_seq = tx.event_reader().safe_watermark().await.unwrap();
        let sealed = secret::seal(&s.keys, tx.tenants(), (tenant, id), &secret);
        let sealed = sealed.await.unwrap();
        let now = s.clock.now();
        let webhook = Webhook {
            id,
            tenant,
            owner: SubjectId::new(owner),
            target_url: TargetUrl::parse(TARGET).unwrap(),
            filter,
            sealed_secret: sealed.ciphertext,
            kek_version: sealed.kek_version,
            status: WebhookStatus::Active,
            disabled_reason: None,
            failing_since: None,
            start_seq,
            generation: 0,
            created_at: now,
            updated_at: now,
        };
        tx.webhooks().insert(&webhook).await.unwrap();
        tx.commit().await.unwrap();
        (webhook, secret)
    }

    pub async fn folder(&self, ctx: &RequestContext, parent: &Node, name: &str) -> Node {
        let cmd = CreateFolder {
            parent: parent.id,
            name: name.into(),
        };
        create_folder(&self.world.services, ctx, cmd).await.unwrap()
    }

    pub async fn upload(
        &self,
        ctx: &RequestContext,
        parent: &Node,
        name: &str,
        mime: &str,
    ) -> Uploaded {
        let cmd = SimpleUpload {
            target: target_from(Some(parent.id), Some(name.into()), None).unwrap(),
            mime_type: mime.into(),
            body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(CONTENT))])),
        };
        simple_upload(&self.world.services, ctx, cmd).await.unwrap()
    }

    pub async fn rename(&self, ctx: &RequestContext, node: &Node, name: &str) {
        let cmd = UpdateNode {
            id: node.id,
            name: Some(name.into()),
            parent: None,
            description: None,
            confidential: None,
            starred: None,
        };
        let s = &self.world.services;
        update_node(s, ctx, cmd, |_| Ok(())).await.unwrap();
    }

    /// Every stored event after `after`.
    pub async fn events_after(&self, after: EventSeq) -> Vec<Event> {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        let events = state.events.events.iter().filter(|e| e.seq > after);
        events.cloned().collect()
    }

    pub async fn deliveries(&self, subscription: &Webhook) -> Vec<WebhookDelivery> {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        let table = &state.webhook_deliveries.deliveries;
        let mut out: Vec<_> = table
            .values()
            .filter(|d| d.subscription == subscription.id)
            .cloned()
            .collect();
        out.sort_by_key(|d| d.event_seq);
        out
    }

    pub async fn webhook(&self, id: WebhookId) -> Webhook {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        state.webhooks.subscriptions[&(self.world.tenant(), id)].clone()
    }

    /// Queued `webhook.deliver` jobs, oldest due first.
    pub async fn queued(&self) -> Vec<Job> {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        let mut jobs: Vec<Job> = state
            .jobs
            .jobs
            .values()
            .filter(|j| j.kind == DeliverJob::KIND && j.state == JobState::Queued)
            .cloned()
            .collect();
        jobs.sort_by_key(|j| (j.run_at, j.id));
        jobs
    }

    /// Runs `job` and marks it done, as a worker would after a successful run.
    pub async fn run(&self, job: &Job) -> Result<(), JobError> {
        let result = self.deliverer().run(job).await;
        if result.is_ok() {
            let state = self.world.uow.shared_state();
            let mut state = state.lock().await;
            state.jobs.jobs.get_mut(&job.id).unwrap().state = JobState::Succeeded;
        }
        result
    }

    /// Runs every queued delivery job once, whatever its due time.
    pub async fn run_queued(&self) {
        for job in self.queued().await {
            self.run(&job).await.unwrap();
        }
    }
}

/// The bytes every test upload holds: never in a webhook body.
pub const CONTENT: &[u8] = b"secret file content";

pub fn states(deliveries: &[WebhookDelivery]) -> Vec<DeliveryState> {
    deliveries.iter().map(|d| d.state).collect()
}
