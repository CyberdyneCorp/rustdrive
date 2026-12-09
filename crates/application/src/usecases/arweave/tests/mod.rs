//! The archive use cases, the `arweave.upload` and `arweave.poll` jobs and the credits ledger
//! over the fakes (tasks 3.1, 3.3 to 3.6 and 3.8). They run with either authorization backend
//! (`RUSTDRIVE_TEST_AUTHZ`). Arweave is [`crate::fakes::FakeArweave`] at 1 winston a byte; the
//! `arlocal_archive_*` tests come with the real adapter.

mod archive;
mod credits;
mod jobs;
mod reconcile;

use bytes::Bytes;
use rustdrive_domain::{
    ArchiveMode, ArweaveArchive, Event, EventKind, Node, Permission, SubjectId, Winston,
};

use super::archive::{ArchiveInput, ArchiveOutcome, Estimate, archive};
use super::poll::PollJob;
use super::upload::{ArchiveJobPorts, UploadJob};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::jobs::{JobError, JobHandler};
use crate::ports::job_queue::{Job, JobState};
use crate::publishing::{ArweaveSettings, Publishing};
use crate::usecases::upload::testing::provision_keys;
use crate::usecases::upload::{SimpleUpload, Uploaded, simple_upload, target_from};

/// The plaintext of every test file: never in an archive.
pub const CONTENT: &[u8] = b"quarterly figures: confidential plaintext";

/// A world where `alice` (a member whose organization grants `drive.storage.arweave_upload`)
/// owns `report.txt`, the tenant has credits, and Arweave confirms after one confirmation.
pub struct Env {
    pub world: FakeWorld,
    pub publishing: Publishing,
    pub alice: RequestContext,
    pub root: Node,
    pub file: Uploaded,
}

impl Env {
    pub async fn new() -> Self {
        let world = FakeWorld::new();
        provision_keys(&world).await;
        let (_, root) = world.personal_drive("alice").await;
        let mut alice = world.ctx("alice");
        alice.permissions.insert(Permission::ArweaveUpload);
        let mut publishing = world.publishing();
        publishing.arweave_settings = ArweaveSettings {
            confirmations: 1,
            ..ArweaveSettings::default()
        };
        let file = upload(&world, &alice, &root, "report.txt", CONTENT).await;
        let env = Self {
            world,
            publishing,
            alice,
            root,
            file,
        };
        env.grant(1_000_000).await;
        env
    }

    pub async fn grant(&self, winston: u64) -> Winston {
        let s = &self.world.services;
        let operator = SubjectId::new("operator:cli");
        let amount = Winston::new(winston);
        let org = rustdrive_domain::OrgId::new(format!("org-{}", self.world.tenant()));
        let granted = crate::usecases::credits::grant(&*s.uow, &*s.clock, &org, amount, &operator);
        granted.await.unwrap().balance
    }

    pub async fn balance(&self) -> Winston {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        tx.credits().balance(self.world.tenant()).await.unwrap()
    }

    pub async fn call(
        &self,
        ctx: &RequestContext,
        mode: ArchiveMode,
        token: Option<String>,
    ) -> Result<ArchiveOutcome, AppError> {
        let input = ArchiveInput {
            mode,
            confirmation_token: token,
        };
        let s = &self.world.services;
        archive(s, &self.publishing, ctx, self.file.node.id, input).await
    }

    pub async fn estimate(&self, mode: ArchiveMode) -> Estimate {
        match self.call(&self.alice, mode, None).await.unwrap() {
            ArchiveOutcome::Estimate(estimate) => estimate,
            other @ ArchiveOutcome::Started(_) => panic!("expected an estimate, got {other:?}"),
        }
    }

    /// Estimates then confirms an archive in `mode`.
    pub async fn archive(&self, mode: ArchiveMode) -> ArweaveArchive {
        let token = self.estimate(mode).await.token.token;
        match self.call(&self.alice, mode, Some(token)).await.unwrap() {
            ArchiveOutcome::Started(archive) => archive,
            other @ ArchiveOutcome::Estimate(_) => panic!("expected an archive, got {other:?}"),
        }
    }

    pub fn ports(&self) -> ArchiveJobPorts {
        let arweave = self.world.arweave.clone();
        let settings = self.publishing.arweave_settings;
        ArchiveJobPorts::new(&self.world.services, arweave, settings)
    }

    /// Queued jobs of `kind`, oldest due first.
    pub async fn queued(&self, kind: &str) -> Vec<Job> {
        let state = self.world.uow.shared_state();
        let state = state.lock().await;
        let mut jobs: Vec<Job> = state
            .jobs
            .jobs
            .values()
            .filter(|j| j.kind == kind && j.state == JobState::Queued)
            .cloned()
            .collect();
        jobs.sort_by_key(|j| (j.run_at, j.id));
        jobs
    }

    /// Runs `job` with `handler` and marks it done when it succeeds, as a worker would.
    pub async fn run(&self, handler: &dyn JobHandler, job: &Job) -> Result<(), JobError> {
        let result = handler.run(job).await;
        if result.is_ok() {
            let state = self.world.uow.shared_state();
            let mut state = state.lock().await;
            state.jobs.jobs.get_mut(&job.id).unwrap().state = JobState::Succeeded;
        }
        result
    }

    /// Runs every queued `arweave.upload` job once.
    pub async fn run_uploads(&self) {
        let handler = UploadJob::new(self.ports());
        for job in self.queued(super::upload::KIND).await {
            self.run(&handler, &job).await.unwrap();
        }
    }

    /// Runs every queued `arweave.poll` job once, whatever its due time.
    pub async fn run_polls(&self) {
        let handler = PollJob::new(self.ports());
        for job in self.queued(super::poll::KIND).await {
            self.run(&handler, &job).await.unwrap();
        }
    }

    pub async fn stored(&self, archive: &ArweaveArchive) -> ArweaveArchive {
        let mut tx = self.world.services.uow.begin().await.unwrap();
        let found = tx.arweave_archives().get(archive.tenant, archive.id).await;
        found.unwrap().unwrap()
    }

    pub async fn events(&self, kind: EventKind) -> Vec<Event> {
        self.world.uow.events_of(kind).await
    }
}

pub async fn upload(
    world: &FakeWorld,
    ctx: &RequestContext,
    parent: &Node,
    name: &str,
    content: &'static [u8],
) -> Uploaded {
    let cmd = SimpleUpload {
        target: target_from(Some(parent.id), Some(name.into()), None).unwrap(),
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::from_static(content))])),
    };
    simple_upload(&world.services, ctx, cmd).await.unwrap()
}

/// Whether `haystack` contains `needle` anywhere.
pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}
