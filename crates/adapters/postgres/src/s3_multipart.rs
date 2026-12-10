//! `MultipartRepo`: S3 multipart uploads and their staged parts (`s3_multipart_uploads`,
//! `s3_multipart_parts`, migration 0704) and the orphaned parts' records
//! (`s3_multipart_orphans`, migration 0730, filled by a trigger whenever a part row is
//! deleted).

use async_trait::async_trait;
use rustdrive_application::ports::multipart_repo::OrphanedPart;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{MultipartPart, MultipartRepo, MultipartUpload};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{Cipher, MultipartId, NodeId, SubjectId, TenantId, Timestamp};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct UploadRow {
    tenant_id: Uuid,
    id: Uuid,
    root_id: Uuid,
    object_key: String,
    dek_wrapped: Vec<u8>,
    kek_version: i32,
    cipher: String,
    mime_type: Option<String>,
    metadata: Value,
    created_by: String,
    created_at: Timestamp,
    expires_at: Timestamp,
}

fn corrupt(what: &'static str) -> AppError {
    AppError::internal(format!("an s3_multipart row has an invalid {what}"))
}

impl TryFrom<UploadRow> for MultipartUpload {
    type Error = AppError;

    fn try_from(row: UploadRow) -> Result<Self, AppError> {
        let metadata: Map<String, Value> = match row.metadata {
            Value::Object(map) => map,
            _ => return Err(corrupt("metadata")),
        };
        Ok(MultipartUpload {
            tenant: TenantId::from_uuid(row.tenant_id),
            id: MultipartId::from_uuid(row.id),
            root: NodeId::from_uuid(row.root_id),
            key: row.object_key,
            dek_wrapped: row.dek_wrapped,
            kek_version: u32::try_from(row.kek_version).map_err(|_| corrupt("kek_version"))?,
            cipher: Cipher::parse(&row.cipher).ok_or_else(|| corrupt("cipher"))?,
            mime_type: row.mime_type,
            metadata,
            created_by: SubjectId::new(row.created_by),
            created_at: row.created_at,
            expires_at: row.expires_at,
        })
    }
}

fn uploads(rows: Vec<UploadRow>) -> Result<Vec<MultipartUpload>, AppError> {
    rows.into_iter().map(MultipartUpload::try_from).collect()
}

struct PartRow {
    tenant_id: Uuid,
    upload_id: Uuid,
    part_number: i32,
    size: i64,
    etag: String,
    staging_key: String,
    created_at: Timestamp,
}

impl TryFrom<PartRow> for MultipartPart {
    type Error = AppError;

    fn try_from(row: PartRow) -> Result<Self, AppError> {
        Ok(MultipartPart {
            tenant: TenantId::from_uuid(row.tenant_id),
            upload: MultipartId::from_uuid(row.upload_id),
            number: u16::try_from(row.part_number).map_err(|_| corrupt("part_number"))?,
            size: u64::try_from(row.size).map_err(|_| corrupt("size"))?,
            etag: row.etag,
            staging_key: row.staging_key,
            created_at: row.created_at,
        })
    }
}

/// `<upload id>|<key>`: the key is last, as it may hold `|`.
fn cursor_of(upload: &MultipartUpload) -> PageCursor {
    PageCursor(format!("{}|{}", upload.id, upload.key))
}

fn parse_cursor(cursor: &PageCursor) -> Result<(Uuid, String), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let (id, key) = cursor.0.split_once('|').ok_or_else(bad)?;
    Ok((Uuid::parse_str(id).map_err(|_| bad())?, key.to_owned()))
}

/// The upload is gone (aborted meanwhile): its parts' foreign key fails.
fn upload_gone(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => AppError::not_found(),
        _ => db_err(err),
    }
}

fn upload_exists(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            AppError::new(ErrorCode::Conflict, "the upload exists")
        }
        _ => db_err(err),
    }
}

fn limit(limit: u32) -> i64 {
    i64::from(limit)
}

#[async_trait]
impl MultipartRepo for PgTx {
    async fn create(&mut self, upload: &MultipartUpload) -> Result<(), AppError> {
        let kek_version = i32::try_from(upload.kek_version)
            .map_err(|_| AppError::invalid("KEK version out of range"))?;
        sqlx::query!(
            "INSERT INTO s3_multipart_uploads (tenant_id, id, root_id, object_key, dek_wrapped,
                                               kek_version, cipher, mime_type, metadata,
                                               created_by, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            upload.tenant.as_uuid(),
            upload.id.as_uuid(),
            upload.root.as_uuid(),
            upload.key,
            upload.dek_wrapped,
            kek_version,
            upload.cipher.as_str(),
            upload.mime_type,
            Value::Object(upload.metadata.clone()),
            upload.created_by.as_str(),
            upload.created_at,
            upload.expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(upload_exists)?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
    ) -> Result<Option<MultipartUpload>, AppError> {
        let row = sqlx::query_as!(
            UploadRow,
            "SELECT tenant_id, id, root_id, object_key, dek_wrapped, kek_version, cipher,
                    mime_type, metadata, created_by, created_at, expires_at
             FROM s3_multipart_uploads WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(MultipartUpload::try_from).transpose()
    }

    /// Keys compare byte-wise (`COLLATE "C"`), as the cursor and S3 do.
    async fn list(
        &mut self,
        tenant: TenantId,
        root: NodeId,
        page: &PageRequest,
    ) -> Result<Page<MultipartUpload>, AppError> {
        let after = page.after.as_ref().map(parse_cursor).transpose()?;
        let (after_id, after_key) = after.unzip();
        let rows = sqlx::query_as!(
            UploadRow,
            r#"SELECT tenant_id, id, root_id, object_key, dek_wrapped, kek_version, cipher,
                      mime_type, metadata, created_by, created_at, expires_at
               FROM s3_multipart_uploads
               WHERE tenant_id = $1 AND root_id = $2
                 AND ($3::text IS NULL
                      OR (object_key COLLATE "C", id) > ($3::text COLLATE "C", $4::uuid))
               ORDER BY object_key COLLATE "C", id
               LIMIT $5"#,
            tenant.as_uuid(),
            root.as_uuid(),
            after_key,
            after_id,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = uploads(rows)?;
        let more = items.len() > usize::from(page.limit);
        items.truncate(usize::from(page.limit));
        let next = more.then(|| items.last().map(cursor_of)).flatten();
        Ok(Page { items, next })
    }

    /// A resent part updates its row in place; the trigger records the replaced staging key
    /// as orphaned (the caller deletes its object too, best effort).
    async fn put_part(&mut self, part: &MultipartPart) -> Result<Option<MultipartPart>, AppError> {
        let size = i64::try_from(part.size).map_err(|_| AppError::invalid("part too large"))?;
        let earlier = sqlx::query_as!(
            PartRow,
            "SELECT tenant_id, upload_id, part_number, size, etag, staging_key, created_at
             FROM s3_multipart_parts
             WHERE tenant_id = $1 AND upload_id = $2 AND part_number = $3
             FOR UPDATE",
            part.tenant.as_uuid(),
            part.upload.as_uuid(),
            i32::from(part.number),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        sqlx::query!(
            "INSERT INTO s3_multipart_parts (tenant_id, upload_id, part_number, size, etag,
                                             staging_key, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (tenant_id, upload_id, part_number) DO UPDATE
             SET size = EXCLUDED.size, etag = EXCLUDED.etag,
                 staging_key = EXCLUDED.staging_key, created_at = EXCLUDED.created_at",
            part.tenant.as_uuid(),
            part.upload.as_uuid(),
            i32::from(part.number),
            size,
            part.etag,
            part.staging_key,
            part.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(upload_gone)?;
        earlier.map(MultipartPart::try_from).transpose()
    }

    async fn parts(
        &mut self,
        tenant: TenantId,
        upload: MultipartId,
    ) -> Result<Vec<MultipartPart>, AppError> {
        let rows = sqlx::query_as!(
            PartRow,
            "SELECT tenant_id, upload_id, part_number, size, etag, staging_key, created_at
             FROM s3_multipart_parts
             WHERE tenant_id = $1 AND upload_id = $2
             ORDER BY part_number",
            tenant.as_uuid(),
            upload.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(MultipartPart::try_from).collect()
    }

    /// The parts go with the upload (`ON DELETE CASCADE`); the trigger records each.
    async fn delete(&mut self, tenant: TenantId, id: MultipartId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM s3_multipart_uploads WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn claim_completion(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
        token: Uuid,
        now: Timestamp,
        until: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE s3_multipart_uploads
             SET completion_token = $3, completion_until = $5
             WHERE tenant_id = $1 AND id = $2
               AND (completion_token IS NULL OR completion_token = $3 OR completion_until < $4)",
            tenant.as_uuid(),
            id.as_uuid(),
            token,
            now,
            until,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn release_completion(
        &mut self,
        tenant: TenantId,
        id: MultipartId,
        token: Uuid,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE s3_multipart_uploads
             SET completion_token = NULL, completion_until = NULL
             WHERE tenant_id = $1 AND id = $2 AND completion_token = $3",
            tenant.as_uuid(),
            id.as_uuid(),
            token,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn expired(
        &mut self,
        before: Timestamp,
        limit_rows: u32,
    ) -> Result<Vec<MultipartUpload>, AppError> {
        let rows = sqlx::query_as!(
            UploadRow,
            "SELECT tenant_id, id, root_id, object_key, dek_wrapped, kek_version, cipher,
                    mime_type, metadata, created_by, created_at, expires_at
             FROM s3_multipart_uploads
             WHERE expires_at < $1
               AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
             ORDER BY expires_at, tenant_id, id
             LIMIT $2",
            before,
            limit(limit_rows),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        uploads(rows)
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn orphans(&mut self, limit_rows: u32) -> Result<Vec<OrphanedPart>, AppError> {
        let rows = sqlx::query!(
            "SELECT tenant_id, staging_key FROM s3_multipart_orphans
             WHERE tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
             ORDER BY recorded_at, tenant_id, staging_key
             LIMIT $1",
            limit(limit_rows),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| OrphanedPart {
                tenant: TenantId::from_uuid(r.tenant_id),
                staging_key: r.staging_key,
            })
            .collect())
    }

    async fn forget_orphans(&mut self, parts: &[OrphanedPart]) -> Result<(), AppError> {
        let tenants: Vec<Uuid> = parts.iter().map(|p| p.tenant.as_uuid()).collect();
        let keys: Vec<String> = parts.iter().map(|p| p.staging_key.clone()).collect();
        sqlx::query!(
            "DELETE FROM s3_multipart_orphans o
             USING unnest($1::uuid[], $2::text[]) AS f (tenant_id, staging_key)
             WHERE o.tenant_id = f.tenant_id AND o.staging_key = f.staging_key",
            &tenants,
            &keys,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
