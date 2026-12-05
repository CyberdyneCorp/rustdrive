//! `PermissionRepo`: direct grants on nodes (`permissions`, migration 0301).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::PermissionRepo;
use rustdrive_domain::{
    Grant, GroupId, NodeId, OrgId, PermissionId, ShareRole, Subject, SubjectId, TenantId, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tenants::unique_is_conflict;
use crate::tx::PgTx;

struct GrantRow {
    tenant_id: Uuid,
    id: Uuid,
    node_id: Uuid,
    subject_kind: String,
    subject_id: String,
    role: String,
    granted_by: String,
    granted_at: Timestamp,
}

impl GrantRow {
    fn into_grant(self) -> Result<Grant, AppError> {
        Ok(Grant {
            id: PermissionId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            node: NodeId::from_uuid(self.node_id),
            subject: subject_from(&self.subject_kind, self.subject_id)?,
            role: role_from(&self.role)?,
            granted_by: SubjectId::new(self.granted_by),
            granted_at: self.granted_at,
        })
    }
}

fn grants(rows: Vec<GrantRow>) -> Result<Vec<Grant>, AppError> {
    rows.into_iter().map(GrantRow::into_grant).collect()
}

/// A subject as stored in `subject_kind` and `subject_id`.
pub(crate) fn subject_from(kind: &str, id: String) -> Result<Subject, AppError> {
    match kind {
        "user" => Ok(Subject::User(SubjectId::new(id))),
        "group" => Uuid::parse_str(&id)
            .map(|g| Subject::Group(GroupId::from_uuid(g)))
            .map_err(|_| AppError::internal(format!("bad group id `{id}`"))),
        "org" => Ok(Subject::Org(OrgId::new(id))),
        other => Err(AppError::internal(format!("bad subject kind `{other}`"))),
    }
}

pub(crate) fn role_from(value: &str) -> Result<ShareRole, AppError> {
    value
        .parse()
        .map_err(|_| AppError::internal(format!("bad role `{value}`")))
}

#[async_trait]
impl PermissionRepo for PgTx {
    async fn insert(&mut self, grant: &Grant) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO permissions
                 (tenant_id, id, node_id, subject_kind, subject_id, role, granted_by, granted_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            grant.tenant.as_uuid(),
            grant.id.as_uuid(),
            grant.node.as_uuid(),
            grant.subject.kind().as_str(),
            grant.subject.id_text(),
            grant.role.as_str(),
            grant.granted_by.as_str(),
            grant.granted_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| unique_is_conflict(e, "the subject already has a grant on this node"))?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: PermissionId) -> Result<Option<Grant>, AppError> {
        let row = sqlx::query_as!(
            GrantRow,
            r#"SELECT tenant_id, id, node_id, subject_kind, subject_id, role, granted_by, granted_at
               FROM permissions WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(GrantRow::into_grant).transpose()
    }

    async fn find(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        subject: &Subject,
    ) -> Result<Option<Grant>, AppError> {
        let row = sqlx::query_as!(
            GrantRow,
            r#"SELECT tenant_id, id, node_id, subject_kind, subject_id, role, granted_by, granted_at
               FROM permissions
               WHERE tenant_id = $1 AND node_id = $2 AND subject_kind = $3 AND subject_id = $4"#,
            tenant.as_uuid(),
            node.as_uuid(),
            subject.kind().as_str(),
            subject.id_text(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(GrantRow::into_grant).transpose()
    }

    async fn list_for_nodes(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<Vec<Grant>, AppError> {
        let ids: Vec<Uuid> = nodes.iter().map(NodeId::as_uuid).collect();
        let rows = sqlx::query_as!(
            GrantRow,
            r#"SELECT p.tenant_id, p.id, p.node_id, p.subject_kind, p.subject_id, p.role,
                      p.granted_by, p.granted_at
               FROM permissions p
               JOIN unnest($2::uuid[]) WITH ORDINALITY AS wanted (node_id, position)
                 ON wanted.node_id = p.node_id
               WHERE p.tenant_id = $1
               ORDER BY wanted.position, p.granted_at, p.id"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        grants(rows)
    }

    async fn for_subject(
        &mut self,
        tenant: TenantId,
        subject: &Subject,
    ) -> Result<Vec<Grant>, AppError> {
        let rows = sqlx::query_as!(
            GrantRow,
            r#"SELECT tenant_id, id, node_id, subject_kind, subject_id, role, granted_by, granted_at
               FROM permissions
               WHERE tenant_id = $1 AND subject_kind = $2 AND subject_id = $3
               ORDER BY granted_at, id"#,
            tenant.as_uuid(),
            subject.kind().as_str(),
            subject.id_text(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        grants(rows)
    }

    async fn set_role(
        &mut self,
        tenant: TenantId,
        id: PermissionId,
        role: ShareRole,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE permissions SET role = $3 WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
            role.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn delete(&mut self, tenant: TenantId, id: PermissionId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM permissions WHERE tenant_id = $1 AND id = $2",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn owners_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<Grant>, AppError> {
        let rows = sqlx::query_as!(
            GrantRow,
            r#"SELECT tenant_id, id, node_id, subject_kind, subject_id, role, granted_by, granted_at
               FROM permissions
               WHERE tenant_id = $1 AND node_id = $2 AND role = 'owner'
               ORDER BY granted_at, id
               FOR UPDATE"#,
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        grants(rows)
    }
}
