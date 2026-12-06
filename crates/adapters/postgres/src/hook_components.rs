//! `HookComponentRepo`: uploaded hook component versions and their WebAssembly
//! (`hook_components`, migration 0801; phase 5 decision C19).

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_application::AppError;
use rustdrive_application::ports::HookComponentRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{HookComponent, HookComponentId, HookName, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

pub(crate) struct ComponentRow {
    pub(crate) tenant_id: Uuid,
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) version: i32,
    pub(crate) sha256: String,
    pub(crate) wit_version: String,
    pub(crate) size: i64,
    pub(crate) created_by: String,
    pub(crate) created_at: Timestamp,
}

impl ComponentRow {
    pub(crate) fn into_component(self) -> Result<HookComponent, AppError> {
        let bad = |what: &str| AppError::internal(format!("stored hook component: bad {what}"));
        Ok(HookComponent {
            id: HookComponentId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            name: HookName::parse(self.name).map_err(|_| bad("name"))?,
            version: u32::try_from(self.version).map_err(|_| bad("version"))?,
            sha256: self.sha256,
            wit_version: self.wit_version,
            size: u64::try_from(self.size).map_err(|_| bad("size"))?,
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        })
    }
}

/// The list cursor: `<version>|<name>`, in name then version order.
fn cursor(component: &HookComponent) -> PageCursor {
    PageCursor(format!("{}|{}", component.version, component.name.as_str()))
}

fn parse_cursor(cursor: &PageCursor) -> Result<(String, i32), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let (version, name) = cursor.0.split_once('|').ok_or_else(bad)?;
    Ok((name.to_owned(), version.parse().map_err(|_| bad())?))
}

fn version_param(version: u32) -> Result<i32, AppError> {
    i32::try_from(version).map_err(|_| AppError::invalid("the component version is out of range"))
}

#[async_trait]
impl HookComponentRepo for PgTx {
    async fn insert(&mut self, component: &HookComponent, wasm: &[u8]) -> Result<(), AppError> {
        let size = i64::try_from(wasm.len()).map_err(AppError::internal)?;
        sqlx::query!(
            "INSERT INTO hook_components
                 (tenant_id, id, name, version, sha256, wit_version, size, wasm, created_by,
                  created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            component.tenant.as_uuid(),
            component.id.as_uuid(),
            component.name.as_str(),
            version_param(component.version)?,
            component.sha256.as_str(),
            component.wit_version.as_str(),
            size,
            wasm,
            component.created_by.as_str(),
            component.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                AppError::conflict("another upload of this hook name took the version; retry")
            }
            other => db_err(other),
        })?;
        Ok(())
    }

    async fn next_version(&mut self, tenant: TenantId, name: &HookName) -> Result<u32, AppError> {
        let highest = sqlx::query_scalar!(
            "SELECT max(version) FROM hook_components WHERE tenant_id = $1 AND name = $2",
            tenant.as_uuid(),
            name.as_str(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?
        .unwrap_or(0);
        let highest = u32::try_from(highest).map_err(AppError::internal)?;
        Ok(highest + 1)
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: HookComponentId,
    ) -> Result<Option<HookComponent>, AppError> {
        let row = sqlx::query_as!(
            ComponentRow,
            "SELECT tenant_id, id, name, version, sha256, wit_version, size, created_by,
                    created_at
             FROM hook_components WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(ComponentRow::into_component).transpose()
    }

    async fn wasm(
        &mut self,
        tenant: TenantId,
        id: HookComponentId,
    ) -> Result<Option<Bytes>, AppError> {
        let wasm = sqlx::query_scalar!(
            "SELECT wasm FROM hook_components WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(wasm.map(Bytes::from))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<HookComponent>, AppError> {
        let after = page.after.as_ref().map(parse_cursor).transpose()?;
        let (after_name, after_version) = after.unzip();
        // Names are `[a-z0-9_]`, so byte order and the cursor agree.
        let rows = sqlx::query_as!(
            ComponentRow,
            r#"SELECT tenant_id, id, name, version, sha256, wit_version, size, created_by,
                      created_at
               FROM hook_components
               WHERE tenant_id = $1
                 AND ($2::text IS NULL OR (name COLLATE "C", version) > ($2, $3::int))
               ORDER BY name COLLATE "C", version
               LIMIT $4"#,
            tenant.as_uuid(),
            after_name,
            after_version,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = rows
            .into_iter()
            .map(ComponentRow::into_component)
            .collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > page.limit_usize();
        items.truncate(page.limit_usize());
        let next = more.then(|| items.last().map(cursor)).flatten();
        Ok(Page { items, next })
    }
}
