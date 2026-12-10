//! `UploadRepo`: durable tus upload state, so any API node can take the next chunk.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::UploadRepo;
use rustdrive_domain::{
    Cipher, KekVersion, NodeId, NodeName, SubjectId, TenantId, Timestamp, Upload, UploadId,
    UploadPart, UploadState, UploadTarget,
};
use serde_json::{Value, json};
use sqlx::types::Uuid;
use sqlx::types::time::OffsetDateTime;

use crate::error::db_err;
use crate::tx::PgTx;

/// An `uploads` row as stored.
struct UploadRow {
    tenant_id: Uuid,
    id: Uuid,
    created_by: String,
    target_kind: String,
    parent_id: Option<Uuid>,
    name: Option<String>,
    file_id: Option<Uuid>,
    mime_type: String,
    length: i64,
    offset: i64,
    staging_key: String,
    multipart_id: Option<String>,
    parts: Value,
    wrapped_dek: Vec<u8>,
    kek_version: i32,
    cipher: String,
    sealed_state: Vec<u8>,
    state: String,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    expires_at: OffsetDateTime,
}

fn corrupt(what: &'static str) -> AppError {
    AppError::internal(format!("uploads row has an invalid {what}"))
}

const STATES: [UploadState; 4] = [
    UploadState::Active,
    UploadState::Committing,
    UploadState::Completed,
    UploadState::Aborted,
];

fn parse_state(state: &str) -> Result<UploadState, AppError> {
    STATES
        .into_iter()
        .find(|s| s.as_str() == state)
        .ok_or_else(|| corrupt("state"))
}

fn parse_target(row: &UploadRow) -> Result<UploadTarget, AppError> {
    match (
        row.target_kind.as_str(),
        row.parent_id,
        &row.name,
        row.file_id,
    ) {
        ("new_file", Some(parent), Some(name), None) => Ok(UploadTarget::NewFile {
            parent: NodeId::from_uuid(parent),
            name: NodeName::parse(name.clone()).map_err(|_| corrupt("name"))?,
        }),
        ("new_version", None, None, Some(file)) => Ok(UploadTarget::NewVersion {
            file: NodeId::from_uuid(file),
        }),
        _ => Err(corrupt("target")),
    }
}

fn parse_parts(parts: &Value) -> Result<Vec<UploadPart>, AppError> {
    let items = parts.as_array().ok_or_else(|| corrupt("parts"))?;
    items
        .iter()
        .map(|part| {
            let number = part["number"].as_u64().and_then(|n| u16::try_from(n).ok());
            let etag = part["etag"].as_str();
            match (number, etag) {
                (Some(number), Some(etag)) => Ok(UploadPart {
                    number,
                    etag: etag.to_owned(),
                }),
                _ => Err(corrupt("part")),
            }
        })
        .collect()
}

fn parts_json(parts: &[UploadPart]) -> Value {
    Value::Array(
        parts
            .iter()
            .map(|p| json!({ "number": p.number, "etag": p.etag }))
            .collect(),
    )
}

fn size(value: i64, what: &'static str) -> Result<u64, AppError> {
    u64::try_from(value).map_err(|_| corrupt(what))
}

impl TryFrom<UploadRow> for Upload {
    type Error = AppError;

    fn try_from(row: UploadRow) -> Result<Self, AppError> {
        Ok(Upload {
            target: parse_target(&row)?,
            parts: parse_parts(&row.parts)?,
            state: parse_state(&row.state)?,
            id: UploadId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            created_by: SubjectId::new(row.created_by),
            mime_type: row.mime_type,
            length: size(row.length, "length")?,
            offset: size(row.offset, "offset")?,
            staging_key: row.staging_key,
            multipart_id: row.multipart_id,
            wrapped_dek: row.wrapped_dek,
            kek_version: KekVersion(
                u32::try_from(row.kek_version).map_err(|_| corrupt("kek_version"))?,
            ),
            cipher: Cipher::parse(&row.cipher).ok_or_else(|| corrupt("cipher"))?,
            sealed_state: row.sealed_state,
            created_at: row.created_at,
            updated_at: row.updated_at,
            expires_at: row.expires_at,
        })
    }
}

fn to_upload(row: Option<UploadRow>) -> Result<Option<Upload>, AppError> {
    row.map(Upload::try_from).transpose()
}

/// The target as the `target_kind`, `parent_id`, `name` and `file_id` columns.
fn target_columns(
    target: &UploadTarget,
) -> (&'static str, Option<Uuid>, Option<&str>, Option<Uuid>) {
    match target {
        UploadTarget::NewFile { parent, name } => (
            "new_file",
            Some(parent.as_uuid()),
            Some(name.as_str()),
            None,
        ),
        UploadTarget::NewVersion { file } => ("new_version", None, None, Some(file.as_uuid())),
    }
}

fn column(value: u64) -> Result<i64, AppError> {
    i64::try_from(value).map_err(|_| AppError::invalid("upload too large"))
}

fn kek_version(version: KekVersion) -> Result<i32, AppError> {
    i32::try_from(version.0).map_err(|_| AppError::invalid("KEK version out of range"))
}

#[async_trait]
impl UploadRepo for PgTx {
    async fn insert(&mut self, upload: &Upload) -> Result<(), AppError> {
        let (kind, parent, name, file) = target_columns(&upload.target);
        sqlx::query!(
            r#"INSERT INTO uploads (tenant_id, id, created_by, target_kind, parent_id, name,
                                    file_id, mime_type, length, "offset", staging_key,
                                    multipart_id, parts, wrapped_dek, kek_version, cipher,
                                    sealed_state, state, created_at, updated_at, expires_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                       $17, $18, $19, $20, $21)"#,
            upload.tenant.as_uuid(),
            upload.id.as_uuid(),
            upload.created_by.as_str(),
            kind,
            parent,
            name,
            file,
            upload.mime_type,
            column(upload.length)?,
            column(upload.offset)?,
            upload.staging_key,
            upload.multipart_id,
            parts_json(&upload.parts),
            upload.wrapped_dek,
            kek_version(upload.kek_version)?,
            upload.cipher.as_str(),
            upload.sealed_state,
            upload.state.as_str(),
            upload.created_at,
            upload.updated_at,
            upload.expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: UploadId) -> Result<Option<Upload>, AppError> {
        let row = sqlx::query_as!(
            UploadRow,
            r#"SELECT tenant_id, id, created_by, target_kind, parent_id, name, file_id, mime_type,
                      length, "offset", staging_key, multipart_id, parts, wrapped_dek,
                      kek_version, cipher, sealed_state, state, created_at, updated_at,
                      expires_at
               FROM uploads WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        to_upload(row)
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: UploadId,
    ) -> Result<Option<Upload>, AppError> {
        let row = sqlx::query_as!(
            UploadRow,
            r#"SELECT tenant_id, id, created_by, target_kind, parent_id, name, file_id, mime_type,
                      length, "offset", staging_key, multipart_id, parts, wrapped_dek,
                      kek_version, cipher, sealed_state, state, created_at, updated_at,
                      expires_at
               FROM uploads WHERE tenant_id = $1 AND id = $2
               FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        to_upload(row)
    }

    /// Writes everything that changes while an upload runs: target (a completed upload names
    /// its file), offset, multipart state, sealed state, state and times.
    async fn update(&mut self, upload: &Upload) -> Result<(), AppError> {
        let (kind, parent, name, file) = target_columns(&upload.target);
        let done = sqlx::query!(
            r#"UPDATE uploads
               SET target_kind = $3, parent_id = $4, name = $5, file_id = $6, "offset" = $7,
                   multipart_id = $8, parts = $9, sealed_state = $10, state = $11,
                   updated_at = $12, expires_at = $13
               WHERE tenant_id = $1 AND id = $2"#,
            upload.tenant.as_uuid(),
            upload.id.as_uuid(),
            kind,
            parent,
            name,
            file,
            column(upload.offset)?,
            upload.multipart_id,
            parts_json(&upload.parts),
            upload.sealed_state,
            upload.state.as_str(),
            upload.updated_at,
            upload.expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn take_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
        (now, until): (Timestamp, Timestamp),
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE uploads SET lease_owner = $3, lease_until = $5
               WHERE tenant_id = $1 AND id = $2
                 AND (lease_owner IS NULL OR lease_owner = $3 OR lease_until < $4)"#,
            tenant.as_uuid(),
            id.as_uuid(),
            owner,
            now,
            until,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn renew_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
        until: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE uploads SET lease_until = $4
               WHERE tenant_id = $1 AND id = $2 AND lease_owner = $3"#,
            tenant.as_uuid(),
            id.as_uuid(),
            owner,
            until,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// Releases the lease and writes the upload in one transaction step: the conditional
    /// release proves the lease and the offset, and holds the row lock for the update.
    async fn update_leased(
        &mut self,
        upload: &Upload,
        offset: u64,
        owner: Uuid,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE uploads SET lease_owner = NULL, lease_until = NULL
               WHERE tenant_id = $1 AND id = $2 AND lease_owner = $3 AND "offset" = $4"#,
            upload.tenant.as_uuid(),
            upload.id.as_uuid(),
            owner,
            column(offset)?,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Ok(false);
        }
        self.update(upload).await?;
        Ok(true)
    }

    async fn release_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"UPDATE uploads SET lease_owner = NULL, lease_until = NULL
               WHERE tenant_id = $1 AND id = $2 AND lease_owner = $3"#,
            tenant.as_uuid(),
            id.as_uuid(),
            owner,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn delete(&mut self, tenant: TenantId, id: UploadId) -> Result<(), AppError> {
        sqlx::query!(
            "DELETE FROM uploads WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn expired(&mut self, now: Timestamp, limit: u16) -> Result<Vec<Upload>, AppError> {
        let rows = sqlx::query_as!(
            UploadRow,
            r#"SELECT tenant_id, id, created_by, target_kind, parent_id, name, file_id, mime_type,
                      length, "offset", staging_key, multipart_id, parts, wrapped_dek,
                      kek_version, cipher, sealed_state, state, created_at, updated_at,
                      expires_at
               FROM uploads
               WHERE expires_at < $1
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY expires_at
               LIMIT $2"#,
            now,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(Upload::try_from).collect()
    }
}
