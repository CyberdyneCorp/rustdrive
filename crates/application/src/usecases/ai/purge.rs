//! Dropping an organization's insights (deletion path P34): in batches, each in a transaction
//! of its own with an audited, hidden `ai.purged`, so an interrupted purge loses nothing and the
//! next run carries on. The files stay, held or not: insights are derived copies.

use rustdrive_domain::{EventKind, Insight, NewEvent, SubjectId, TenantId};

use crate::content::drop_insights;
use crate::error::AppError;
use crate::uow::{Tx, UnitOfWork};

/// Contents dropped per transaction.
pub const PURGE_BATCH: u16 = 500;

/// Why insights were purged: the `cause` of `ai.purged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeCause {
    /// A person deleted one file's.
    Request,
    /// An operator's command.
    Operator,
    /// The organization withdrew its consent.
    Withdrawn,
    /// Its consent lapsed and nobody renewed it.
    Lapsed,
    /// No file that may be described holds the content any more.
    NoEligibleFile,
}

impl PurgeCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Operator => "operator",
            Self::Withdrawn => "withdrawn",
            Self::Lapsed => "lapsed",
            Self::NoEligibleFile => "no_eligible_file",
        }
    }
}

/// What a purge dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PurgeReport {
    /// Records deleted: insights, refusals, failures and files that waited.
    pub records: u64,
    /// Documents made unreadable, their objects left to blob GC.
    pub documents: u64,
}

impl PurgeReport {
    pub(super) fn of(dropped: &[Insight]) -> Self {
        Self {
            records: dropped.len() as u64,
            documents: dropped.iter().filter_map(Insight::document).count() as u64,
        }
    }

    fn add(&mut self, other: Self) {
        self.records += other.records;
        self.documents += other.documents;
    }
}

/// Drops every insight record of `tenant`, `batch` contents per transaction, as `actor`. A
/// purge that finds none still records one `ai.purged`.
pub async fn purge_insights(
    uow: &dyn UnitOfWork,
    tenant: TenantId,
    actor: &SubjectId,
    cause: PurgeCause,
    batch: u16,
) -> Result<PurgeReport, AppError> {
    let mut report = PurgeReport::default();
    loop {
        let mut tx = uow.begin().await?;
        let dropped = drop_batch(tx.as_mut(), tenant, batch).await?;
        if dropped.records == 0 && report.records > 0 {
            return Ok(report);
        }
        let event = purged(tenant, Some(actor), cause, dropped);
        tx.events().append(&event).await?;
        tx.commit().await?;
        report.add(dropped);
        if dropped.records == 0 {
            return Ok(report);
        }
    }
}

/// Drops the next `batch` contents of `tenant`; nothing dropped means none is left.
pub(super) async fn drop_batch(
    tx: &mut dyn Tx,
    tenant: TenantId,
    batch: u16,
) -> Result<PurgeReport, AppError> {
    let sources = tx.insights().sources(tenant, None, batch.max(1)).await?;
    let dropped = drop_insights(tx, tenant, &sources).await?;
    Ok(PurgeReport::of(&dropped))
}

pub(super) fn purged(
    tenant: TenantId,
    actor: Option<&SubjectId>,
    cause: PurgeCause,
    dropped: PurgeReport,
) -> NewEvent {
    NewEvent::new(tenant, EventKind::AiPurged, actor.cloned())
        .field("cause", cause.as_str())
        .field("records", dropped.records)
        .field("documents", dropped.documents)
}
