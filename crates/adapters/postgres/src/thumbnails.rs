//! `ThumbnailRepo`: `thumbnails` (migration 1500), one row per source blob and size. Its keys
//! to `blobs` do not cascade, so `drop_thumbnails` deletes the row before GC deletes either
//! blob.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::ThumbnailRepo;
use rustdrive_domain::{
    BlobId, KekVersion, TenantId, Thumbnail, ThumbnailOutcome, ThumbnailReason, ThumbnailSize,
    ThumbnailState, Timestamp,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// A row as stored.
struct Row {
    tenant_id: Uuid,
    source_blob_id: Uuid,
    size: i32,
    state: String,
    blob_id: Option<Uuid>,
    width: Option<i32>,
    height: Option<i32>,
    reason: Option<String>,
    decoder_version: i32,
    retry_at: Option<Timestamp>,
    created_at: Timestamp,
}

fn corrupt(what: &str) -> AppError {
    AppError::internal(format!("thumbnails: invalid {what} in a stored row"))
}

fn pixels(value: Option<i32>) -> Result<u16, AppError> {
    value
        .and_then(|v| u16::try_from(v).ok())
        .ok_or_else(|| corrupt("dimension"))
}

fn outcome(row: &Row) -> Result<ThumbnailOutcome, AppError> {
    let state = ThumbnailState::parse(&row.state).ok_or_else(|| corrupt("state"))?;
    let reason = row.reason.as_deref().and_then(ThumbnailReason::parse);
    Ok(match (state, reason) {
        (ThumbnailState::Ready, _) => ThumbnailOutcome::Ready {
            blob: BlobId::from_uuid(row.blob_id.ok_or_else(|| corrupt("picture"))?),
            width: pixels(row.width)?,
            height: pixels(row.height)?,
        },
        (ThumbnailState::Refused, Some(reason)) => ThumbnailOutcome::Refused { reason },
        (ThumbnailState::Failed, Some(reason)) => ThumbnailOutcome::Failed {
            reason,
            retry_at: row.retry_at.ok_or_else(|| corrupt("retry time"))?,
        },
        _ => return Err(corrupt("reason")),
    })
}

fn to_thumbnail(row: &Row) -> Result<Thumbnail, AppError> {
    let size = u16::try_from(row.size).ok().and_then(ThumbnailSize::new);
    Ok(Thumbnail {
        tenant: TenantId::from_uuid(row.tenant_id),
        source: BlobId::from_uuid(row.source_blob_id),
        size: size.ok_or_else(|| corrupt("size"))?,
        outcome: outcome(row)?,
        decoder_version: u32::try_from(row.decoder_version).map_err(|_| corrupt("version"))?,
        created_at: row.created_at,
    })
}

/// The columns `outcome` fills: `(blob_id, width, height, reason, retry_at)`.
type Columns = (
    Option<Uuid>,
    Option<i32>,
    Option<i32>,
    Option<&'static str>,
    Option<Timestamp>,
);

fn columns(outcome: ThumbnailOutcome) -> Columns {
    match outcome {
        ThumbnailOutcome::Ready {
            blob,
            width,
            height,
        } => (
            Some(blob.as_uuid()),
            Some(width.into()),
            Some(height.into()),
            None,
            None,
        ),
        ThumbnailOutcome::Refused { reason } => (None, None, None, Some(reason.as_str()), None),
        ThumbnailOutcome::Failed { reason, retry_at } => {
            (None, None, None, Some(reason.as_str()), Some(retry_at))
        }
    }
}

/// Locks what something derived from `source` depends on, a thumbnail or insights, and tells
/// whether it may be stored under KEK `kek`. `FOR SHARE` conflicts with the `UPDATE`s of a shred
/// (`destroy`, `set_kek_state`), of a GC claim and of a reference change, so whichever commits
/// first, the other sees it.
pub(crate) async fn lock_derived_source(
    conn: &mut PgConnection,
    tenant: TenantId,
    source: BlobId,
    kek: KekVersion,
) -> Result<bool, AppError> {
    let version =
        i32::try_from(kek.0).map_err(|_| AppError::internal("blobs: KEK version out of range"))?;
    let ok = sqlx::query_scalar!(
        r#"SELECT (b.state = 'active' AND b.refcount > 0
                       AND ks.state <> 'destroyed' AND kp.state <> 'destroyed') AS "ok!"
               FROM blobs b
               JOIN tenant_keks ks ON ks.tenant_id = b.tenant_id AND ks.version = b.kek_version
               JOIN tenant_keks kp ON kp.tenant_id = b.tenant_id AND kp.version = $3
               WHERE b.tenant_id = $1 AND b.id = $2
               FOR SHARE OF b, ks, kp"#,
        tenant.as_uuid(),
        source.as_uuid(),
        version,
    )
    .fetch_optional(conn)
    .await
    .map_err(db_err)?;
    Ok(ok.unwrap_or(false))
}

#[async_trait]
impl ThumbnailRepo for PgTx {
    async fn find(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        size: ThumbnailSize,
    ) -> Result<Option<Thumbnail>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, source_blob_id, size, state, blob_id, width, height, reason,
                      decoder_version, retry_at, created_at
               FROM thumbnails
               WHERE tenant_id = $1 AND source_blob_id = $2 AND size = $3"#,
            tenant.as_uuid(),
            source.as_uuid(),
            i32::from(size.get()),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.as_ref().map(to_thumbnail).transpose()
    }

    async fn lock_source(
        &mut self,
        tenant: TenantId,
        source: BlobId,
        kek: KekVersion,
    ) -> Result<bool, AppError> {
        lock_derived_source(self.conn(), tenant, source, kek).await
    }

    async fn record(&mut self, thumbnail: &Thumbnail) -> Result<bool, AppError> {
        let (blob, width, height, reason, retry_at) = columns(thumbnail.outcome);
        let version = i32::try_from(thumbnail.decoder_version)
            .map_err(|_| AppError::internal("thumbnails: decoder version out of range"))?;
        let done = sqlx::query!(
            r#"INSERT INTO thumbnails (tenant_id, source_blob_id, size, state, blob_id, width,
                                       height, reason, decoder_version, retry_at, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
               ON CONFLICT (tenant_id, source_blob_id, size) DO UPDATE
               SET state = EXCLUDED.state, blob_id = EXCLUDED.blob_id,
                   width = EXCLUDED.width, height = EXCLUDED.height,
                   reason = EXCLUDED.reason, decoder_version = EXCLUDED.decoder_version,
                   retry_at = EXCLUDED.retry_at, created_at = EXCLUDED.created_at
               WHERE thumbnails.state <> 'ready'"#,
            thumbnail.tenant.as_uuid(),
            thumbnail.source.as_uuid(),
            i32::from(thumbnail.size.get()),
            thumbnail.outcome.state().as_str(),
            blob,
            width,
            height,
            reason,
            version,
            retry_at,
            thumbnail.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn drop_by_source(
        &mut self,
        tenant: TenantId,
        sources: &[BlobId],
    ) -> Result<Vec<Thumbnail>, AppError> {
        let ids: Vec<Uuid> = sources.iter().map(BlobId::as_uuid).collect();
        let rows = sqlx::query_as!(
            Row,
            r#"DELETE FROM thumbnails
               WHERE tenant_id = $1 AND source_blob_id = ANY($2)
               RETURNING tenant_id, source_blob_id, size, state, blob_id, width, height, reason,
                         decoder_version, retry_at, created_at"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.iter().map(to_thumbnail).collect()
    }

    async fn sources(
        &mut self,
        tenant: TenantId,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<BlobId>, AppError> {
        let ids = sqlx::query_scalar!(
            r#"SELECT DISTINCT source_blob_id FROM thumbnails
               WHERE tenant_id = $1 AND ($2::uuid IS NULL OR source_blob_id > $2)
               ORDER BY source_blob_id
               LIMIT $3"#,
            tenant.as_uuid(),
            after.map(|a| a.as_uuid()),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(ids.into_iter().map(BlobId::from_uuid).collect())
    }
}
