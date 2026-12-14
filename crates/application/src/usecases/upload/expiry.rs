//! The upload expiry singleton (task 7.4): removes uploads past their expiry, aborting their
//! multipart upload and deleting their staging object and any uncommitted copy, and frees the
//! reservation of an unfinished one (quotas Q10).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Timestamp, Upload};

use super::resumable::{end_reservation, release_upload};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{BlobStore, Clock};
use crate::quota::Meter;
use crate::uow::UnitOfWork;

/// Uploads handled per batch.
const BATCH: u16 = 100;
/// Pause between two passes.
const INTERVAL: Duration = Duration::from_mins(5);

/// Removes expired uploads in every tenant: unfinished ones lose their staged data, and
/// finished ones their row (kept until then so a client can read the result with `HEAD`).
#[derive(Debug)]
pub struct UploadExpiry {
    uow: Arc<dyn UnitOfWork>,
    blobs: Arc<dyn BlobStore>,
    clock: Arc<dyn Clock>,
    interval: Duration,
}

impl UploadExpiry {
    pub fn new(uow: Arc<dyn UnitOfWork>, blobs: Arc<dyn BlobStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            uow,
            blobs,
            clock,
            interval: INTERVAL,
        }
    }

    /// Removes one upload, unless a request extended or removed it meanwhile or the shard no
    /// longer holds its tenant `active` (phase 8, T5: its staged objects are deleted under the
    /// tenant gate, before the commit).
    async fn expire(&self, upload: &Upload, now: Timestamp) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(upload.tenant, false).await? {
            return Ok(());
        }
        let current = tx
            .uploads()
            .get_for_update(upload.tenant, upload.id)
            .await?;
        let Some(current) = current.filter(|u| u.expires_at < now) else {
            return Ok(());
        };
        release_upload(&*self.blobs, &current).await?;
        tx.uploads().delete(current.tenant, current.id).await?;
        // Reservations move no level (levels follow stored bytes): counters only.
        end_reservation(tx.as_mut(), Meter::counters_only(now), &current).await?;
        tx.commit().await
    }

    /// Expires every upload of `batch`, going on past failures. Fails with the first failure
    /// (naming its upload and tenant, nothing secret) and how many failed.
    async fn expire_all(&self, batch: &[Upload], now: Timestamp) -> Result<(), AppError> {
        let mut first = None;
        let mut failed = 0usize;
        for upload in batch {
            if let Err(err) = self.expire(upload, now).await {
                failed += 1;
                first.get_or_insert((upload.tenant, upload.id, err));
            }
        }
        match first {
            None => Ok(()),
            Some((tenant, id, err)) => Err(AppError::new(
                err.code(),
                format!(
                    "{failed} expired uploads not removed, first upload {id} of tenant {tenant}"
                ),
            )
            .with_source(err)),
        }
    }
}

#[async_trait]
impl SingletonTask for UploadExpiry {
    fn name(&self) -> &'static str {
        "upload.expiry"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    /// A failed upload does not hold up the rest of its batch; the tick then ends with the
    /// first failure (the runner reports it), so a batch that keeps failing is not refetched
    /// in a loop. The next tick retries.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        loop {
            let now = self.clock.now();
            let batch = {
                let mut tx = self.uow.begin().await?;
                tx.uploads().expired(now, BATCH).await?
            };
            self.expire_all(&batch, now).await?;
            if batch.len() < usize::from(BATCH) || !guard.still_held().await {
                return Ok(());
            }
        }
    }
}
