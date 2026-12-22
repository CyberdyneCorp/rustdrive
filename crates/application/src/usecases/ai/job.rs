//! The `ai.process` job (AI3, AI6 to AI8, AI10, AI15): makes the insights of one content.
//!
//! 1. Nothing starts while the gateway is down or refuses the key: the file waits
//!    ([`GuardedGateway::ready`]).
//! 2. Loads the content under the checks of [`super::standing`], unless a record stands. A file
//!    that may not be sent any more is left alone.
//! 3. Reads it with no transaction open: a picture becomes a JPEG of the sandboxed decoder, text
//!    is checked and cut. The type is decided from the bytes.
//! 4. Sends it: a text once, a picture for its text and then for its description. **Before each
//!    request the person who asked must still have write access, and then one transaction checks
//!    everything else again and records `ai.content_sent`.** An answer that cannot be used is
//!    asked for once more, with more room.
//! 5. Encrypts the document, stores it, and commits it under the locks of AI10. If the content
//!    was shredded or collected, the consent withdrawn (even if given again since), or the file
//!    made confidential meanwhile, the answer is dropped and its object deleted (deletion path
//!    P35).
//!
//! An outage ends the job with a record that waits, so it holds no slot and dead-letters
//! nothing; `ai.sweep` queues it again. A file whose access cannot be decided waits the same way.
//! Once the person who asked has lost write access their waiting record is dropped (deletion path
//! P36), and the file must be asked for again. The last attempt of a job that keeps failing, or
//! that kills its worker, sends nothing and records the failure.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use rustdrive_domain::{
    Access, AiConsent, AiProvider, Blob, BlobId, EventKind, Insight, InsightOutcome, InsightReason,
    Label, LabelName, NewEvent, ThumbnailReason, TokenUsage,
};
use time::UtcOffset;

use super::document::Document;
use super::gateway::{GuardedGateway, operation_of, tokens_of, waiting_reason};
use super::standing::{Asked, Purpose, stands};
use super::{AI_KIND, PIPELINE_VERSION};
use crate::content::{
    ContentKeys, Dek, TextReading, drop_insights, put_small, read_range, read_text,
    reference_insight,
};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::jobs::{JobError, JobHandler};
use crate::ports::blob_store::{BlobError, ByteStream};
use crate::ports::job_queue::Job;
use crate::ports::model_gateway::{
    GatewayError, MAX_OFFERED_LABELS, ModelAnswer, ModelContent, ModelOperation, ModelPicture,
    OutputBudget,
};
use crate::ports::thumbnail_renderer::MODEL_PICTURE_SIZE;
use crate::ports::{AuthzPort, BlobStore, Clock, IdGen, Rendering, ThumbnailRenderer};
use crate::uow::{Tx, UnitOfWork};

/// How long a file waits for a gateway that did not say.
pub const WAIT_FOR_GATEWAY: Duration = Duration::from_mins(5);
/// Succeeded `ai.process` jobs older than this are deleted by later commits.
const KEEP_SUCCEEDED: Duration = Duration::from_hours(24);
/// How many a commit deletes at most.
const PRUNE_BATCH: u16 = 100;
/// The bytes that tell a picture from a text.
const SIGNATURE_BYTES: u64 = 12;

/// Runs `ai.process` jobs.
#[derive(Clone)]
pub struct AiProcessJob {
    pub uow: Arc<dyn UnitOfWork>,
    /// Asked before each request whether the person may still write the file. Without a decision
    /// cache in front, so its answer is as fresh as the graph.
    pub authz: Arc<dyn AuthzPort>,
    pub store: Arc<dyn BlobStore>,
    pub keys: ContentKeys,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    pub gateway: GuardedGateway,
    /// Makes the picture that is sent; `None` in a build without the decoder, where pictures
    /// are refused as unsupported.
    pub renderer: Option<Arc<dyn ThumbnailRenderer>>,
    /// Who runs `gateway`: what an organization must have consented to.
    pub provider: AiProvider,
    /// The most bytes of a text that are sent.
    pub max_text_bytes: usize,
}

impl fmt::Debug for AiProcessJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiProcessJob")
            .field("gateway", &self.gateway)
            .field("renderer", &self.renderer)
            .field("provider", &self.provider.id)
            .finish_non_exhaustive()
    }
}

/// A content that may be sent, as the job found it.
struct Work {
    asked: Asked,
    /// The consent it is sent under. Another one, even for the same provider, does not cover
    /// what comes back.
    consent: AiConsent,
    blob: Blob,
    dek: Dek,
    labels: Vec<Label>,
}

/// What the attempts at one content used so far.
#[derive(Default)]
struct Spent {
    models: Vec<String>,
    tokens: TokenUsage,
}

/// What a file turned out to hold.
struct Readable {
    content: ModelContent,
    truncated: bool,
}

/// Insights not stored yet.
struct Made {
    document: Document,
    truncated: bool,
}

/// Why a job stops before it has insights.
enum Stop {
    /// The file may not be sent, or its result not stored, any more: nothing is recorded.
    Gone,
    /// The person who asked may not write the file any more: their waiting record goes.
    Denied,
    /// Recorded as refused, failed or waiting; the duration is how long to wait.
    Without(InsightReason, Duration),
    /// The attempt failed: the job is retried.
    Failed(JobError),
}

impl From<AppError> for Stop {
    fn from(err: AppError) -> Self {
        Self::Failed(err.into())
    }
}

impl From<InsightReason> for Stop {
    fn from(reason: InsightReason) -> Self {
        Self::Without(reason, WAIT_FOR_GATEWAY)
    }
}

/// How a request that no second try helps ends the job.
impl From<GatewayError> for Stop {
    fn from(err: GatewayError) -> Self {
        match waiting_reason(&err) {
            Some(reason) => Self::Without(reason, err.retry_after().unwrap_or(WAIT_FOR_GATEWAY)),
            None => InsightReason::Error.into(),
        }
    }
}

impl AiProcessJob {
    /// Everything that is made without a record: `Ok` once insights are ready to be stored.
    async fn make(&self, work: &Work, spent: &mut Spent) -> Result<Made, Stop> {
        let readable = self.read(work).await?;
        let content = &readable.content;
        let text = match content {
            ModelContent::Text(_) => None,
            ModelContent::Picture(picture) => {
                let ask = |budget| self.gateway.transcribe(picture, budget).boxed();
                Some(
                    self.ask(work, spent, (ModelOperation::Transcribe, content), ask)
                        .await?,
                )
            }
        };
        let names: Vec<LabelName> = work.labels.iter().map(|l| l.name.clone()).collect();
        let ask = |budget| self.gateway.describe(content, &names, budget).boxed();
        let description = self
            .ask(work, spent, (operation_of(content), content), ask)
            .await?;
        Ok(Made {
            document: Document::new(&description, text, &work.labels),
            truncated: readable.truncated,
        })
    }

    /// Loads what `asked` names; `Stop::Gone` when it may not be sent or a record stands.
    async fn load(&self, asked: Asked) -> Result<Work, Stop> {
        let tenant = asked.tenant;
        let mut tx = self.begin(&asked).await?;
        let standing = stands(tx.as_mut(), &asked, &self.provider, Purpose::Send).await?;
        let standing = standing.ok_or(Stop::Gone)?;
        let record = tx.insights().find(tenant, asked.source).await?;
        let now = self.clock.now();
        if record.is_some_and(|r| !r.needs_attempt(PIPELINE_VERSION, now)) {
            return Err(Stop::Gone);
        }
        let blob = standing.source;
        let dek = match self.keys.dek_for_blob(tx.tenants(), &blob).await {
            Ok(dek) => dek,
            Err(err) if err.is(ErrorCode::ContentDestroyed) => return Err(Stop::Gone),
            Err(err) => return Err(err.into()),
        };
        let offered = u16::try_from(MAX_OFFERED_LABELS).unwrap_or(u16::MAX);
        let labels = tx.labels().most_used(tenant, offered).await?;
        Ok(Work {
            asked,
            consent: standing.consent,
            blob,
            dek,
            labels,
        })
    }

    /// A transaction that may change the tenant's rows: not while the tenant moves to another
    /// shard, where the job runs again.
    async fn begin(&self, asked: &Asked) -> Result<Box<dyn Tx>, AppError> {
        let mut tx = self.uow.begin().await?;
        if tx.gate_tenant(asked.tenant, false).await? {
            Ok(tx)
        } else {
            Err(AppError::unavailable("the organization is being moved"))
        }
    }

    /// What is sent of the content (AI6).
    async fn read(&self, work: &Work) -> Result<Readable, Stop> {
        let size = work.blob.size;
        let head = 0..size.min(SIGNATURE_BYTES);
        let mut head = read_range(&*self.store, &work.blob, &work.dek, head).await?;
        let mut signature = Vec::new();
        while let Some(chunk) = head.next().await {
            signature.extend_from_slice(&chunk?);
        }
        let content = read_range(&*self.store, &work.blob, &work.dek, 0..size).await?;
        if is_picture(&signature) {
            let content = content.map(|c| c.map_err(|e| BlobError::Transport(e.to_string())));
            let jpeg = self.draw(Box::pin(content), size).await?;
            return Ok(Readable {
                content: ModelContent::Picture(ModelPicture(jpeg)),
                truncated: false,
            });
        }
        match read_text(content, self.max_text_bytes).await? {
            TextReading::Text(excerpt) => Ok(Readable {
                content: ModelContent::Text(excerpt.text),
                truncated: excerpt.truncated,
            }),
            TextReading::Empty => Err(InsightReason::NoText.into()),
            TextReading::NotText => Err(InsightReason::Unsupported.into()),
        }
    }

    /// The picture re-encoded, without the original's metadata.
    async fn draw(&self, content: ByteStream, size: u64) -> Result<Bytes, Stop> {
        let renderer = self.renderer.as_ref().ok_or(InsightReason::Unsupported)?;
        match renderer.render(content, size, MODEL_PICTURE_SIZE).await? {
            Rendering::Ready(picture) => Ok(picture.jpeg),
            Rendering::Refused(reason) => Err(undrawn(reason)),
        }
    }

    /// Asks once, and once more with a larger budget after an answer that cannot be used. Before
    /// each request the person's access and everything else is checked, and it is recorded.
    async fn ask<'a, T>(
        &'a self,
        work: &Work,
        spent: &mut Spent,
        (operation, content): (ModelOperation, &ModelContent),
        send: impl Fn(OutputBudget) -> BoxFuture<'a, Result<ModelAnswer<T>, GatewayError>> + Send,
    ) -> Result<T, Stop> {
        for budget in [OutputBudget::Normal, OutputBudget::Larger] {
            self.still_writes(&work.asked).await?;
            self.record_transfer(work, operation, content).await?;
            let answer = send(budget).await;
            self.count(work, spent, tokens_of(&answer)).await;
            match answer {
                Ok(answer) => {
                    if !spent.models.contains(&answer.model) {
                        spent.models.push(answer.model);
                    }
                    return Ok(answer.value);
                }
                Err(GatewayError::BadAnswer { .. }) => {}
                Err(err) => return Err(err.into()),
            }
        }
        Err(InsightReason::BadAnswer.into())
    }

    /// Whether the person who asked still has write access: a file may have waited for months
    /// (AI3). Asked outside [`Self::record_transfer`]'s transaction, just before it, because the
    /// answer may come over the network and that transaction holds locks.
    ///
    /// How old an answer can be: the worker's port has no decision cache (one in front of the
    /// `ReBAC` graph would add up to `authz.cache_ttl_seconds`). What remains is a revocation that
    /// is committed but not yet delivered to the graph, and one that commits between this answer
    /// and the request.
    async fn still_writes(&self, asked: &Asked) -> Result<(), Stop> {
        let person = RequestContext::bare(asked.tenant, asked.request.by.clone());
        match self.authz.node_access(&person, asked.request.node).await {
            Ok(Some(access)) if access.allows(Access::Write) => Ok(()),
            Ok(_) => Err(Stop::Denied),
            // Undetermined: neither sent nor refused. It waits as for the gateway, and under that
            // reason, which nobody is shown; this line names the real one.
            Err(err) if err.is(ErrorCode::Unavailable) => {
                tracing::warn!(error = %err, "access could not be decided: the file waits");
                Err(InsightReason::GatewayDown.into())
            }
            Err(err) => Err(err.into()),
        }
    }

    /// The last check before a request, and its audit entry (AI3, AI16): committed before
    /// anything leaves, so a transfer is on record whatever happens next.
    async fn record_transfer(
        &self,
        work: &Work,
        operation: ModelOperation,
        content: &ModelContent,
    ) -> Result<(), Stop> {
        let asked = &work.asked;
        let mut tx = self.begin(asked).await?;
        let standing = stands(tx.as_mut(), asked, &self.provider, Purpose::Send).await?;
        if !standing.is_some_and(|s| same_consent(&s.consent, &work.consent)) {
            return Err(Stop::Gone);
        }
        let by = Some(asked.request.by.clone());
        let mut event = NewEvent::new(asked.tenant, EventKind::AiContentSent, by)
            .node_id(asked.request.node)
            .field("provider", self.provider.id.as_str())
            .field("operation", operation.as_str())
            .field("bytes", size_of(content));
        for (field, value) in asked.ids() {
            event = event.field(field, value);
        }
        tx.events().append(&event).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Adds what a request used to the organization's day. The answer is worth more than an
    /// exact count: a failure is logged only.
    async fn count(&self, work: &Work, spent: &mut Spent, tokens: TokenUsage) {
        spent.tokens.input += tokens.input;
        spent.tokens.output += tokens.output;
        if tokens == TokenUsage::default() {
            return;
        }
        if let Err(err) = self.add_tokens(&work.asked, tokens).await {
            tracing::warn!(error = %err, "tokens of a model request were not counted");
        }
    }

    async fn add_tokens(&self, asked: &Asked, tokens: TokenUsage) -> Result<(), AppError> {
        let day = self.clock.now().to_offset(UtcOffset::UTC).date();
        let mut tx = self.uow.begin().await?;
        // A move waits for running jobs before it copies the tenant.
        if !tx.gate_tenant(asked.tenant, true).await? {
            return Ok(());
        }
        tx.ai_usage().add_tokens(asked.tenant, day, tokens).await?;
        tx.commit().await
    }

    /// Stores and commits `made`; what cannot be committed is deleted again.
    async fn keep(&self, work: &Work, made: Made, spent: Spent) -> Result<(), JobError> {
        let bytes = made.document.to_bytes()?;
        let keys = {
            let mut tx = self.uow.begin().await?;
            let tenant = work.asked.tenant;
            self.keys.for_writing(tx.tenants(), tenant).await?
        };
        let id = BlobId::from_uuid(self.ids.next());
        let document = put_small(&*self.store, &keys, id, &bytes, self.clock.now()).await?;
        let outcome = InsightOutcome::Ready {
            document: document.id,
            truncated: made.truncated,
        };
        let record = self.record(&work.asked, outcome, spent);
        let committed = self.commit(work, &document, &record).await;
        if !matches!(committed, Ok(true)) {
            self.discard(&document.object_key).await;
        }
        committed.map(drop).map_err(JobError::from)
    }

    /// Commits the document under the locks of AI10. `false`, and nothing changes, when it may
    /// not be stored any more or insights are there already.
    async fn commit(
        &self,
        work: &Work,
        document: &Blob,
        record: &Insight,
    ) -> Result<bool, AppError> {
        let (asked, tenant) = (&work.asked, work.asked.tenant);
        let mut tx = self.begin(asked).await?;
        let purpose = Purpose::Store(Some(document.kek_version));
        let standing = stands(tx.as_mut(), asked, &self.provider, purpose).await?;
        if !standing.is_some_and(|s| same_consent(&s.consent, &work.consent)) {
            return Ok(false);
        }
        let key = &document.object_key;
        tx.blobs().lock_object_key(tenant, key).await?;
        self.store.head(key).await?;
        tx.blobs().insert_or_get(document).await?;
        reference_insight(tx.as_mut(), tenant, document.id).await?;
        self.finish(tx, record).await
    }

    /// Records an attempt without insights, under the same checks: a record of a content that
    /// ended would outlive it.
    async fn conclude(
        &self,
        asked: &Asked,
        (reason, wait): (InsightReason, Duration),
        spent: Spent,
    ) -> Result<(), JobError> {
        let mut tx = self.begin(asked).await?;
        let purpose = Purpose::Store(None);
        let standing = stands(tx.as_mut(), asked, &self.provider, purpose).await?;
        if standing.is_none() {
            return Ok(());
        }
        let now = self.clock.now();
        let request = asked.request.clone();
        let outcome = InsightOutcome::without_document(reason, now, wait, request);
        self.finish(tx, &self.record(asked, outcome, spent)).await?;
        Ok(())
    }

    /// Drops the record that waits for the person of `asked`, under the same locks as
    /// [`Self::conclude`] (P36). One that waits for somebody else stays, and so does anything
    /// another attempt made. A content that ended is left to `ai.sweep`.
    async fn forget(&self, asked: &Asked) -> Result<(), JobError> {
        tracing::info!(blob = %asked.source, "not sent: the person who asked lost write access");
        let mut tx = self.begin(asked).await?;
        let purpose = Purpose::Store(None);
        let standing = stands(tx.as_mut(), asked, &self.provider, purpose).await?;
        if standing.is_none() {
            return Ok(());
        }
        let record = tx.insights().find(asked.tenant, asked.source).await?;
        if record.is_some_and(|r| waits_for(&r, asked)) {
            drop_insights(tx.as_mut(), asked.tenant, &[asked.source]).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    /// Writes `record`, prunes old jobs and commits. `false`, and nothing changes, when insights
    /// are there already.
    async fn finish(&self, mut tx: Box<dyn Tx>, record: &Insight) -> Result<bool, AppError> {
        if !tx.insights().record(record).await? {
            return Ok(false);
        }
        let before = self.clock.now() - KEEP_SUCCEEDED;
        tx.jobs()
            .prune_succeeded(record.tenant, AI_KIND, before, PRUNE_BATCH)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    fn record(&self, asked: &Asked, outcome: InsightOutcome, spent: Spent) -> Insight {
        Insight {
            tenant: asked.tenant,
            source: asked.source,
            outcome,
            pipeline_version: PIPELINE_VERSION,
            provider: self.provider.id.clone(),
            models: spent.models,
            tokens: spent.tokens,
            created_at: self.clock.now(),
        }
    }

    /// Removes a document that was never committed (P35). A failure leaves an orphan for blob
    /// reconciliation, encrypted with a key nobody has.
    async fn discard(&self, object_key: &str) {
        if let Err(err) = self.store.delete(object_key).await {
            tracing::warn!(error = %err, "an uncommitted document stays until reconciliation");
        }
    }

    /// Runs `asked` and records what is not insights.
    async fn process(&self, asked: Asked) -> Result<(), JobError> {
        let mut spent = Spent::default();
        let made = match self.gateway.ready().await {
            Ok(()) => self.load_and_make(asked.clone(), &mut spent).await,
            Err(reason) => Err(reason.into()),
        };
        match made {
            Ok((work, made)) => self.keep(&work, made, spent).await,
            Err(Stop::Gone) => Ok(()),
            Err(Stop::Denied) => self.forget(&asked).await,
            Err(Stop::Without(reason, wait)) => {
                tracing::info!(blob = %asked.source, reason = reason.as_str(), "no insights made");
                self.conclude(&asked, (reason, wait), spent).await
            }
            Err(Stop::Failed(err)) => Err(err),
        }
    }

    async fn load_and_make(&self, asked: Asked, spent: &mut Spent) -> Result<(Work, Made), Stop> {
        let work = self.load(asked).await?;
        let made = self.make(&work, spent).await?;
        Ok((work, made))
    }
}

/// Whether `record` waits for what `asked` asks.
fn waits_for(record: &Insight, asked: &Asked) -> bool {
    matches!(&record.outcome, InsightOutcome::Waiting { request, .. } if *request == asked.request)
}

/// Whether `now` is the consent `then`: one withdrawn and given again is another.
fn same_consent(now: &AiConsent, then: &AiConsent) -> bool {
    (&now.provider, &now.given_by, now.given_at) == (&then.provider, &then.given_by, then.given_at)
}

/// JPEG, PNG, GIF or WebP, by signature. The decoder judges the rest.
fn is_picture(head: &[u8]) -> bool {
    let webp = head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP";
    head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"GIF8")
        || webp
}

/// The bytes of the file that a request carries.
fn size_of(content: &ModelContent) -> u64 {
    match content {
        ModelContent::Text(text) => text.len() as u64,
        ModelContent::Picture(ModelPicture(jpeg)) => jpeg.len() as u64,
    }
}

/// A refusal is recorded when it is the file's fault; a timeout fails the attempt.
fn undrawn(reason: ThumbnailReason) -> Stop {
    match InsightReason::parse(reason.as_str()) {
        Some(known) if reason.is_the_files_fault() => known.into(),
        _ => Stop::Failed(JobError::retry(format!(
            "{reason}: the picture was not drawn"
        ))),
    }
}

/// Whether this is the last of several attempts, which only records.
fn is_last_attempt(job: &Job) -> bool {
    job.attempts > 1 && job.attempts >= job.max_attempts
}

/// Why the attempts before the last one failed.
fn last_reason(job: &Job) -> InsightReason {
    let timeout = ThumbnailReason::Timeout.as_str();
    let last = job.last_error.as_deref().unwrap_or_default();
    match last.split_once(':') {
        Some((reason, _)) if reason == timeout => InsightReason::Timeout,
        _ => InsightReason::Error,
    }
}

#[async_trait]
impl JobHandler for AiProcessJob {
    fn kind(&self) -> &str {
        AI_KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let asked = Asked::of(job)
            .ok_or_else(|| JobError::permanent("the payload names no content and file"))?;
        if is_last_attempt(job) {
            let outcome = (last_reason(job), WAIT_FOR_GATEWAY);
            return self.conclude(&asked, outcome, Spent::default()).await;
        }
        self.process(asked).await
    }
}
