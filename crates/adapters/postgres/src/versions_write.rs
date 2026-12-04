//! `VersionWriter`: the version rows uploads add and version edits change.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::VersionWriter;
use rustdrive_domain::{NodeId, TenantId, Version, VersionId};

use crate::error::db_err;
use crate::tx::PgTx;

fn number(value: u32) -> Result<i32, AppError> {
    i32::try_from(value).map_err(|_| AppError::invalid("version number out of range"))
}

/// A unique violation means the version's ID or number is taken.
fn insert_err(err: sqlx::Error) -> AppError {
    let unique = matches!(&err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23505"));
    if unique {
        AppError::conflict("a version with this ID or number exists")
    } else {
        db_err(err)
    }
}

#[async_trait]
impl VersionWriter for PgTx {
    async fn next_number(&mut self, tenant: TenantId, node: NodeId) -> Result<u32, AppError> {
        let next = sqlx::query_scalar!(
            r#"SELECT COALESCE(MAX(number), 0)::bigint + 1 AS "next!"
               FROM versions WHERE tenant_id = $1 AND node_id = $2"#,
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        u32::try_from(next).map_err(|_| AppError::internal("version numbers exhausted"))
    }

    async fn insert(&mut self, version: &Version) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type,
                                   label, keep_forever, created_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            version.tenant.as_uuid(),
            version.id.as_uuid(),
            version.node.as_uuid(),
            number(version.number)?,
            version.blob.as_uuid(),
            i64::try_from(version.size).map_err(|_| AppError::invalid("version too large"))?,
            version.mime_type,
            version.label,
            version.keep_forever,
            version.created_by.as_str(),
            version.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(insert_err)?;
        Ok(())
    }

    async fn update(&mut self, version: &Version) -> Result<(), AppError> {
        let done = sqlx::query!(
            "UPDATE versions SET label = $3, keep_forever = $4 WHERE tenant_id = $1 AND id = $2",
            version.tenant.as_uuid(),
            version.id.as_uuid(),
            version.label,
            version.keep_forever,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }

    async fn delete(&mut self, tenant: TenantId, id: VersionId) -> Result<(), AppError> {
        let done = sqlx::query!(
            "DELETE FROM versions WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Err(AppError::not_found());
        }
        Ok(())
    }
}
