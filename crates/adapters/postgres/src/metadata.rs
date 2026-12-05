//! `MetadataRepo`: one JSON document per node and namespace in `metadata` (design D-3.2,
//! decisions C4 and C5). Documents go with their node (`ON DELETE CASCADE`); `system.labels`
//! is refused by a check constraint, so it can never be stored.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::MetadataRepo;
use rustdrive_domain::{
    MetadataDoc, MetadataEntry, Namespace, NodeId, SubjectId, TenantId, Timestamp,
};
use serde_json::Value;
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct MetadataRow {
    tenant_id: Uuid,
    node_id: Uuid,
    namespace: String,
    doc: Value,
    schema_version: Option<i32>,
    revision: i64,
    updated_by: String,
    updated_at: Timestamp,
}

impl MetadataRow {
    fn into_entry(self) -> Result<MetadataEntry, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("stored metadata {what} is invalid"));
        Ok(MetadataEntry {
            tenant: TenantId::from_uuid(self.tenant_id),
            node: NodeId::from_uuid(self.node_id),
            namespace: Namespace::parse(self.namespace).map_err(|_| corrupt("namespace"))?,
            // A stored document passed the limit in force when it was written; a lower limit
            // configured since applies to the next write, never to reading it back.
            doc: MetadataDoc::parse(self.doc, usize::MAX).map_err(|_| corrupt("document"))?,
            schema_version: self
                .schema_version
                .map(u32::try_from)
                .transpose()
                .map_err(|_| corrupt("schema version"))?,
            revision: u64::try_from(self.revision).map_err(|_| corrupt("revision"))?,
            updated_by: SubjectId::new(self.updated_by),
            updated_at: self.updated_at,
        })
    }
}

#[async_trait]
impl MetadataRepo for PgTx {
    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError> {
        let row = sqlx::query_as!(
            MetadataRow,
            r#"SELECT tenant_id, node_id, namespace, doc, schema_version, revision, updated_by,
                      updated_at
               FROM metadata
               WHERE tenant_id = $1 AND node_id = $2 AND namespace = $3"#,
            tenant.as_uuid(),
            node.as_uuid(),
            namespace.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(MetadataRow::into_entry).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError> {
        let row = sqlx::query_as!(
            MetadataRow,
            r#"SELECT tenant_id, node_id, namespace, doc, schema_version, revision, updated_by,
                      updated_at
               FROM metadata
               WHERE tenant_id = $1 AND node_id = $2 AND namespace = $3
               FOR UPDATE"#,
            tenant.as_uuid(),
            node.as_uuid(),
            namespace.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(MetadataRow::into_entry).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<MetadataEntry>, AppError> {
        let rows = sqlx::query_as!(
            MetadataRow,
            r#"SELECT tenant_id, node_id, namespace, doc, schema_version, revision, updated_by,
                      updated_at
               FROM metadata
               WHERE tenant_id = $1 AND node_id = $2
               ORDER BY namespace COLLATE "C""#,
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(MetadataRow::into_entry).collect()
    }

    async fn put(&mut self, entry: &MetadataEntry) -> Result<(), AppError> {
        let schema_version = entry
            .schema_version
            .map(i32::try_from)
            .transpose()
            .map_err(AppError::internal)?;
        let revision = i64::try_from(entry.revision).map_err(AppError::internal)?;
        sqlx::query!(
            r#"INSERT INTO metadata (tenant_id, node_id, namespace, doc, schema_version, revision,
                                     updated_by, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
               ON CONFLICT (tenant_id, node_id, namespace) DO UPDATE
               SET doc = EXCLUDED.doc, schema_version = EXCLUDED.schema_version,
                   revision = EXCLUDED.revision, updated_by = EXCLUDED.updated_by,
                   updated_at = EXCLUDED.updated_at"#,
            entry.tenant.as_uuid(),
            entry.node.as_uuid(),
            entry.namespace.as_str(),
            Value::Object(entry.doc.as_map().clone()),
            schema_version,
            revision,
            entry.updated_by.as_str(),
            entry.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM metadata WHERE tenant_id = $1 AND node_id = $2 AND namespace = $3",
            tenant.as_uuid(),
            node.as_uuid(),
            namespace.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO metadata (tenant_id, node_id, namespace, doc, schema_version, revision,
                                     updated_by, updated_at)
               SELECT tenant_id, $3, namespace, doc, schema_version, 1, $4, $5
               FROM metadata
               WHERE tenant_id = $1 AND node_id = $2"#,
            tenant.as_uuid(),
            source.as_uuid(),
            copy.as_uuid(),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
