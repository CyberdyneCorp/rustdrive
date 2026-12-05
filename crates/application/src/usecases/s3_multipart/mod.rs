//! S3 multipart uploads (task 2.5, design D-4a.2, decision C9 of D-4a.6).
//!
//! Filled by W2-S3-WRITE: create, upload part (encrypted on arrival under the upload's random
//! DEK, staged as one object per part), list parts and uploads, complete (the parts in order
//! through an internal resumable session, so commit, versions, events and audit are the
//! normal ones) and abort. [`MultipartExpiry`] is the `s3.multipart_expiry` singleton: until
//! the stream fills its body, nothing can create an upload, so its work list stays empty.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{BlobStore, Clock};
use crate::uow::UnitOfWork;

/// Uploads expired per batch.
const BATCH: u32 = 100;
/// Pause between two passes.
const INTERVAL: Duration = Duration::from_mins(15);

/// The `s3.multipart_expiry` singleton: aborts uploads older than `s3.multipart_expiry_hours`
/// in every tenant, deleting their staged parts.
#[derive(Debug)]
pub struct MultipartExpiry {
    uow: Arc<dyn UnitOfWork>,
    // Deletes the staged part objects (W2-S3-WRITE).
    #[allow(dead_code, reason = "used once W2-S3-WRITE fills the expiry body")]
    blobs: Arc<dyn BlobStore>,
    clock: Arc<dyn Clock>,
}

impl MultipartExpiry {
    pub const NAME: &'static str = "s3.multipart_expiry";

    pub fn new(uow: Arc<dyn UnitOfWork>, blobs: Arc<dyn BlobStore>, clock: Arc<dyn Clock>) -> Self {
        Self { uow, blobs, clock }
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

    /// Placeholder until W2-S3-WRITE: an expired upload found here could only come from that
    /// stream's code, so finding one is reported instead of silently kept.
    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        let mut tx = self.uow.begin().await?;
        let expired = tx.s3_multipart().expired(self.clock.now(), BATCH).await?;
        drop(tx);
        if expired.is_empty() {
            Ok(())
        } else {
            Err(AppError::not_implemented("expiring S3 multipart uploads"))
        }
    }
}
