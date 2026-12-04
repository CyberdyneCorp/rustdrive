//! The upload expiry singleton (task 7.4): removes uploads past their expiry, aborting their
//! multipart upload and deleting their staging object.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Timestamp, Upload};

use super::resumable::release_staging;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{BlobStore, Clock};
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

    /// Removes one upload, unless a request extended or removed it meanwhile.
    async fn expire(&self, upload: &Upload, now: Timestamp) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        let current = tx
            .uploads()
            .get_for_update(upload.tenant, upload.id)
            .await?;
        let Some(current) = current.filter(|u| u.expires_at < now) else {
            return Ok(());
        };
        release_staging(&*self.blobs, &current).await?;
        tx.uploads().delete(current.tenant, current.id).await?;
        tx.commit().await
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

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        loop {
            let now = self.clock.now();
            let batch = {
                let mut tx = self.uow.begin().await?;
                tx.uploads().expired(now, BATCH).await?
            };
            for upload in &batch {
                self.expire(upload, now).await?;
            }
            if batch.len() < usize::from(BATCH) || !guard.still_held().await {
                return Ok(());
            }
        }
    }
}
