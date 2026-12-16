//! `RetentionRepo`: the deletion lock (`tenant_retention`), the coverage checks (the functions
//! of migration 1401, which the triggers use too) and the policies' revisions
//! (`retention_policies`; retention R2 to R5).
//!
//! The coverage checks compare a hold's release with the database's clock; the policy reads take
//! the moment they are asked about.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{
    DeletionScope, NewPolicyRevision, RetentionRepo, ScopePolicy, TenantRetention,
};
use rustdrive_domain::retention::{
    PolicyRevision, PolicyRules, PolicyScope, ScopedRules, TrashPeriod,
};
use rustdrive_domain::{
    BlobId, Deletion, NodeId, PolicyId, SubjectId, TenantId, Timestamp, VersionId,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// Whether a lifted hold counts for its grace period.
fn graced(deletion: Deletion) -> bool {
    deletion == Deletion::Automatic
}

struct RetentionRow {
    active_holds: i64,
    has_retention: bool,
}

impl From<RetentionRow> for TenantRetention {
    fn from(row: RetentionRow) -> Self {
        TenantRetention {
            active_holds: u64::try_from(row.active_holds).unwrap_or(0),
            has_retention: row.has_retention,
        }
    }
}

struct PolicyRow {
    tenant_id: Uuid,
    id: Uuid,
    node_id: Option<Uuid>,
    revision: i32,
    trash_days: Option<i32>,
    trash_forever: bool,
    version_keep_last: Option<i32>,
    version_keep_days: Option<i32>,
    effective_at: Timestamp,
    created_by: String,
    created_at: Timestamp,
}

impl From<PolicyRow> for PolicyRevision {
    fn from(row: PolicyRow) -> Self {
        PolicyRevision {
            id: PolicyId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            scope: scope(row.node_id),
            revision: positive(row.revision),
            rules: rules(
                row.trash_days,
                row.trash_forever,
                row.version_keep_last,
                row.version_keep_days,
            ),
            effective_at: row.effective_at,
            created_by: SubjectId::new(row.created_by),
            created_at: row.created_at,
        }
    }
}

fn scope(node: Option<Uuid>) -> PolicyScope {
    node.map_or(PolicyScope::Tenant, |n| {
        PolicyScope::Folder(NodeId::from_uuid(n))
    })
}

fn node_of(scope: PolicyScope) -> Option<Uuid> {
    scope.folder().map(|n| n.as_uuid())
}

fn rules(
    trash_days: Option<i32>,
    trash_forever: bool,
    keep_last: Option<i32>,
    keep_days: Option<i32>,
) -> PolicyRules {
    let trash = if trash_forever {
        Some(TrashPeriod::Forever)
    } else {
        trash_days.map(|d| TrashPeriod::Days(positive(d)))
    };
    PolicyRules {
        trash,
        version_keep_last: keep_last.map(positive),
        version_keep_days: keep_days.map(positive),
    }
}

/// Columns with `>= 1` CHECK constraints.
fn positive(value: i32) -> u32 {
    u32::try_from(value).unwrap_or(1)
}

fn to_db(value: Option<u32>) -> Result<Option<i32>, AppError> {
    value
        .map(|v| i32::try_from(v).map_err(|_| AppError::invalid("the policy is out of range")))
        .transpose()
}

/// The folder is not the tenant's (or is gone), or a concurrent change took the number.
fn policy_err(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => AppError::not_found(),
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            AppError::conflict("the policy was changed at the same time")
        }
        _ => db_err(err),
    }
}

/// Orders the latest revisions in force and pending by scope.
fn by_scope(rows: Vec<PolicyRow>, at: Timestamp) -> Vec<ScopePolicy> {
    let mut policies: Vec<ScopePolicy> = Vec::new();
    for revision in rows.into_iter().map(PolicyRevision::from) {
        if policies.last().is_none_or(|p| p.scope != revision.scope) {
            policies.push(ScopePolicy {
                scope: revision.scope,
                in_force: None,
                pending: None,
            });
        }
        let Some(policy) = policies.last_mut() else {
            continue;
        };
        if revision.effective_at > at {
            policy.pending = Some(revision);
        } else {
            policy.in_force = Some(revision);
        }
    }
    policies
}

impl PgTx {
    /// The tenant's `tenant_retention` row when it is missing: only a tenant a move of the
    /// previous release brought here has none.
    async fn create_retention_row(&mut self, tenant: TenantId) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO tenant_retention (tenant_id) VALUES ($1) ON CONFLICT (tenant_id) DO NOTHING",
            tenant.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn share_retention_row(
        &mut self,
        tenant: TenantId,
    ) -> Result<Option<TenantRetention>, AppError> {
        let row = sqlx::query_as!(
            RetentionRow,
            "SELECT active_holds, has_retention FROM tenant_retention
             WHERE tenant_id = $1 FOR SHARE",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(TenantRetention::from))
    }

    async fn own_retention_row(
        &mut self,
        tenant: TenantId,
    ) -> Result<Option<TenantRetention>, AppError> {
        let row = sqlx::query_as!(
            RetentionRow,
            "SELECT active_holds, has_retention FROM tenant_retention
             WHERE tenant_id = $1 FOR UPDATE",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(TenantRetention::from))
    }

    async fn versions_preserved(
        &mut self,
        tenant: TenantId,
        ids: &[VersionId],
        deletion: Deletion,
    ) -> Result<bool, AppError> {
        let ids: Vec<Uuid> = ids.iter().map(VersionId::as_uuid).collect();
        sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM versions v
                   WHERE v.tenant_id = $1 AND v.id = ANY($2)
                     AND rustdrive_version_preserved(v.tenant_id, v.node_id, v.created_by,
                             CASE WHEN $3 THEN rustdrive_release_grace() ELSE interval '0' END)
               ) AS "preserved!""#,
            tenant.as_uuid(),
            &ids,
            graced(deletion),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }

    async fn blob_preserved(
        &mut self,
        tenant: TenantId,
        blob: BlobId,
        deletion: Deletion,
    ) -> Result<bool, AppError> {
        sqlx::query_scalar!(
            r#"SELECT rustdrive_blob_preserved($1, $2,
                          CASE WHEN $3 THEN rustdrive_release_grace() ELSE interval '0' END)
                      AS "preserved!""#,
            tenant.as_uuid(),
            blob.as_uuid(),
            graced(deletion),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }

    async fn tenant_preserved(
        &mut self,
        tenant: TenantId,
        deletion: Deletion,
    ) -> Result<bool, AppError> {
        sqlx::query_scalar!(
            r#"SELECT rustdrive_tenant_preserved($1,
                          CASE WHEN $2 THEN rustdrive_release_grace() ELSE interval '0' END)
                      AS "preserved!""#,
            tenant.as_uuid(),
            graced(deletion),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }
}

#[async_trait]
impl RetentionRepo for PgTx {
    async fn lock_shared(&mut self, tenant: TenantId) -> Result<TenantRetention, AppError> {
        if let Some(row) = self.share_retention_row(tenant).await? {
            return Ok(row);
        }
        self.create_retention_row(tenant).await?;
        let row = self.share_retention_row(tenant).await?;
        row.ok_or_else(|| AppError::internal("the tenant's retention row is missing"))
    }

    async fn lock_exclusive(&mut self, tenant: TenantId) -> Result<TenantRetention, AppError> {
        if let Some(row) = self.own_retention_row(tenant).await? {
            return Ok(row);
        }
        self.create_retention_row(tenant).await?;
        let row = self.own_retention_row(tenant).await?;
        row.ok_or_else(|| AppError::internal("the tenant's retention row is missing"))
    }

    async fn is_preserved(
        &mut self,
        tenant: TenantId,
        scope: DeletionScope<'_>,
        deletion: Deletion,
    ) -> Result<bool, AppError> {
        match scope {
            DeletionScope::Subtree(top) => {
                let preserved = self.preserved_among(tenant, &[top], deletion).await?;
                Ok(!preserved.is_empty())
            }
            DeletionScope::Versions(ids) => self.versions_preserved(tenant, ids, deletion).await,
            DeletionScope::Blob(blob) => self.blob_preserved(tenant, blob, deletion).await,
            DeletionScope::Tenant => self.tenant_preserved(tenant, deletion).await,
        }
    }

    async fn preserved_among(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
        deletion: Deletion,
    ) -> Result<Vec<NodeId>, AppError> {
        let nodes: Vec<Uuid> = nodes.iter().map(NodeId::as_uuid).collect();
        let preserved = sqlx::query_scalar!(
            r#"SELECT n.id AS "id!"
               FROM unnest($2::uuid[]) WITH ORDINALITY AS n (id, ord)
               WHERE rustdrive_subtree_preserved($1, n.id,
                         CASE WHEN $3 THEN rustdrive_release_grace() ELSE interval '0' END)
               ORDER BY n.ord"#,
            tenant.as_uuid(),
            &nodes,
            graced(deletion),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(preserved.into_iter().map(NodeId::from_uuid).collect())
    }

    async fn add_policy(&mut self, new: &NewPolicyRevision) -> Result<PolicyRevision, AppError> {
        self.cancel_pending_policy(new.tenant, new.scope, &new.created_by, new.created_at)
            .await?;
        let (days, forever) = match new.rules.trash {
            Some(TrashPeriod::Days(days)) => (Some(days), false),
            Some(TrashPeriod::Forever) => (None, true),
            None => (None, false),
        };
        let row = sqlx::query_as!(
            PolicyRow,
            "INSERT INTO retention_policies
                 (tenant_id, id, node_id, revision, trash_days, trash_forever, version_keep_last,
                  version_keep_days, effective_at, created_by, created_at)
             SELECT $1, $2, $3, coalesce(max(revision), 0) + 1, $4, $5, $6, $7, $8, $9, $10
             FROM retention_policies
             WHERE tenant_id = $1 AND node_id IS NOT DISTINCT FROM $3
             RETURNING tenant_id, id, node_id, revision, trash_days, trash_forever,
                       version_keep_last, version_keep_days, effective_at, created_by, created_at",
            new.tenant.as_uuid(),
            new.id.as_uuid(),
            node_of(new.scope),
            to_db(days)?,
            forever,
            to_db(new.rules.version_keep_last)?,
            to_db(new.rules.version_keep_days)?,
            new.effective_at,
            new.created_by.as_str(),
            new.created_at,
        )
        .fetch_one(self.conn())
        .await
        .map_err(policy_err)?;
        Ok(row.into())
    }

    async fn cancel_pending_policy(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<Option<PolicyRevision>, AppError> {
        let row = sqlx::query_as!(
            PolicyRow,
            "UPDATE retention_policies SET cancelled_by = $3, cancelled_at = $4
             WHERE tenant_id = $1 AND node_id IS NOT DISTINCT FROM $2
               AND cancelled_at IS NULL AND effective_at > $4
             RETURNING tenant_id, id, node_id, revision, trash_days, trash_forever,
                       version_keep_last, version_keep_days, effective_at, created_by, created_at",
            tenant.as_uuid(),
            node_of(scope),
            by.as_str(),
            at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row.map(PolicyRevision::from))
    }

    async fn policy(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        at: Timestamp,
    ) -> Result<ScopePolicy, AppError> {
        let rows = sqlx::query_as!(
            PolicyRow,
            "SELECT DISTINCT ON (effective_at > $3)
                    tenant_id, id, node_id, revision, trash_days, trash_forever,
                    version_keep_last, version_keep_days, effective_at, created_by, created_at
             FROM retention_policies
             WHERE tenant_id = $1 AND node_id IS NOT DISTINCT FROM $2 AND cancelled_at IS NULL
             ORDER BY effective_at > $3, revision DESC",
            tenant.as_uuid(),
            node_of(scope),
            at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(by_scope(rows, at).pop().unwrap_or(ScopePolicy {
            scope,
            in_force: None,
            pending: None,
        }))
    }

    async fn policies(
        &mut self,
        tenant: TenantId,
        at: Timestamp,
    ) -> Result<Vec<ScopePolicy>, AppError> {
        let rows = sqlx::query_as!(
            PolicyRow,
            "SELECT DISTINCT ON (node_id, effective_at > $2)
                    tenant_id, id, node_id, revision, trash_days, trash_forever,
                    version_keep_last, version_keep_days, effective_at, created_by, created_at
             FROM retention_policies
             WHERE tenant_id = $1 AND cancelled_at IS NULL
             ORDER BY node_id NULLS FIRST, effective_at > $2, revision DESC",
            tenant.as_uuid(),
            at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(by_scope(rows, at))
    }

    async fn policy_chain(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<ScopedRules>, AppError> {
        // The scopes are the node's path labels (node IDs, hex without dashes) and the tenant;
        // the depth of a label orders them.
        let rows = sqlx::query!(
            r#"SELECT DISTINCT ON (place.depth, p.node_id)
                      p.node_id, p.trash_days, p.trash_forever, p.version_keep_last,
                      p.version_keep_days
               FROM (SELECT NULL::text AS label, 0 AS depth
                     UNION ALL
                     SELECT l.label, l.ord::int4
                     FROM nodes n,
                          unnest(string_to_array(n.path::text, '.')) WITH ORDINALITY AS l (label, ord)
                     WHERE n.tenant_id = $1 AND n.id = $2) AS place
               JOIN retention_policies p
                 ON p.tenant_id = $1
                AND replace(p.node_id::text, '-', '') IS NOT DISTINCT FROM place.label
               WHERE p.cancelled_at IS NULL AND p.effective_at <= $3
               ORDER BY place.depth DESC, p.node_id, p.revision DESC"#,
            tenant.as_uuid(),
            node.as_uuid(),
            at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| ScopedRules {
                scope: scope(r.node_id),
                rules: rules(
                    r.trash_days,
                    r.trash_forever,
                    r.version_keep_last,
                    r.version_keep_days,
                ),
            })
            .filter(|s| !s.rules.is_empty())
            .collect())
    }

    async fn ways_up(
        &mut self,
        tenant: TenantId,
        folders: &[NodeId],
    ) -> Result<Vec<Vec<NodeId>>, AppError> {
        let folders: Vec<Uuid> = folders.iter().map(NodeId::as_uuid).collect();
        let ways = sqlx::query_scalar!(
            r#"SELECT array(SELECT l.label::uuid
                            FROM unnest(string_to_array(path::text, '.'))
                                 WITH ORDINALITY AS l (label, depth)
                            ORDER BY l.depth DESC) AS "way!"
               FROM nodes WHERE tenant_id = $1 AND id = ANY($2)"#,
            tenant.as_uuid(),
            &folders,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let node = |way: Vec<Uuid>| way.into_iter().map(NodeId::from_uuid).collect();
        Ok(ways.into_iter().map(node).collect())
    }
}
