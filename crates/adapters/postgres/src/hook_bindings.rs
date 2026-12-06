//! `HookBindingRepo`: component versions bound to the pre-commit or post-commit trigger
//! (`hook_bindings`, migration 0801; phase 5 decisions C17 to C19).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::HookBindingRepo;
use rustdrive_application::ports::hook_binding_repo::BoundHook;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    HookBinding, HookBindingId, HookComponentId, HookFilter, HookTrigger, NodeId, TenantId,
    Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::hook_components::ComponentRow;
use crate::tx::PgTx;

struct BindingRow {
    tenant_id: Uuid,
    id: Uuid,
    component_id: Uuid,
    trigger: String,
    folder_id: Option<Uuid>,
    mime_types: Vec<String>,
    min_size: Option<i64>,
    max_size: Option<i64>,
    priority: i32,
    enabled: bool,
    fail_open: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl BindingRow {
    fn into_binding(self) -> Result<HookBinding, AppError> {
        let bad = |what: &str| AppError::internal(format!("stored hook binding: bad {what}"));
        let size = |v: Option<i64>| v.map(u64::try_from).transpose().map_err(|_| bad("size"));
        Ok(HookBinding {
            id: HookBindingId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            component: HookComponentId::from_uuid(self.component_id),
            trigger: HookTrigger::parse(&self.trigger).ok_or_else(|| bad("trigger"))?,
            filter: HookFilter {
                folder: self.folder_id.map(NodeId::from_uuid),
                mime_types: self.mime_types,
                min_size: size(self.min_size)?,
                max_size: size(self.max_size)?,
            },
            priority: self.priority,
            enabled: self.enabled,
            fail_open: self.fail_open,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// Run order of a trigger in listings: pre-commit first, as [`HookTrigger`] orders them.
fn trigger_rank(trigger: HookTrigger) -> i32 {
    match trigger {
        HookTrigger::PreCommit => 0,
        HookTrigger::PostCommit => 1,
        HookTrigger::Test => 2,
    }
}

/// The list cursor: `<trigger rank>|<priority>|<binding ID>`.
fn cursor(binding: &HookBinding) -> PageCursor {
    let rank = trigger_rank(binding.trigger);
    PageCursor(format!("{rank}|{}|{}", binding.priority, binding.id))
}

fn parse_cursor(cursor: &PageCursor) -> Result<(i32, i32, Uuid), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let mut parts = cursor.0.splitn(3, '|');
    let mut next = || parts.next().ok_or_else(bad);
    let rank = next()?.parse().map_err(|_| bad())?;
    let priority = next()?.parse().map_err(|_| bad())?;
    let id = Uuid::parse_str(next()?).map_err(|_| bad())?;
    Ok((rank, priority, id))
}

/// A size bound as stored: the use case keeps them within `i64`.
fn size_param(size: Option<u64>) -> Result<Option<i64>, AppError> {
    size.map(i64::try_from)
        .transpose()
        .map_err(|_| AppError::invalid("a size bound is out of range"))
}

#[async_trait]
impl HookBindingRepo for PgTx {
    async fn insert(&mut self, binding: &HookBinding) -> Result<(), AppError> {
        let filter = &binding.filter;
        sqlx::query!(
            "INSERT INTO hook_bindings
                 (tenant_id, id, component_id, trigger, folder_id, mime_types, min_size,
                  max_size, priority, enabled, fail_open, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            binding.tenant.as_uuid(),
            binding.id.as_uuid(),
            binding.component.as_uuid(),
            binding.trigger.as_str(),
            filter.folder.as_ref().map(NodeId::as_uuid),
            &filter.mime_types,
            size_param(filter.min_size)?,
            size_param(filter.max_size)?,
            binding.priority,
            binding.enabled,
            binding.fail_open,
            binding.created_at,
            binding.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError> {
        let row = sqlx::query_as!(
            BindingRow,
            "SELECT tenant_id, id, component_id, trigger, folder_id, mime_types, min_size,
                    max_size, priority, enabled, fail_open, created_at, updated_at
             FROM hook_bindings WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(BindingRow::into_binding).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError> {
        let row = sqlx::query_as!(
            BindingRow,
            "SELECT tenant_id, id, component_id, trigger, folder_id, mime_types, min_size,
                    max_size, priority, enabled, fail_open, created_at, updated_at
             FROM hook_bindings WHERE tenant_id = $1 AND id = $2
             FOR UPDATE",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(BindingRow::into_binding).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<HookBinding>, AppError> {
        let after = page.after.as_ref().map(parse_cursor).transpose()?;
        let rows = sqlx::query_as!(
            BindingRow,
            r#"SELECT tenant_id, id, component_id, trigger, folder_id, mime_types, min_size,
                      max_size, priority, enabled, fail_open, created_at, updated_at
               FROM hook_bindings
               WHERE tenant_id = $1
                 AND ($2::int IS NULL
                      OR (CASE trigger WHEN 'pre_commit' THEN 0 ELSE 1 END, priority, id)
                         > ($2, $3::int, $4::uuid))
               ORDER BY CASE trigger WHEN 'pre_commit' THEN 0 ELSE 1 END, priority, id
               LIMIT $5"#,
            tenant.as_uuid(),
            after.map(|a| a.0),
            after.map(|a| a.1),
            after.map(|a| a.2),
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = rows
            .into_iter()
            .map(BindingRow::into_binding)
            .collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > page.limit_usize();
        items.truncate(page.limit_usize());
        let next = more.then(|| items.last().map(cursor)).flatten();
        Ok(Page { items, next })
    }

    async fn update(&mut self, binding: &HookBinding) -> Result<bool, AppError> {
        let filter = &binding.filter;
        let updated = sqlx::query!(
            "UPDATE hook_bindings
             SET component_id = $3, folder_id = $4, mime_types = $5, min_size = $6,
                 max_size = $7, priority = $8, enabled = $9, fail_open = $10, updated_at = $11
             WHERE tenant_id = $1 AND id = $2",
            binding.tenant.as_uuid(),
            binding.id.as_uuid(),
            binding.component.as_uuid(),
            filter.folder.as_ref().map(NodeId::as_uuid),
            &filter.mime_types,
            size_param(filter.min_size)?,
            size_param(filter.max_size)?,
            binding.priority,
            binding.enabled,
            binding.fail_open,
            binding.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(updated.rows_affected() == 1)
    }

    async fn delete(&mut self, tenant: TenantId, id: HookBindingId) -> Result<bool, AppError> {
        let deleted = sqlx::query!(
            "DELETE FROM hook_bindings WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(deleted.rows_affected() == 1)
    }

    async fn enabled(
        &mut self,
        tenant: TenantId,
        trigger: HookTrigger,
    ) -> Result<Vec<BoundHook>, AppError> {
        let rows = sqlx::query!(
            "SELECT b.tenant_id, b.id, b.component_id, b.trigger, b.folder_id, b.mime_types,
                    b.min_size, b.max_size, b.priority, b.enabled, b.fail_open, b.created_at,
                    b.updated_at, c.name, c.version, c.sha256, c.wit_version, c.size,
                    c.created_by, c.created_at AS component_created_at
             FROM hook_bindings b
             JOIN hook_components c ON c.tenant_id = b.tenant_id AND c.id = b.component_id
             WHERE b.tenant_id = $1 AND b.trigger = $2 AND b.enabled
             ORDER BY b.priority, b.id",
            tenant.as_uuid(),
            trigger.as_str(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter()
            .map(|r| {
                let component = ComponentRow {
                    tenant_id: r.tenant_id,
                    id: r.component_id,
                    name: r.name,
                    version: r.version,
                    sha256: r.sha256,
                    wit_version: r.wit_version,
                    size: r.size,
                    created_by: r.created_by,
                    created_at: r.component_created_at,
                };
                let binding = BindingRow {
                    tenant_id: r.tenant_id,
                    id: r.id,
                    component_id: r.component_id,
                    trigger: r.trigger,
                    folder_id: r.folder_id,
                    mime_types: r.mime_types,
                    min_size: r.min_size,
                    max_size: r.max_size,
                    priority: r.priority,
                    enabled: r.enabled,
                    fail_open: r.fail_open,
                    created_at: r.created_at,
                    updated_at: r.updated_at,
                };
                Ok(BoundHook {
                    binding: binding.into_binding()?,
                    component: component.into_component()?,
                })
            })
            .collect()
    }

    async fn any_enabled(
        &mut self,
        tenant: TenantId,
        trigger: HookTrigger,
    ) -> Result<bool, AppError> {
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM hook_bindings
                   WHERE tenant_id = $1 AND trigger = $2 AND enabled
               ) AS "exists!""#,
            tenant.as_uuid(),
            trigger.as_str(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(exists)
    }
}
