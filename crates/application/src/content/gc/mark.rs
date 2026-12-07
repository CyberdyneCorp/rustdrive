//! The claim step of `blob.gc` (streams.md S9 (1)). The marking itself is the database
//! trigger of migration 1000; this step picks the marked blobs whose grace period is over.
//!
//! In one transaction it locks a batch of candidates (skipping rows a dedup hit holds), asks
//! [`super::BlobHolds`] which of them something still needs, and moves the rest to
//! `collecting` without a locator, so no upload can dedup onto them any more. In dry-run mode
//! it reports them instead and rolls back.

use std::collections::BTreeMap;

use rustdrive_domain::{BlobId, TenantId, Timestamp};

use super::{GcDeps, GcReport};
use crate::error::AppError;
use crate::ports::blob_repo::GcBlob;

/// Claims one batch of candidates whose mark is older than the grace period at `now`.
pub async fn claim(deps: &GcDeps, now: Timestamp) -> Result<GcReport, AppError> {
    let mut tx = deps.uow.begin().await?;
    let batch = deps.settings.batch;
    let candidates = tx.blobs().gc_candidates(deps.cutoff(now), batch).await?;
    let mut report = GcReport {
        dry_run: deps.dry_run(),
        candidates: candidates.len() as u64,
        ..GcReport::default()
    };
    for (tenant, blobs) in by_tenant(candidates) {
        let ids: Vec<BlobId> = blobs.iter().map(|b| b.id).collect();
        let held = deps.holds.held(tx.as_mut(), tenant, &ids).await?;
        report.held += held.len() as u64;
        let free = blobs.into_iter().filter(|b| !held.contains(&b.id));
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
    Ok(report)
}

fn by_tenant(blobs: Vec<GcBlob>) -> BTreeMap<TenantId, Vec<GcBlob>> {
    let mut grouped: BTreeMap<TenantId, Vec<GcBlob>> = BTreeMap::new();
    for blob in blobs {
        grouped.entry(blob.tenant).or_default().push(blob);
    }
    grouped
}
