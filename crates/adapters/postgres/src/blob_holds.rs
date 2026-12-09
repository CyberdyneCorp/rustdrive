//! `BlobHolds` over the phase-6 tables (phase 7, streams.md S11): what keeps an unreferenced
//! blob's object past the GC grace period although no version counts it.
//!
//! | Source | Held while | Why |
//! | --- | --- | --- |
//! | `site_snapshot_files` | always (every snapshot, current or not; retention is backlog) | the `sites` role serves the Rustdrive target from the blob store |
//! | the same, for a site in `building` | reported as `site_build` | `site.build` reads the snapshot's files |
//! | `ipfs_pins` | `pinning` | `ipfs.pin` streams the ciphertext to the node; once `pinned`, IPFS has its own copy |
//! | `arweave_archives` | `pending` | `arweave.upload` uploads the ciphertext, again after a crash before it recorded the submission |
//!
//! The lookup runs in the GC's claim transaction, which has locked the candidate rows.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use rustdrive_application::content::gc::{BlobHolds, HoldSource, record_held};
use rustdrive_application::{AppError, Tx};
use rustdrive_domain::{BlobId, TenantId};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// The Postgres hold sources. The claim transaction must be a [`PgTx`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PgBlobHolds;

#[async_trait]
impl BlobHolds for PgBlobHolds {
    async fn held(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        blob_ids: &[BlobId],
    ) -> Result<HashSet<BlobId>, AppError> {
        if blob_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let tx = tx
            .as_any_mut()
            .and_then(|tx| tx.downcast_mut::<PgTx>())
            .ok_or_else(|| AppError::internal("blob holds: not a Postgres transaction"))?;
        let held = holds(tx, tenant, blob_ids).await?;
        record_held(held.values().copied());
        Ok(held.into_keys().collect())
    }
}

/// Each held blob of `ids`, with the first source (in [`HoldSource`] order) that holds it.
async fn holds(
    tx: &mut PgTx,
    tenant: TenantId,
    ids: &[BlobId],
) -> Result<HashMap<BlobId, HoldSource>, AppError> {
    let ids: Vec<Uuid> = ids.iter().map(BlobId::as_uuid).collect();
    let rows = sqlx::query!(
        r#"SELECT f.blob_id AS "blob_id!",
                  CASE WHEN s.state = 'building' THEN 'site_build' ELSE 'site_snapshot' END
                      AS "source!"
             FROM site_snapshot_files f
             JOIN site_snapshots sn ON sn.tenant_id = f.tenant_id AND sn.id = f.snapshot_id
             JOIN sites s ON s.tenant_id = sn.tenant_id AND s.id = sn.site_id
            WHERE f.tenant_id = $1 AND f.blob_id = ANY($2)
           UNION ALL
           SELECT blob_id, 'ipfs_pin' FROM ipfs_pins
            WHERE tenant_id = $1 AND blob_id = ANY($2) AND state = 'pinning'
           UNION ALL
           SELECT blob_id, 'arweave_archive' FROM arweave_archives
            WHERE tenant_id = $1 AND blob_id = ANY($2) AND state = 'pending'"#,
        tenant.as_uuid(),
        &ids,
    )
    .fetch_all(tx.conn())
    .await
    .map_err(db_err)?;
    let mut held: HashMap<BlobId, HoldSource> = HashMap::new();
    for row in rows {
        let source = HoldSource::parse(&row.source)
            .ok_or_else(|| AppError::internal("blob holds: unknown source"))?;
        let first = held.entry(BlobId::from_uuid(row.blob_id)).or_insert(source);
        *first = (*first).min(source);
    }
    Ok(held)
}
