//! `MetadataSchemaRepo`: registered JSON Schemas in `metadata_schemas`, one row per
//! `(tenant, namespace, version)`. Rows are only ever inserted.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::MetadataSchemaRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{MetadataSchema, Namespace, SubjectId, TenantId, Timestamp};
use serde_json::Value;

use crate::error::db_err;
use crate::tx::PgTx;

/// One `metadata_schemas` row, as the queries select it.
struct Row {
    namespace: String,
    version: i32,
    schema: Value,
    created_by: String,
    created_at: Timestamp,
}

impl Row {
    fn into_schema(self, tenant: TenantId) -> Result<MetadataSchema, AppError> {
        Ok(MetadataSchema {
            tenant,
            namespace: Namespace::parse(self.namespace)
                .map_err(|err| AppError::internal(format!("stored namespace: {err}")))?,
            version: u32::try_from(self.version)
                .map_err(|_| AppError::internal("stored schema version below 1"))?,
            schema: self.schema,
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        })
    }
}

/// Two registrations of one namespace racing for the same version: the loser is told to retry.
fn register_err(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => AppError::conflict(
            "another version of this schema was registered at the same time; retry",
        ),
        _ => db_err(err),
    }
}

#[async_trait]
impl MetadataSchemaRepo for PgTx {
    async fn register(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
        schema: &Value,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<MetadataSchema, AppError> {
        let version = sqlx::query_scalar!(
            r#"INSERT INTO metadata_schemas
                   (tenant_id, namespace, version, schema, created_by, created_at)
               SELECT $1, $2, COALESCE(MAX(version), 0) + 1, $3, $4, $5
               FROM metadata_schemas
               WHERE tenant_id = $1 AND namespace = $2
               RETURNING version"#,
            tenant.as_uuid(),
            namespace.as_str(),
            schema,
            by.as_str(),
            at,
        )
        .fetch_one(self.conn())
        .await
        .map_err(register_err)?;
        Row {
            namespace: namespace.as_str().to_owned(),
            version,
            schema: schema.clone(),
            created_by: by.as_str().to_owned(),
            created_at: at,
        }
        .into_schema(tenant)
    }

    async fn latest(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataSchema>, AppError> {
        sqlx::query_as!(
            Row,
            r#"SELECT namespace, version, schema, created_by, created_at
               FROM metadata_schemas
               WHERE tenant_id = $1 AND namespace = $2
               ORDER BY version DESC
               LIMIT 1"#,
            tenant.as_uuid(),
            namespace.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?
        .map(|row| row.into_schema(tenant))
        .transpose()
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
        version: u32,
    ) -> Result<Option<MetadataSchema>, AppError> {
        // A version beyond `integer` cannot exist.
        let Ok(version) = i32::try_from(version) else {
            return Ok(None);
        };
        sqlx::query_as!(
            Row,
            r#"SELECT namespace, version, schema, created_by, created_at
               FROM metadata_schemas
               WHERE tenant_id = $1 AND namespace = $2 AND version = $3"#,
            tenant.as_uuid(),
            namespace.as_str(),
            version,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?
        .map(|row| row.into_schema(tenant))
        .transpose()
    }

    async fn list_latest(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<MetadataSchema>, AppError> {
        // Keyset on the namespace in byte order (`COLLATE "C"`), as the fake orders it: a
        // locale collation would ignore the `.` and `_` that namespaces contain.
        let after = page.after.as_ref().map(|c| c.0.as_str());
        let mut rows = sqlx::query_as!(
            Row,
            r#"SELECT DISTINCT ON (namespace COLLATE "C")
                      namespace, version, schema, created_by, created_at
               FROM metadata_schemas
               WHERE tenant_id = $1 AND ($2::text IS NULL OR namespace COLLATE "C" > $2)
               ORDER BY namespace COLLATE "C", version DESC
               LIMIT $3"#,
            tenant.as_uuid(),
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
            .map(|row| PageCursor(row.namespace.clone()));
        let items = rows
            .into_iter()
            .map(|row| row.into_schema(tenant))
            .collect::<Result<_, _>>()?;
        Ok(Page { items, next })
    }
}
