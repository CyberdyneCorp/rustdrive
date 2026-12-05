//! `BucketAliasRepo`: admin-defined S3 bucket names for folders (`bucket_aliases`, migration
//! 0702; design D-4a.2, decision C6 of D-4a.6).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::BucketAliasRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{BucketAlias, DriveSlug, NodeId, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct AliasRow {
    tenant_id: Uuid,
    name: String,
    node_id: Uuid,
    created_by: String,
    created_at: Timestamp,
}

impl AliasRow {
    fn into_alias(self) -> Result<BucketAlias, AppError> {
        Ok(BucketAlias {
            tenant: TenantId::from_uuid(self.tenant_id),
            name: DriveSlug::parse(&self.name)
                .map_err(|e| AppError::internal(format!("stored bucket alias is invalid: {e}")))?,
            node: NodeId::from_uuid(self.node_id),
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        })
    }
}

#[async_trait]
impl BucketAliasRepo for PgTx {
    async fn insert(&mut self, alias: &BucketAlias) -> Result<bool, AppError> {
        let inserted = sqlx::query!(
            "INSERT INTO bucket_aliases (tenant_id, name, node_id, created_by, created_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, name) DO NOTHING",
            alias.tenant.as_uuid(),
            alias.name.as_str(),
            alias.node.as_uuid(),
            alias.created_by.as_str(),
            alias.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        name: &DriveSlug,
    ) -> Result<Option<BucketAlias>, AppError> {
        let row = sqlx::query_as!(
            AliasRow,
            "SELECT tenant_id, name, node_id, created_by, created_at
             FROM bucket_aliases WHERE tenant_id = $1 AND name = $2",
            tenant.as_uuid(),
            name.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(AliasRow::into_alias).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<BucketAlias>, AppError> {
        // Names are `[a-z0-9-]`, so byte order and the cursor (the last name) agree.
        let after = page.after.as_ref().map(|c| c.0.as_str());
        let rows = sqlx::query_as!(
            AliasRow,
            r#"SELECT tenant_id, name, node_id, created_by, created_at
               FROM bucket_aliases
               WHERE tenant_id = $1 AND ($2::text IS NULL OR name COLLATE "C" > $2)
               ORDER BY name COLLATE "C"
               LIMIT $3"#,
            tenant.as_uuid(),
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut aliases = rows
            .into_iter()
            .map(AliasRow::into_alias)
            .collect::<Result<Vec<_>, _>>()?;
        let more = aliases.len() > page.limit_usize();
        aliases.truncate(page.limit_usize());
        let next = more
            .then(|| aliases.last().map(|a| PageCursor(a.name.to_string())))
            .flatten();
        Ok(Page {
            items: aliases,
            next,
        })
    }

    async fn delete(&mut self, tenant: TenantId, name: &DriveSlug) -> Result<bool, AppError> {
        let deleted = sqlx::query!(
            "DELETE FROM bucket_aliases WHERE tenant_id = $1 AND name = $2",
            tenant.as_uuid(),
            name.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(deleted.rows_affected() == 1)
    }
}
