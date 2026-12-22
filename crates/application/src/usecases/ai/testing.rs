//! Making insights with fakes (feature `fakes`), for the tests here, of the interfaces and on
//! `PostgreSQL`: the feature on for a provider, a consent, the queued jobs run with a gateway,
//! and a pass of `ai.sweep`.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use rustdrive_domain::{
    AiProvider, AiProviderId, Description, LabelName, NodeId, NoticeHash, Transcript,
};

use super::{
    AiProcessJob, AiSweep, Breaker, GuardedGateway, InsightsAnswer, MAX_RUNNING, give_consent,
    read_insights, request_insights,
};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::fakes::{FakeModelGateway, FakeSingletonLock, FakeThumbnailRenderer};
use crate::jobs::{Backoff, Finished, JobRegistry, JobRunner, SingletonTask, WorkerSettings};
use crate::ports::model_gateway::{
    EmbedBatch, Embeddings, GatewayError, ModelAnswer, ModelContent, ModelGateway, ModelOperation,
    ModelPicture, OutputBudget, TokenUsage,
};
use crate::ports::{SingletonLock, ThumbnailRenderer};
use crate::usecases::{Services, Settings};

/// The notice of [`provider`].
pub const NOTICE: &str = "Run by the tests, on this machine. Keeps nothing.";

/// The provider [`turn_on`] configures.
///
/// # Panics
///
/// Never: the ID is valid.
pub fn provider() -> AiProvider {
    AiProvider {
        id: AiProviderId::parse("test-gateway").expect("a valid ID"),
        notice: NoticeHash::of(NOTICE),
    }
}

/// The operator's switch, for text and pictures.
pub fn turn_on(settings: &mut Settings) {
    settings.ai.enabled = true;
    settings.ai.provider = Some(provider());
    settings.ai.notice = NOTICE.into();
    settings.ai.pictures = true;
}

/// The organization's consent, given by the admin `ctx`.
///
/// # Panics
///
/// If it is refused: test code.
pub async fn consent(s: &Services, ctx: &RequestContext) {
    give_consent(s, ctx, &provider()).await.expect("a consent");
}

/// The job as the worker builds it, with `gateway` behind a new breaker and the fake decoder.
///
/// # Panics
///
/// Without a provider ([`turn_on`]).
pub fn ai_job(s: &Services, gateway: Arc<dyn ModelGateway>) -> AiProcessJob {
    let renderer: Arc<dyn ThumbnailRenderer> = Arc::new(FakeThumbnailRenderer::default());
    let settings = &s.settings.ai;
    let breaker = Arc::new(Breaker::default());
    AiProcessJob {
        uow: s.uow.clone(),
        authz: s.authz.clone(),
        store: s.blobs.clone(),
        keys: s.keys.clone(),
        clock: s.clock.clone(),
        ids: s.ids.clone(),
        gateway: GuardedGateway::new(gateway, breaker, s.clock.clone()),
        renderer: Some(renderer),
        provider: settings.provider.clone().expect("a provider"),
        max_text_bytes: usize::try_from(settings.max_text_bytes).expect("a small limit"),
    }
}

/// Runs every due `ai.process` job once; returns how each ended.
///
/// # Panics
///
/// On a failure of the queue: test code.
pub async fn run_ai_jobs(s: &Services, job: &AiProcessJob) -> Vec<Finished> {
    let mut registry = JobRegistry::new();
    registry
        .register(Arc::new(job.clone()), MAX_RUNNING)
        .expect("one handler");
    let runner = JobRunner::new(
        s.uow.clone(),
        s.clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "ai-test".into(),
            lease: Duration::from_secs(60),
            backoff: Backoff::default(),
        },
    );
    let mut finished = Vec::new();
    while let Some(job) = runner.claim().await.expect("claim") {
        finished.push(runner.run_claimed(&job).await.expect("run"));
    }
    finished
}

/// Makes the insights of `node`, asked for by `ctx`; the model's summary is `summary`, which a
/// leak test then looks for. The feature must be on and consented to.
///
/// # Panics
///
/// If they are not made: test code.
pub async fn make_insights(s: &Services, ctx: &RequestContext, node: NodeId, summary: &str) {
    let gateway = Arc::new(FakeModelGateway::default());
    let answer = serde_json::json!({"summary": summary, "labels": [], "language": "en"});
    gateway.script(Ok(answer.to_string()));
    request_insights(s, ctx, node).await.expect("a request");
    let finished = run_ai_jobs(s, &ai_job(s, gateway)).await;
    assert_eq!(finished, [Finished::Succeeded]);
    let read = read_insights(s, ctx, node).await.expect("insights");
    assert!(matches!(read, InsightsAnswer::Ready(view) if view.summary == summary));
}

/// `ai.sweep` as the worker builds it.
pub fn sweep(s: &Services) -> AiSweep {
    let settings = s.settings.ai.clone();
    AiSweep::new(s.uow.clone(), s.clock.clone(), s.ids.clone(), settings)
}

/// One pass of `sweep`, holding a lock of its own.
///
/// # Panics
///
/// If the lock is taken: test code.
pub async fn tick(sweep: &AiSweep) -> Result<(), AppError> {
    let lock = FakeSingletonLock::default();
    let guard = lock.try_acquire(AiSweep::NAME).await.expect("the lock");
    sweep.tick(guard.expect("a free lock").as_mut()).await
}

/// What happens while a [`SlowGateway`] works.
pub type Meanwhile = BoxFuture<'static, ()>;

/// The fake gateway, except that something happens after it received a request and before it
/// answers: the `after`-th request, counted from 0.
pub struct SlowGateway {
    pub inner: Arc<FakeModelGateway>,
    after: Mutex<Option<(usize, Meanwhile)>>,
}

impl fmt::Debug for SlowGateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlowGateway").finish_non_exhaustive()
    }
}

impl SlowGateway {
    pub fn new(after: usize, meanwhile: Meanwhile) -> Self {
        Self {
            inner: Arc::default(),
            after: Mutex::new(Some((after, meanwhile))),
        }
    }

    async fn wait(&self) {
        let received = self.inner.requests().len();
        let due = {
            let mut after = self.after.lock().unwrap_or_else(PoisonError::into_inner);
            after.take_if(|(n, _)| received > *n)
        };
        if let Some((_, meanwhile)) = due {
            meanwhile.await;
        }
    }
}

#[async_trait]
impl ModelGateway for SlowGateway {
    async fn describe(
        &self,
        content: &ModelContent,
        labels: &[LabelName],
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Description>, GatewayError> {
        let answer = self.inner.describe(content, labels, budget).await;
        self.wait().await;
        answer
    }

    async fn transcribe(
        &self,
        picture: &ModelPicture,
        budget: OutputBudget,
    ) -> Result<ModelAnswer<Transcript>, GatewayError> {
        let answer = self.inner.transcribe(picture, budget).await;
        self.wait().await;
        answer
    }

    async fn embed(&self, batch: &EmbedBatch) -> Result<ModelAnswer<Embeddings>, GatewayError> {
        self.inner.embed(batch).await
    }

    async fn probe(&self, operation: ModelOperation) -> Result<TokenUsage, GatewayError> {
        self.inner.probe(operation).await
    }
}
