//! Whether a file may leave, and whether what came back may be stored: asked in the transaction
//! that records the transfer, just before each request, and in the one that stores a result
//! (AI3, AI10).
//!
//! The order is fixed, so concurrent changes are seen or wait, and locks are taken alike
//! everywhere:
//!
//! 1. the organization's consent, locked: a withdrawal waits for this transaction, or is seen;
//! 2. the file: there, not quarantined, below no confidential folder, holding the content; to be
//!    sent it must also be its current version, and not in the trash;
//! 3. the content's blob row and the keys, locked: a shred or a collection waits, or is seen.
//!
//! Whether the person who asked may still write the file is not asked here: the answer may come
//! over the network, and these locks must not wait for it. The job asks just before
//! ([`super::job`]).
//!
//! A folder made confidential right after step 2 is not locked out. Its files' insights are
//! hidden by every read, and `ai.sweep` drops them.

use rustdrive_domain::{
    AiConsent, AiProvider, Blob, BlobId, ConsentState, Insight, InsightOutcome, InsightRequest,
    JobId, KekVersion, NodeId, SubjectId, TenantId, Timestamp, VersionId,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{AI_KIND, MAX_ATTEMPTS};
use crate::error::AppError;
use crate::ports::job_queue::{Job, NewJob};
use crate::uow::Tx;
use crate::usecases::upload::below_confidential_folder;

/// A content somebody asked to have described, through one version of one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub tenant: TenantId,
    pub source: BlobId,
    pub request: InsightRequest,
}

impl Asked {
    /// The job that makes the insights. One per content is queued at a time.
    pub fn job(&self, id: JobId, now: Timestamp) -> NewJob {
        NewJob {
            id,
            tenant: self.tenant,
            kind: AI_KIND.to_owned(),
            payload: json!({
                "source": self.source.to_string(),
                "node": self.request.node.to_string(),
                "version": self.request.version.to_string(),
                "by": self.request.by.as_str(),
            }),
            run_at: now,
            max_attempts: MAX_ATTEMPTS,
            dedup_key: Some(dedup_key(self.source)),
        }
    }

    /// What `job` is about; `None` for a payload that does not say.
    pub(super) fn of(job: &Job) -> Option<Self> {
        let id = |field: &str| job.payload[field].as_str()?.parse::<Uuid>().ok();
        Some(Self {
            tenant: job.tenant,
            source: BlobId::from_uuid(id("source")?),
            request: InsightRequest {
                node: NodeId::from_uuid(id("node")?),
                version: VersionId::from_uuid(id("version")?),
                by: job.payload["by"].as_str().map(SubjectId::new)?,
            },
        })
    }

    /// The fields of an event about it.
    pub(super) fn ids(&self) -> [(&'static str, Value); 2] {
        [
            ("version", self.request.version.to_string().into()),
            ("blob", self.source.to_string().into()),
        ]
    }
}

/// The deduplication key of the `ai.process` job of `source`.
pub(super) fn dedup_key(source: BlobId) -> String {
    source.to_string()
}

/// Whether `record` waits for what `asked` asks.
pub(super) fn waits_for(record: &Insight, asked: &Asked) -> bool {
    matches!(&record.outcome, InsightOutcome::Waiting { request, .. } if *request == asked.request)
}

/// What is about to happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    /// The file's content leaves.
    Send,
    /// An outcome is recorded; a document's key is wrapped by this KEK.
    Store(Option<KekVersion>),
}

/// What stands until the transaction ends.
#[derive(Debug)]
pub(super) struct Standing {
    pub consent: AiConsent,
    pub source: Blob,
}

/// Checks and locks everything `purpose` needs of `asked`; `None` when any of it fails.
pub(super) async fn stands(
    tx: &mut dyn Tx,
    asked: &Asked,
    provider: &AiProvider,
    purpose: Purpose,
) -> Result<Option<Standing>, AppError> {
    let Some(consent) = consent_in_force(tx, asked.tenant, provider).await? else {
        return Ok(None);
    };
    if !file_allows(tx, asked, purpose).await? {
        return Ok(None);
    }
    let Some(source) = tx.blobs().get(asked.tenant, asked.source).await? else {
        return Ok(None);
    };
    let kek = match purpose {
        Purpose::Store(Some(kek)) => kek,
        _ => source.kek_version,
    };
    let locked = tx
        .insights()
        .lock_source(asked.tenant, asked.source, kek)
        .await?;
    Ok(locked.then_some(Standing { consent, source }))
}

/// The tenant's consent, locked, if it is in force for `provider`.
pub(super) async fn consent_in_force(
    tx: &mut dyn Tx,
    tenant: TenantId,
    provider: &AiProvider,
) -> Result<Option<AiConsent>, AppError> {
    let consent = tx.ai_consent().lock(tenant).await?;
    Ok(consent.filter(|c| c.state(provider) == ConsentState::InForce))
}

/// Whether the consent is in force, without locking it: for what stores and sends nothing. A
/// reader must not make a withdrawal wait, and a tenant that is being moved is read in
/// transactions that may not lock rows.
pub(super) async fn is_consented(
    tx: &mut dyn Tx,
    tenant: TenantId,
    provider: &AiProvider,
) -> Result<bool, AppError> {
    let consent = tx.ai_consent().find(tenant).await?;
    Ok(consent.is_some_and(|c| c.state(provider) == ConsentState::InForce))
}

/// Step 2. A quarantined file is missing from the lookup.
async fn file_allows(tx: &mut dyn Tx, asked: &Asked, purpose: Purpose) -> Result<bool, AppError> {
    let (tenant, request) = (asked.tenant, &asked.request);
    let Some(file) = tx.tree().get(tenant, request.node).await? else {
        return Ok(false);
    };
    let sendable = file.trash.is_none() && file.current_version == Some(request.version);
    if purpose == Purpose::Send && !sendable {
        return Ok(false);
    }
    let version = tx.version_history().get(tenant, request.version).await?;
    let holds = version.is_some_and(|v| v.node == file.id && v.blob == asked.source);
    Ok(holds && !below_confidential_folder(tx.tree(), tenant, file.id).await?)
}
