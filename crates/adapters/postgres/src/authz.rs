//! The interim `AuthzPort` (design D5, task 4.3): access follows from drive ownership and
//! shared-drive membership only.
//!
//! - personal drive owner: `manage`
//! - shared-drive organizer: `manage`
//! - shared-drive member: `write`
//! - anyone else, or another tenant's ID: no access (`None`, which callers turn into 404)
//! - a quarantined node (decision B9): no access for anyone
//!
//! Every query is scoped to the caller's tenant, so another tenant's IDs look exactly like IDs
//! that do not exist. Phase 2 replaces this adapter with Pyloros `ReBAC`; see `docs/authz.md`.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::ports::AuthzPort;
use rustdrive_application::{AppError, RequestContext, UnitOfWork};
use rustdrive_domain::{Access, DriveId, DriveRole, NodeId, SubjectId};
use uuid::Uuid;

use crate::Database;
use crate::error::db_err;
use crate::reads::ReadSource;

/// Answers access questions from `drives` and `drive_members`, outside the use case's
/// transactions.
#[derive(Debug, Clone)]
pub struct PgAuthz {
    source: ReadSource,
}

impl PgAuthz {
    /// Reads `db`'s pool directly: shard-wide work, which holds no tenant's gate.
    pub fn new(db: &Database) -> Self {
        Self {
            source: ReadSource::Pool(db.pool().clone()),
        }
    }

    /// Reads in read transactions of `uow`: over a tenant's unit of work every decision
    /// passes the tenant gate on the shard that holds the tenant (phase 8, T5).
    pub fn over(uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            source: ReadSource::Uow(uow),
        }
    }
}

/// What decides a caller's access to one drive.
struct Grant {
    kind: String,
    owner_id: Option<String>,
    /// The caller's membership role, if any.
    role: Option<String>,
}

impl Grant {
    fn access(&self, subject: &SubjectId) -> Option<Access> {
        match self.kind.as_str() {
            "personal" => {
                (self.owner_id.as_deref() == Some(subject.as_str())).then_some(Access::Manage)
            }
            "shared" => self.role.as_deref().and_then(role_access),
            _ => None,
        }
    }
}

fn role_access(role: &str) -> Option<Access> {
    [DriveRole::Member, DriveRole::Organizer]
        .into_iter()
        .find(|r| r.as_str() == role)
        .map(DriveRole::access)
}

struct NodeGrant {
    node_id: Uuid,
    kind: String,
    owner_id: Option<String>,
    role: Option<String>,
}

struct DriveGrant {
    id: Uuid,
    kind: String,
    owner_id: Option<String>,
    role: Option<String>,
}

#[async_trait]
impl AuthzPort for PgAuthz {
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        let mut conn = self.source.open().await?;
        let grant = sqlx::query_as!(
            Grant,
            r#"SELECT d.kind, d.owner_id, m.role AS "role?"
               FROM nodes n
               JOIN drives d ON d.tenant_id = n.tenant_id AND d.id = n.drive_id
               LEFT JOIN drive_members m
                 ON m.tenant_id = d.tenant_id AND m.drive_id = d.id AND m.subject_id = $3
               WHERE n.tenant_id = $1 AND n.id = $2 AND NOT n.quarantined"#,
            ctx.tenant.as_uuid(),
            node.as_uuid(),
            ctx.subject.as_str(),
        )
        .fetch_optional(conn.conn()?)
        .await
        .map_err(db_err)?;
        conn.finish().await?;
        Ok(grant.and_then(|g| g.access(&ctx.subject)))
    }

    async fn nodes_access(
        &self,
        ctx: &RequestContext,
        nodes: &[NodeId],
    ) -> Result<Vec<Option<Access>>, AppError> {
        let ids: Vec<Uuid> = nodes.iter().map(NodeId::as_uuid).collect();
        let mut conn = self.source.open().await?;
        let rows = sqlx::query_as!(
            NodeGrant,
            r#"SELECT n.id AS node_id, d.kind, d.owner_id, m.role AS "role?"
               FROM nodes n
               JOIN drives d ON d.tenant_id = n.tenant_id AND d.id = n.drive_id
               LEFT JOIN drive_members m
                 ON m.tenant_id = d.tenant_id AND m.drive_id = d.id AND m.subject_id = $3
               WHERE n.tenant_id = $1 AND n.id = ANY($2) AND NOT n.quarantined"#,
            ctx.tenant.as_uuid(),
            &ids,
            ctx.subject.as_str(),
        )
        .fetch_all(conn.conn()?)
        .await
        .map_err(db_err)?;
        conn.finish().await?;
        let by_node: HashMap<Uuid, Option<Access>> = rows
            .into_iter()
            .map(|r| {
                let grant = Grant {
                    kind: r.kind,
                    owner_id: r.owner_id,
                    role: r.role,
                };
                (r.node_id, grant.access(&ctx.subject))
            })
            .collect();
        Ok(ids
            .iter()
            .map(|id| by_node.get(id).copied().flatten())
            .collect())
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        let mut conn = self.source.open().await?;
        let grant = sqlx::query_as!(
            Grant,
            r#"SELECT d.kind, d.owner_id, m.role AS "role?"
               FROM drives d
               LEFT JOIN drive_members m
                 ON m.tenant_id = d.tenant_id AND m.drive_id = d.id AND m.subject_id = $3
               WHERE d.tenant_id = $1 AND d.id = $2"#,
            ctx.tenant.as_uuid(),
            drive.as_uuid(),
            ctx.subject.as_str(),
        )
        .fetch_optional(conn.conn()?)
        .await
        .map_err(db_err)?;
        conn.finish().await?;
        Ok(grant.and_then(|g| g.access(&ctx.subject)))
    }

    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        let mut conn = self.source.open().await?;
        let rows = sqlx::query_as!(
            DriveGrant,
            r#"SELECT d.id, d.kind, d.owner_id, m.role AS "role?"
               FROM drives d
               LEFT JOIN drive_members m
                 ON m.tenant_id = d.tenant_id AND m.drive_id = d.id AND m.subject_id = $2
               WHERE d.tenant_id = $1
                 AND ((d.kind = 'personal' AND d.owner_id = $2) OR m.role IS NOT NULL)
               ORDER BY d.id"#,
            ctx.tenant.as_uuid(),
            ctx.subject.as_str(),
        )
        .fetch_all(conn.conn()?)
        .await
        .map_err(db_err)?;
        conn.finish().await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let grant = Grant {
                    kind: r.kind,
                    owner_id: r.owner_id,
                    role: r.role,
                };
                let access = grant.access(&ctx.subject)?;
                Some((DriveId::from_uuid(r.id), access))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(kind: &str, owner: Option<&str>, role: Option<&str>) -> Grant {
        Grant {
            kind: kind.into(),
            owner_id: owner.map(Into::into),
            role: role.map(Into::into),
        }
    }

    #[test]
    fn the_phase_1_rule() {
        let alice = SubjectId::new("alice");
        assert_eq!(
            grant("personal", Some("alice"), None).access(&alice),
            Some(Access::Manage)
        );
        assert_eq!(grant("personal", Some("bob"), None).access(&alice), None);
        assert_eq!(
            grant("shared", None, Some("organizer")).access(&alice),
            Some(Access::Manage)
        );
        assert_eq!(
            grant("shared", None, Some("member")).access(&alice),
            Some(Access::Write)
        );
        assert_eq!(grant("shared", None, None).access(&alice), None);
        assert_eq!(grant("shared", None, Some("owner")).access(&alice), None);
    }
}
