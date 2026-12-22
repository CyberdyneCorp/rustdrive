//! Asking for a file's insights, reading them and deleting them (AI3, AI11, AI15).
//!
//! Each starts with [`gate`]: `ai_off` unless the operator has the feature on and the
//! organization's consent is in force. Reading goes through the download's `locate`, like a
//! thumbnail; asking and deleting need write access. A quarantined file is missing from every
//! lookup, so it cannot be asked for.
//!
//! Asking sends nothing itself: it queues one `ai.process` job per content, which checks
//! everything again before each request, this person's write access included ([`super::job`]). A file asked for counts once
//! toward the organization's day, also when it then waits for the gateway.

use std::fmt;
use std::time::Duration;

use rustdrive_domain::insight::node_readable_as;
use rustdrive_domain::{
    Access, AiProvider, Blob, BlobId, DomainError, Insight, InsightOutcome, InsightReason,
    InsightRequest, InsightSource, JobId, Label, Node, NodeId, Rate, Scope, TenantId, Timestamp,
    VersionId,
};
use time::UtcOffset;

use super::document::{Document, MAX_DOCUMENT_BYTES};
use super::purge::{PurgeCause, PurgeReport, purged};
use super::standing::{Asked, consent_in_force, dedup_key, is_consented};
use super::{AI_KIND, PIPELINE_VERSION};
use crate::content::{Dek, content_destroyed, drop_insights, read_whole};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::rate_limiter::RateKey;
use crate::uow::Tx;
use crate::usecases::download::{self, FileContent};
use crate::usecases::upload::below_confidential_folder;
use crate::usecases::{Services, Settings, access};

/// Files one person may ask for per minute (AI15).
pub const PERSON_RATE: u32 = 20;

/// What is known about a readable file.
#[derive(Debug)]
pub enum InsightsAnswer {
    Ready(Box<InsightsView>),
    /// A job is queued or runs: ask again (202 with `Retry-After`).
    Pending,
    /// The file waits for the gateway and is tried again without anybody asking (202 with
    /// `Retry-After`).
    Waiting,
    /// There are none, for `reason`. They may be asked for again at `retry_at`; without one, not
    /// before a newer pipeline.
    NotMade {
        reason: InsightReason,
        retry_at: Option<Timestamp>,
    },
}

/// A file's insights. Untrusted text a model wrote: to be shown as plain text, marked as such.
#[derive(Clone, PartialEq, Eq)]
pub struct InsightsView {
    pub node: NodeId,
    /// The version they are about: the file's current one.
    pub version: VersionId,
    pub summary: String,
    pub language: String,
    /// The text found in a picture.
    pub text: Option<String>,
    /// Suggested labels that are still in the catalog; none is attached until a person does.
    pub labels: Vec<Label>,
    /// Only the beginning of the file was read.
    pub truncated: bool,
    pub models: Vec<String>,
    pub provider: String,
    pub made_at: Timestamp,
    /// Made by an earlier version of the pipeline.
    pub outdated: bool,
}

/// Sizes only: the rest reveals the file.
impl fmt::Debug for InsightsView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InsightsView")
            .field("node", &self.node)
            .field("version", &self.version)
            .field("summary_bytes", &self.summary.len())
            .field("text_bytes", &self.text.as_ref().map(String::len))
            .field("truncated", &self.truncated)
            .field("outdated", &self.outdated)
            .finish_non_exhaustive()
    }
}

/// Whether insights can be made of `node` by its declared type, name and size. Whether they may
/// be is another question: consent, access, and no confidential folder above.
pub fn supports(settings: &Settings, node: &Node) -> bool {
    match node_readable_as(node, settings.thumbnails.max_source_bytes) {
        Some(InsightSource::Text) => true,
        Some(InsightSource::Picture) => settings.ai.pictures,
        None => false,
    }
}

/// Asks for the insights of `node`'s current version. Needs write access: it sends the file out
/// and spends the organization's allowance.
///
/// Fails with `ai_off`; `not_found` (audited) without access, `forbidden` (audited) without
/// write access; `content_destroyed` after a shred; `conflict` for a file in the trash;
/// `ai_not_allowed` below a confidential folder or for an unsupported type; `rate_limited` past
/// [`PERSON_RATE`]; `ai_limit` past the organization's day.
pub async fn request_insights(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
) -> Result<InsightsAnswer, AppError> {
    ctx.require_scope(Scope::Write)?;
    let provider = gate(s, ctx.tenant).await?;
    let operation = Some("insights.request");
    access::authorize_node_for(s, ctx, node, Access::Write, operation).await?;
    let content = download::load(s, ctx.tenant, node, None).await?;
    let mut tx = s.uow.begin().await?;
    check_consent(tx.as_mut(), ctx.tenant, provider).await?;
    ensure_sendable(tx.as_mut(), &s.settings, &content.node).await?;
    let known = known(s, tx.as_mut(), &content).await?;
    drop(tx);
    if let Some(answer) = known.answer_to_a_request(s, &content).await? {
        return Ok(answer);
    }
    let person = RateKey::new(
        "insights.request",
        format!("{}:{}", ctx.tenant, ctx.subject.as_str()),
    );
    let rate = Rate::per_minute(PERSON_RATE);
    s.rate_limiter.require(&person, rate).await?;
    queue(s, ctx, provider, &content).await
}

/// The insights of `node`'s current version, for a caller who may read it.
///
/// Fails with `ai_off`; like a download's `locate` (`not_found`, audited, without access;
/// `content_destroyed` after a shred); and with `no_insights` when nobody asked for them, or the
/// file is below a confidential folder now.
pub async fn read_insights(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
) -> Result<InsightsAnswer, AppError> {
    ctx.require_scope(Scope::Read)?;
    let provider = gate(s, ctx.tenant).await?;
    let content = download::locate(s, ctx, node, None).await?;
    let mut tx = s.uow.begin().await?;
    check_consent(tx.as_mut(), ctx.tenant, provider).await?;
    if below_confidential_folder(tx.tree(), ctx.tenant, node).await? {
        return Err(AppError::no_insights());
    }
    let known = known(s, tx.as_mut(), &content).await?;
    drop(tx);
    known.answer(s, &content).await
}

/// Deletes what is known about the content of `node`'s current version, also through other
/// files that hold it; needs write access. A file that waits for the gateway is forgotten.
///
/// Fails like [`request_insights`], except that a confidential or trashed file's may be deleted;
/// with `conflict`, deleting nothing, while a job for the content is queued or runs, because it
/// would store them again; and with `no_insights` when there is nothing.
///
/// The job is looked for under a lock that excludes whoever queues one, or stores its result, so
/// it cannot appear between the look and the deletion. A job counts as running until after its
/// result is committed: once none is found, the result is there to delete.
pub async fn delete_insights(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
) -> Result<PurgeReport, AppError> {
    ctx.require_scope(Scope::Write)?;
    let provider = gate(s, ctx.tenant).await?;
    let operation = Some("insights.delete");
    access::authorize_node_for(s, ctx, node, Access::Write, operation).await?;
    let content = download::load(s, ctx.tenant, node, None).await?;
    let source = content.blob().id;
    let mut tx = s.uow.begin().await?;
    lock_consent(tx.as_mut(), ctx.tenant, provider).await?;
    let insights = tx.insights();
    insights
        .lock_source_for_deletion(ctx.tenant, source)
        .await?;
    if is_being_made(tx.as_mut(), ctx.tenant, source).await? {
        return Err(AppError::conflict(
            "the insights are being made; delete them once they are ready",
        ));
    }
    let dropped = drop_insights(tx.as_mut(), ctx.tenant, &[source]).await?;
    if dropped.is_empty() {
        return Err(AppError::no_insights());
    }
    let report = PurgeReport::of(&dropped);
    let event = purged(ctx.tenant, Some(&ctx.subject), PurgeCause::Request, report)
        .node(&content.node)
        .field("version", content.version.id.to_string());
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(report)
}

/// The provider files may go to, once the operator and the organization both agreed (AI2).
async fn gate(s: &Services, tenant: TenantId) -> Result<&AiProvider, AppError> {
    let provider = s.settings.ai.active_provider();
    let provider = provider.ok_or_else(AppError::ai_off)?;
    let mut tx = s.uow.begin().await?;
    check_consent(tx.as_mut(), tenant, provider).await?;
    Ok(provider)
}

/// `ai_off` unless the consent is in force now; enough for a read.
async fn check_consent(
    tx: &mut dyn Tx,
    tenant: TenantId,
    provider: &AiProvider,
) -> Result<(), AppError> {
    if is_consented(tx, tenant, provider).await? {
        Ok(())
    } else {
        Err(AppError::ai_off())
    }
}

/// [`check_consent`], and a withdrawal waits for this transaction, which changes something.
async fn lock_consent(
    tx: &mut dyn Tx,
    tenant: TenantId,
    provider: &AiProvider,
) -> Result<(), AppError> {
    let consent = consent_in_force(tx, tenant, provider).await?;
    consent.map(drop).ok_or_else(AppError::ai_off)
}

async fn ensure_sendable(
    tx: &mut dyn Tx,
    settings: &Settings,
    file: &Node,
) -> Result<(), AppError> {
    if file.trash.is_some() {
        return Err(DomainError::TrashState.into());
    }
    let confidential = below_confidential_folder(tx.tree(), file.tenant, file.id).await?;
    if confidential || !supports(settings, file) {
        return Err(AppError::ai_not_allowed());
    }
    Ok(())
}

/// What one transaction found out about a content.
enum Known {
    /// Nobody asked, or nothing is left of it.
    Nothing,
    /// A job is queued or runs.
    Making,
    /// An attempt without insights, or a wait for the gateway.
    Record(Insight),
    Ready(Box<Stored>),
}

/// Insights that can be read.
struct Stored {
    record: Insight,
    truncated: bool,
    document: Blob,
    dek: Dek,
}

async fn known(s: &Services, tx: &mut dyn Tx, content: &FileContent) -> Result<Known, AppError> {
    let (tenant, source) = (content.node.tenant, content.blob().id);
    let record = tx.insights().find(tenant, source).await?;
    if let Some(record) = &record
        && let InsightOutcome::Ready {
            document,
            truncated,
        } = record.outcome
    {
        let document = tx.blobs().get(tenant, document).await?;
        let document =
            document.ok_or_else(|| AppError::internal("the document of insights is missing"))?;
        let dek = s.keys.dek_for_blob(tx.tenants(), &document).await?;
        return Ok(Known::Ready(Box::new(Stored {
            record: record.clone(),
            truncated,
            document,
            dek,
        })));
    }
    if is_being_made(tx, tenant, source).await? {
        return Ok(Known::Making);
    }
    Ok(record.map_or(Known::Nothing, Known::Record))
}

/// Whether a job for `source` is queued or runs.
async fn is_being_made(
    tx: &mut dyn Tx,
    tenant: TenantId,
    source: BlobId,
) -> Result<bool, AppError> {
    let key = dedup_key(source);
    tx.jobs().is_pending(tenant, AI_KIND, &key).await
}

impl Known {
    /// The answer to a reader.
    async fn answer(self, s: &Services, content: &FileContent) -> Result<InsightsAnswer, AppError> {
        match self {
            Self::Nothing => Err(AppError::no_insights()),
            Self::Making => Ok(InsightsAnswer::Pending),
            Self::Record(record) => match record.outcome {
                InsightOutcome::Refused { reason } => Ok(InsightsAnswer::NotMade {
                    reason,
                    retry_at: None,
                }),
                InsightOutcome::Failed { reason, retry_at } => Ok(InsightsAnswer::NotMade {
                    reason,
                    retry_at: Some(retry_at),
                }),
                _ => Ok(InsightsAnswer::Waiting),
            },
            Self::Ready(stored) => {
                let view = view(s, content, *stored).await?;
                Ok(InsightsAnswer::Ready(Box::new(view)))
            }
        }
    }

    /// The answer to somebody asking; `None` when a job must be queued.
    async fn answer_to_a_request(
        self,
        s: &Services,
        content: &FileContent,
    ) -> Result<Option<InsightsAnswer>, AppError> {
        let now = s.clock.now();
        match &self {
            Self::Nothing => Ok(None),
            Self::Record(record) if record.needs_attempt(PIPELINE_VERSION, now) => Ok(None),
            _ => self.answer(s, content).await.map(Some),
        }
    }
}

/// Decrypts the document and looks up the suggested labels.
async fn view(
    s: &Services,
    content: &FileContent,
    stored: Stored,
) -> Result<InsightsView, AppError> {
    let Stored {
        record,
        truncated,
        document,
        dek,
    } = stored;
    let bytes = read_whole(&*s.blobs, &document, &dek, MAX_DOCUMENT_BYTES).await?;
    let document = Document::parse(&bytes)?;
    let mut tx = s.uow.begin().await?;
    let mut labels = Vec::new();
    for id in &document.labels {
        labels.extend(tx.labels().get(record.tenant, *id).await?);
    }
    Ok(InsightsView {
        node: content.node.id,
        version: content.version.id,
        summary: document.summary,
        language: document.language,
        text: document.text,
        labels,
        truncated,
        models: record.models,
        provider: record.provider.as_str().to_owned(),
        made_at: record.created_at,
        outdated: record.pipeline_version < PIPELINE_VERSION,
    })
}

/// Queues the job of `content`, counted toward the organization's day unless the file was
/// counted already: somebody else's request is queued, or it waits for the gateway.
async fn queue(
    s: &Services,
    ctx: &RequestContext,
    provider: &AiProvider,
    content: &FileContent,
) -> Result<InsightsAnswer, AppError> {
    let now = s.clock.now();
    let asked = Asked {
        tenant: ctx.tenant,
        source: content.blob().id,
        request: InsightRequest {
            node: content.node.id,
            version: content.version.id,
            by: ctx.subject.clone(),
        },
    };
    let id = JobId::from_uuid(s.ids.next());
    let mut tx = s.uow.begin().await?;
    lock_consent(tx.as_mut(), ctx.tenant, provider).await?;
    // Also keeps a deletion of these insights out until the job is there to be seen.
    let kek = content.blob().kek_version;
    let insights = tx.insights();
    if !insights.lock_source(ctx.tenant, asked.source, kek).await? {
        return Err(content_destroyed());
    }
    if tx.jobs().enqueue(&asked.job(id, now)).await? != id {
        return Ok(InsightsAnswer::Pending);
    }
    let record = tx.insights().find(ctx.tenant, asked.source).await?;
    if record
        .as_ref()
        .is_some_and(|r| !r.needs_attempt(PIPELINE_VERSION, now))
    {
        // A job finished since the first look: ask again for what it made.
        return Ok(InsightsAnswer::Pending);
    }
    let waited = record.is_some_and(|r| matches!(r.outcome, InsightOutcome::Waiting { .. }));
    let (day, left) = utc_day(now);
    let limit = s.settings.ai.daily_files_per_tenant;
    if !waited && !tx.ai_usage().take_file(ctx.tenant, day, limit).await? {
        return Err(AppError::ai_limit(left));
    }
    tx.commit().await?;
    Ok(InsightsAnswer::Pending)
}

/// The UTC day of `now`, and how long it still lasts.
fn utc_day(now: Timestamp) -> (time::Date, Duration) {
    let now = now.to_offset(UtcOffset::UTC);
    let midnight = (now.date() + time::Duration::days(1))
        .midnight()
        .assume_utc();
    (now.date(), (midnight - now).unsigned_abs())
}
