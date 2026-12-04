//! The chunk lease: one request at a time appends to an upload, and no transaction stays open
//! while a chunk streams in.
//!
//! A chunk takes the lease in a short transaction, streams with no database connection held,
//! renews the lease as it goes, and saves its checkpoint only while it still holds the lease
//! at the offset it started from. A client that stalls past the lease loses it to the next
//! request; its renewal or its save then fails, so it never advances the checkpoint
//! (nonce safety, `docs/encryption.md`).

use std::time::Duration;

use rustdrive_domain::{TenantId, Timestamp, Upload, UploadId};
use uuid::Uuid;

use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::Services;

/// How long a lease lasts without renewal.
pub(super) const LEASE: Duration = Duration::from_mins(1);
/// How long a streaming chunk waits between renewals: a third of the lease, so a renewal
/// that is late by a slow part upload still lands in time.
const RENEW_EVERY: Duration = Duration::from_secs(20);

/// A held lease.
#[derive(Debug)]
pub(super) struct Lease {
    tenant: TenantId,
    upload: UploadId,
    owner: Uuid,
    renew_at: Timestamp,
}

impl Lease {
    /// Takes the lease on `upload` in `tx`; it holds once `tx` commits. `conflict` while
    /// another request holds it.
    pub(super) async fn take(
        s: &Services,
        tx: &mut dyn Tx,
        tenant: TenantId,
        upload: UploadId,
    ) -> Result<Lease, AppError> {
        let owner = s.ids.next();
        let now = s.clock.now();
        let taken = tx
            .uploads()
            .take_lease(tenant, upload, owner, (now, now + LEASE))
            .await?;
        if !taken {
            return Err(AppError::conflict(
                "another request is appending to this upload; retry once it ends",
            ));
        }
        Ok(Lease {
            tenant,
            upload,
            owner,
            renew_at: now + RENEW_EVERY,
        })
    }

    /// Renews the lease when due. `conflict` if another request took it over.
    pub(super) async fn keep(&mut self, s: &Services) -> Result<(), AppError> {
        let now = s.clock.now();
        if now < self.renew_at {
            return Ok(());
        }
        let mut tx = s.uow.begin().await?;
        let renewed = tx
            .uploads()
            .renew_lease(self.tenant, self.upload, self.owner, now + LEASE)
            .await?;
        if !renewed {
            return Err(lost());
        }
        tx.commit().await?;
        self.renew_at = now + RENEW_EVERY;
        Ok(())
    }

    /// Writes `after` and releases the lease, if the lease still holds and the upload is
    /// still at `before`'s offset; `conflict` otherwise.
    pub(super) async fn save(
        &self,
        s: &Services,
        before: &Upload,
        after: &Upload,
    ) -> Result<(), AppError> {
        let mut tx = s.uow.begin().await?;
        let saved = tx
            .uploads()
            .update_leased(after, before.offset, self.owner)
            .await?;
        if !saved {
            return Err(lost());
        }
        tx.commit().await
    }

    /// Gives the lease up, so the client's retry need not wait for it to lapse. Best effort:
    /// an unreleased lease lapses after [`LEASE`].
    pub(super) async fn release(&self, s: &Services) {
        let Ok(mut tx) = s.uow.begin().await else {
            return;
        };
        let released = tx
            .uploads()
            .release_lease(self.tenant, self.upload, self.owner)
            .await;
        if released.is_ok() {
            let _ = tx.commit().await;
        }
    }
}

fn lost() -> AppError {
    AppError::conflict(
        "another request took this upload over; ask for its offset (HEAD) and resume from there",
    )
}
