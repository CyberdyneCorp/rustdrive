//! The operator's purge (TH12, deletion path P32): drops every thumbnail of a tenant in
//! batches, each in a transaction of its own with an audited, hidden `thumbnails.purged`, so an
//! interrupted purge loses nothing and the next run carries on. The content stays, held or not
//! (TH8: thumbnails are derived), and a later view makes the picture again.

use rustdrive_domain::{BlobId, EventKind, NewEvent, SubjectId, TenantId};

use crate::content::drop_thumbnails;
use crate::error::AppError;
use crate::uow::UnitOfWork;

/// Sources dropped per transaction.
pub const PURGE_BATCH: u16 = 500;

/// What a purge dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PurgeReport {
    /// Records deleted: pictures, refusals and failures.
    pub records: u64,
    /// Pictures made unreadable, their objects left to blob GC.
    pub pictures: u64,
    /// Transactions committed, each with its `thumbnails.purged`.
    pub batches: u64,
}

/// Drops every thumbnail of `tenant`, `batch` sources per transaction, as `actor`. A purge of a
/// tenant without thumbnails still records one `thumbnails.purged`, with nothing dropped.
pub async fn purge_thumbnails(
    uow: &dyn UnitOfWork,
    tenant: TenantId,
    actor: &SubjectId,
    batch: u16,
) -> Result<PurgeReport, AppError> {
    let mut report = PurgeReport::default();
    let mut after = None;
    loop {
        let (dropped, last) = purge_batch(uow, tenant, actor, (after, batch.max(1))).await?;
        let Some(last) = last else {
            break;
        };
        report.records += dropped.0;
        report.pictures += dropped.1;
        report.batches += 1;
        after = Some(last);
    }
    if report.batches == 0 {
        purge_batch_event(uow, tenant, actor).await?;
        report.batches = 1;
    }
    Ok(report)
}

/// Drops the next `limit` sources after `after`: `((records, pictures), last source)`, with no
/// last source once none is left.
async fn purge_batch(
    uow: &dyn UnitOfWork,
    tenant: TenantId,
    actor: &SubjectId,
    (after, limit): (Option<BlobId>, u16),
) -> Result<((u64, u64), Option<BlobId>), AppError> {
    let mut tx = uow.begin().await?;
    let sources = tx.thumbnails().sources(tenant, after, limit).await?;
    let Some(last) = sources.last().copied() else {
        return Ok(((0, 0), None));
    };
    let dropped = drop_thumbnails(tx.as_mut(), tenant, &sources).await?;
    let records = dropped.len() as u64;
    let pictures = dropped.iter().filter(|t| t.blob().is_some()).count() as u64;
    tx.events()
        .append(&purged(tenant, actor, records, pictures))
        .await?;
    tx.commit().await?;
    Ok(((records, pictures), Some(last)))
}

/// The audit entry of a purge that found nothing to drop.
async fn purge_batch_event(
    uow: &dyn UnitOfWork,
    tenant: TenantId,
    actor: &SubjectId,
) -> Result<(), AppError> {
    let mut tx = uow.begin().await?;
    tx.events().append(&purged(tenant, actor, 0, 0)).await?;
    tx.commit().await
}

fn purged(tenant: TenantId, actor: &SubjectId, records: u64, pictures: u64) -> NewEvent {
    NewEvent::new(tenant, EventKind::ThumbnailsPurged, Some(actor.clone()))
        .field("records", records)
        .field("pictures", pictures)
}
