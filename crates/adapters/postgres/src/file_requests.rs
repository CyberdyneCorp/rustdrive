//! `FileRequestRepo`: `file_requests` and `file_request_uploads` (migration 0304).
//!
//! A request is found by the SHA-256 of its token (`file_requests_token`, unique), in any
//! tenant: the token is the credential of `/v1/r/{token}`. Every other read is tenant-scoped.
//! Upload records go with their node and their request (`ON DELETE CASCADE`).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::FileRequestRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    DriveId, FileRequest, FileRequestId, NodeId, ReceiptId, RequestUpload, SubjectId, TenantId,
    Timestamp, TokenHash, UploadLimits,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tx::PgTx;

struct RequestRow {
    tenant_id: Uuid,
    id: Uuid,
    drive_id: Uuid,
    folder_id: Uuid,
    title: String,
    instructions: Option<String>,
    max_file_bytes: Option<i64>,
    max_files: Option<i32>,
    max_total_bytes: Option<i64>,
    allowed_mime_types: Vec<String>,
    require_sign_in: bool,
    token_hash: Vec<u8>,
    expires_at: Option<Timestamp>,
    closed_at: Option<Timestamp>,
    uploads: i32,
    bytes: i64,
    created_by: String,
    created_at: Timestamp,
}

impl RequestRow {
    fn into_request(self) -> Result<FileRequest, AppError> {
        let token_hash: [u8; 32] = self
            .token_hash
            .try_into()
            .map_err(|_| AppError::internal("a stored token hash is not 32 bytes"))?;
        Ok(FileRequest {
            id: FileRequestId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            drive: DriveId::from_uuid(self.drive_id),
            folder: NodeId::from_uuid(self.folder_id),
            title: self.title,
            instructions: self.instructions,
            limits: UploadLimits {
                max_file_bytes: self.max_file_bytes.map(unsigned).transpose()?,
                max_files: self.max_files.map(unsigned).transpose()?,
                max_total_bytes: self.max_total_bytes.map(unsigned).transpose()?,
                allowed_mime_types: self.allowed_mime_types,
            },
            require_sign_in: self.require_sign_in,
            token_hash: TokenHash(token_hash),
            expires_at: self.expires_at,
            closed_at: self.closed_at,
            uploads: unsigned(self.uploads)?,
            bytes: unsigned(self.bytes)?,
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        })
    }
}

struct UploadRow {
    tenant_id: Uuid,
    id: Uuid,
    request_id: Uuid,
    node_id: Uuid,
    uploader_name: String,
    uploader_id: Option<String>,
    size: i64,
    received_at: Timestamp,
}

impl UploadRow {
    fn into_upload(self) -> Result<RequestUpload, AppError> {
        Ok(RequestUpload {
            id: ReceiptId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            request: FileRequestId::from_uuid(self.request_id),
            node: NodeId::from_uuid(self.node_id),
            uploader_name: self.uploader_name,
            uploader: self.uploader_id.map(SubjectId::new),
            size: unsigned(self.size)?,
            received_at: self.received_at,
        })
    }
}

fn unsigned<S, T: TryFrom<S>>(value: S) -> Result<T, AppError> {
    T::try_from(value).map_err(|_| AppError::internal("a stored count is out of range"))
}

fn signed<S, T: TryFrom<S>>(value: S) -> Result<T, AppError> {
    T::try_from(value).map_err(|_| AppError::invalid("a limit is out of range"))
}

/// `max_file_bytes`, `max_files` and `max_total_bytes` as stored.
type LimitColumns = (Option<i64>, Option<i32>, Option<i64>);

/// The limit columns of `limits`.
fn limit_columns(limits: &UploadLimits) -> Result<LimitColumns, AppError> {
    Ok((
        limits.max_file_bytes.map(signed).transpose()?,
        limits.max_files.map(signed).transpose()?,
        limits.max_total_bytes.map(signed).transpose()?,
    ))
}

#[async_trait]
impl FileRequestRepo for PgTx {
    async fn insert(&mut self, request: &FileRequest) -> Result<(), AppError> {
        let (max_file, max_files, max_total) = limit_columns(&request.limits)?;
        sqlx::query!(
            r#"INSERT INTO file_requests (tenant_id, id, drive_id, folder_id, title, instructions,
                                          max_file_bytes, max_files, max_total_bytes,
                                          allowed_mime_types, require_sign_in, token_hash,
                                          expires_at, closed_at, uploads, bytes, created_by,
                                          created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                       $17, $18)"#,
            request.tenant.as_uuid(),
            request.id.as_uuid(),
            request.drive.as_uuid(),
            request.folder.as_uuid(),
            request.title,
            request.instructions,
            max_file,
            max_files,
            max_total,
            &request.limits.allowed_mime_types,
            request.require_sign_in,
            &request.token_hash.0[..],
            request.expires_at,
            request.closed_at,
            signed::<_, i32>(request.uploads)?,
            signed::<_, i64>(request.bytes)?,
            request.created_by.as_str(),
            request.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError> {
        let row = sqlx::query_as!(
            RequestRow,
            "SELECT * FROM file_requests WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(RequestRow::into_request).transpose()
    }

    async fn find_by_token(&mut self, hash: &TokenHash) -> Result<Option<FileRequest>, AppError> {
        let row = sqlx::query_as!(
            RequestRow,
            "SELECT * FROM file_requests WHERE token_hash = $1",
            &hash.0[..],
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(RequestRow::into_request).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
    ) -> Result<Option<FileRequest>, AppError> {
        let row = sqlx::query_as!(
            RequestRow,
            "SELECT * FROM file_requests WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(RequestRow::into_request).transpose()
    }

    async fn list_for_folder(
        &mut self,
        tenant: TenantId,
        folder: NodeId,
        created_by: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<FileRequest>, AppError> {
        let (at, after) = match &page.after {
            Some(cursor) => {
                let (at, id) = parse_time_cursor(cursor)?;
                (Some(at), Some(id))
            }
            None => (None, None),
        };
        let mut rows = sqlx::query_as!(
            RequestRow,
            r#"SELECT * FROM file_requests
               WHERE tenant_id = $1 AND folder_id = $2
                 AND ($3::text IS NULL OR created_by = $3)
                 AND ($4::timestamptz IS NULL OR (created_at, id) < ($4, $5))
               ORDER BY created_at DESC, id DESC
               LIMIT $6"#,
            tenant.as_uuid(),
            folder.as_uuid(),
            created_by.map(SubjectId::as_str),
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = rows
            .last()
            .filter(|_| more)
            .map(|r| PageCursor(time_cursor(r.created_at, r.id)));
        let items = rows
            .into_iter()
            .map(RequestRow::into_request)
            .collect::<Result<_, _>>()?;
        Ok(Page { items, next })
    }

    async fn update(&mut self, request: &FileRequest) -> Result<(), AppError> {
        let (max_file, max_files, max_total) = limit_columns(&request.limits)?;
        let done = sqlx::query!(
            r#"UPDATE file_requests
               SET title = $3, instructions = $4, max_file_bytes = $5, max_files = $6,
                   max_total_bytes = $7, allowed_mime_types = $8, require_sign_in = $9,
                   expires_at = $10
               WHERE tenant_id = $1 AND id = $2"#,
            request.tenant.as_uuid(),
            request.id.as_uuid(),
            request.title,
            request.instructions,
            max_file,
            max_files,
            max_total,
            &request.limits.allowed_mime_types,
            request.require_sign_in,
            request.expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn close(
        &mut self,
        tenant: TenantId,
        id: FileRequestId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE file_requests SET closed_at = $3
               WHERE tenant_id = $1 AND id = $2 AND closed_at IS NULL"#,
            tenant.as_uuid(),
            id.as_uuid(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn delete(&mut self, tenant: TenantId, id: FileRequestId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM file_requests WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn record_upload(&mut self, upload: &RequestUpload) -> Result<(), AppError> {
        let size: i64 = signed(upload.size)?;
        let done = sqlx::query!(
            r#"WITH totals AS (
                   UPDATE file_requests SET uploads = uploads + 1, bytes = bytes + $7
                   WHERE tenant_id = $1 AND id = $3
                   RETURNING id
               )
               INSERT INTO file_request_uploads (tenant_id, id, request_id, node_id,
                                                 uploader_name, uploader_id, size, received_at)
               SELECT $1, $2, totals.id, $4, $5, $6, $7, $8 FROM totals"#,
            upload.tenant.as_uuid(),
            upload.id.as_uuid(),
            upload.request.as_uuid(),
            upload.node.as_uuid(),
            upload.uploader_name,
            upload.uploader.as_ref().map(SubjectId::as_str),
            size,
            upload.received_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn remove_upload(&mut self, upload: &RequestUpload) -> Result<bool, AppError> {
        let removed = sqlx::query_scalar!(
            r#"WITH gone AS (
                   DELETE FROM file_request_uploads
                   WHERE tenant_id = $1 AND id = $2
                   RETURNING request_id, size
               ), totals AS (
                   UPDATE file_requests r
                   SET uploads = r.uploads - 1, bytes = r.bytes - gone.size
                   FROM gone
                   WHERE r.tenant_id = $1 AND r.id = gone.request_id
               )
               SELECT count(*) AS "removed!" FROM gone"#,
            upload.tenant.as_uuid(),
            upload.id.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(removed > 0)
    }

    async fn upload_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<RequestUpload>, AppError> {
        let row = sqlx::query_as!(
            UploadRow,
            r#"SELECT tenant_id, id, request_id, node_id, uploader_name, uploader_id, size,
                      received_at
               FROM file_request_uploads WHERE tenant_id = $1 AND node_id = $2"#,
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(UploadRow::into_upload).transpose()
    }
}
