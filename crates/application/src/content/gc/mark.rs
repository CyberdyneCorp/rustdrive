//! The claim step of `blob.gc` (streams.md S9 (1)). The marking itself is the database
//! trigger of migration 1000; this step picks the marked blobs whose grace period is over.
//!
//! In one transaction it locks a page of candidates (skipping rows a dedup hit holds), asks
//! [`super::BlobHolds`] which of them something still needs, and moves the rest to
//! `collecting` without a locator, so no upload can dedup onto them any more. In dry-run mode
//! it reports them instead and rolls back. Held candidates stay marked, so a run pages past
//! them with a [`GcCursor`] instead of seeing them again; they count in
//! `rustdrive_gc_held_total` once the transaction has ended.

use std::collections::BTreeMap;

use rustdrive_domain::{BlobId, TenantId, Timestamp};

use super::report::record_held;
use super::{GcDeps, GcReport};
use crate::error::AppError;
use crate::ports::blob_repo::{GcBlob, GcCursor};

/// Claims the first page of candidates whose mark is older than the grace period at `now`.
pub async fn claim(deps: &GcDeps, now: Timestamp) -> Result<GcReport, AppError> {
    Ok(claim_page(deps, now, None).await?.0)
}

/// Claims the page of candidates after `after`. Returns the report and, when the page was
/// full, where the next page starts.
pub async fn claim_page(
    deps: &GcDeps,
    now: Timestamp,
    after: Option<GcCursor>,
) -> Result<(GcReport, Option<GcCursor>), AppError> {
    let mut tx = deps.uow.begin().await?;
    let batch = deps.settings.batch.get();
    let candidates = tx
        .blobs()
        .gc_candidates(deps.cutoff(now), after, batch)
        .await?;
    let next = next_page(&candidates, batch);
    let mut report = GcReport {
        dry_run: deps.dry_run(),
        candidates: candidates.len() as u64,
        ..GcReport::default()
    };
    let mut sources = Vec::new();
    for (tenant, blobs) in by_tenant(candidates) {
        let ids: Vec<BlobId> = blobs.iter().map(|b| b.id).collect();
        let held = deps.holds.held(tx.as_mut(), tenant, &ids).await?;
        report.held += held.len() as u64;
        let free = blobs.into_iter().filter(|b| !held.contains_key(&b.id));
        sources.extend(held.values().copied());
        if report.dry_run {
            report.would_collect.extend(free);
            continue;
        }
        let ids: Vec<BlobId> = free.map(|b| b.id).collect();
        let claimed = tx.blobs().claim_for_collection(tenant, &ids).await?;
        report.claimed += claimed.len() as u64;
    }
    if report.dry_run {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
    }
    record_held(sources);
    Ok((report, next))
}

/// The cursor after the last of a full page; `None` for a short one (the walk is over).
fn next_page(candidates: &[GcBlob], batch: u16) -> Option<GcCursor> {
    if candidates.len() < usize::from(batch) {
        return None;
    }
    let last = candidates.last()?;
    Some(GcCursor {
        marked_at: last.marked_at?,
        id: last.id,
    })
}

fn by_tenant(blobs: Vec<GcBlob>) -> BTreeMap<TenantId, Vec<GcBlob>> {
    let mut grouped: BTreeMap<TenantId, Vec<GcBlob>> = BTreeMap::new();
    for blob in blobs {
        grouped.entry(blob.tenant).or_default().push(blob);
    }
    grouped
}
