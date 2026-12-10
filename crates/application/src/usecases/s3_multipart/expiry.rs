//! The `s3.multipart_expiry` singleton (decision C9 of D-4a.6).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;

use super::{delete_staged, forget_in};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::multipart_repo::OrphanedPart;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{BlobStore, Clock, MultipartUpload};
use crate::uow::UnitOfWork;

/// Uploads, or orphaned parts, handled per batch.
const BATCH: u32 = 100;
/// [`BATCH`] as a length.
fn full_batch() -> usize {
    usize::try_from(BATCH).unwrap_or(usize::MAX)
}

/// Pause between two passes.
const INTERVAL: Duration = Duration::from_mins(15);

/// Aborts uploads past their expiry (`s3.multipart_expiry_hours` after creation) in every
/// tenant, deleting their staged parts, and sweeps orphaned parts: every deleted part is
/// recorded, so a staged object nobody deleted (an upload dropped with a bucket root deleted
/// for good, a part recorded during an abort) is deleted here.
#[derive(Debug)]
pub struct MultipartExpiry {
    uow: Arc<dyn UnitOfWork>,
    blobs: Arc<dyn BlobStore>,
    clock: Arc<dyn Clock>,
}

impl MultipartExpiry {
    pub const NAME: &'static str = "s3.multipart_expiry";

    pub fn new(uow: Arc<dyn UnitOfWork>, blobs: Arc<dyn BlobStore>, clock: Arc<dyn Clock>) -> Self {
        Self { uow, blobs, clock }
    }

    /// Deletes one upload and its staged parts, unless the shard no longer holds its tenant
    /// `active` (phase 8, T5); a staged object left behind is the orphan sweep's.
    async fn expire(&self, upload: &MultipartUpload) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(upload.tenant, false).await? {
            return Ok(());
        }
        forget_in(tx, &*self.blobs, upload).await?;
        Ok(())
    }

    /// Expires `batch`, going on past failures; fails with the first one and the count.
    async fn expire_all(&self, batch: &[MultipartUpload]) -> Result<(), AppError> {
        let mut first = None;
        let mut failed = 0usize;
        for upload in batch {
            if let Err(err) = self.expire(upload).await {
                failed += 1;
                first.get_or_insert((upload.tenant, upload.id, err));
            }
        }
        match first {
            None => Ok(()),
            Some((tenant, id, err)) => Err(AppError::new(
                err.code(),
                format!(
                    "{failed} expired S3 multipart uploads not removed, first upload {id} of \
                     tenant {tenant}"
                ),
            )
            .with_source(err)),
        }
    }

    /// Expires uploads a batch at a time while the lock is held; stops at a failed batch.
    async fn expire_batches(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        loop {
            let now = self.clock.now();
            let batch = {
                let mut tx = self.uow.begin().await?;
                tx.s3_multipart().expired(now, BATCH).await?
            };
            self.expire_all(&batch).await?;
            if batch.len() < full_batch() || !guard.still_held().await {
                return Ok(());
            }
        }
    }

    /// Sweeps orphans a batch at a time while the lock is held; stops at a failed batch.
    async fn sweep_batches(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.sweep_orphans().await? == full_batch() && guard.still_held().await {}
        Ok(())
    }

    /// Deletes a batch of orphaned parts' objects and forgets them, tenant by tenant; returns
    /// how many there were. A failed deletion keeps its record for the next pass.
    async fn sweep_orphans(&self) -> Result<usize, AppError> {
        let mut tx = self.uow.begin().await?;
        let orphans = tx.s3_multipart().orphans(BATCH).await?;
        drop(tx);
        let mut by_tenant: BTreeMap<TenantId, Vec<OrphanedPart>> = BTreeMap::new();
        for orphan in &orphans {
            by_tenant
                .entry(orphan.tenant)
                .or_default()
                .push(orphan.clone());
        }
        let mut failure = None;
        for (tenant, parts) in &by_tenant {
            if let Err(err) = self.sweep_tenant(*tenant, parts).await {
                failure.get_or_insert(err);
            }
        }
        match failure {
            None => Ok(orphans.len()),
            Some(err) => Err(err),
        }
    }

    /// Deletes `tenant`'s orphaned `parts` and forgets those deleted, in a transaction that
    /// passed the tenant gate (phase 8, T5): a tenant the shard no longer holds `active` keeps
    /// its objects and records.
    async fn sweep_tenant(&self, tenant: TenantId, parts: &[OrphanedPart]) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(());
        }
        let mut deleted: Vec<OrphanedPart> = Vec::with_capacity(parts.len());
        let mut failure = None;
        for part in parts {
            match delete_staged(&*self.blobs, &part.staging_key).await {
                Ok(()) => deleted.push(part.clone()),
                Err(err) => {
                    failure.get_or_insert(err);
                }
            }
        }
        tx.s3_multipart().forget_orphans(&deleted).await?;
        tx.commit().await?;
        failure.map_or(Ok(()), Err)
    }
}

#[async_trait]
impl SingletonTask for MultipartExpiry {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    /// Expired uploads first, then orphans, a batch at a time while the lock is held. A failed
    /// expiry still lets the orphans be swept (one upload failing for good must not keep every
    /// orphan forever); the tick then fails with the first error (the runner reports it) and
    /// the next tick retries.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let expired = self.expire_batches(guard).await;
        let swept = self.sweep_batches(guard).await;
        expired.and(swept)
    }
}
