//! What the operator commands read and write on one shard (phase 8, decisions T13, T20, T21):
//! the shard's identity, the tenants it holds, its routing keys, and the cross-shard reports.
//!
//! Queries are checked at run time: these commands also run against databases that are not
//! (yet) migrated, where a compile-time query would not describe the schema.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::shard_reports::ShardReports;
use rustdrive_application::tenancy::reports::{
    AuditState, JobBacklog, QuotaFigures, TenantUsage, UsageSnapshotRow,
};
use rustdrive_domain::shard::{PlacementEpoch, Residency, RouteKey, RoutingKeyKind, ShardId};
use rustdrive_domain::{Level, OrgId, PlanName, PlanStatus, TenantId};
use sqlx::PgPool;
use sqlx::types::time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::db::Database;
use crate::error::db_err;

/// Which shard of which installation a database is (`schema_meta`, migration 1107).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardIdentity {
    /// As stored; compared with the configuration, so it is not parsed.
    pub shard: String,
    pub installation: Uuid,
}

/// A tenant a shard records in `tenant_residency`, with its `tenants` row's organization and
/// object-key prefix (`None` once the departed purge removed that row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantHolding {
    pub tenant: TenantId,
    pub residency: Residency,
    pub epoch: PlacementEpoch,
    pub org: Option<OrgId>,
    pub short_id: Option<String>,
}

/// Which served tenants' snapshots to read: those among `tenants` and of `org`, each when set.
struct SnapshotFilter {
    tenants: Option<Vec<Uuid>>,
    org: Option<String>,
}

/// The residency states whose tenant this shard serves (`fenced`: reads only, while it moves).
const HELD: &str = "SELECT tenant_id FROM tenant_residency WHERE state IN ('active', 'fenced')";

/// One shard's database, as the operator commands see it.
#[derive(Debug, Clone)]
pub struct ShardAdmin {
    pool: PgPool,
}

impl ShardAdmin {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }

    /// The database's identity; `None` before it is claimed or migrated.
    pub async fn identity(&self) -> Result<Option<ShardIdentity>, AppError> {
        let migrated: bool =
            sqlx::query_scalar("SELECT to_regprocedure('rustdrive_shard_identity()') IS NOT NULL")
                .fetch_one(&self.pool)
                .await
                .map_err(db_err)?;
        if !migrated {
            return Ok(None);
        }
        let (shard, installation): (Option<String>, Option<Uuid>) =
            sqlx::query_as("SELECT shard_id, installation_id FROM rustdrive_shard_identity()")
                .fetch_one(&self.pool)
                .await
                .map_err(db_err)?;
        match (shard, installation) {
            (Some(shard), Some(installation)) => Ok(Some(ShardIdentity {
                shard,
                installation,
            })),
            (None, None) => Ok(None),
            _ => Err(AppError::internal(
                "the database holds half a shard identity",
            )),
        }
    }

    /// How many tenants the database holds; 0 for a database without Rustdrive's schema.
    pub async fn tenant_count(&self) -> Result<u64, AppError> {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass('tenants') IS NOT NULL")
            .fetch_one(&self.pool)
            .await
            .map_err(db_err)?;
        if !exists {
            return Ok(0);
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tenants")
            .fetch_one(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(unsigned(count))
    }

    /// Writes the identity once; the same identity again is a no-op, another is a conflict.
    pub async fn claim_identity(
        &self,
        shard: &ShardId,
        installation: Uuid,
    ) -> Result<(), AppError> {
        sqlx::query("SELECT rustdrive_claim_shard_identity($1, $2)")
            .bind(shard.as_str())
            .bind(installation)
            .execute(&self.pool)
            .await
            .map_err(|err| match &err {
                sqlx::Error::Database(db) if db.code().as_deref() == Some("RD002") => {
                    AppError::conflict("the database belongs to another shard")
                }
                _ => db_err(err),
            })?;
        Ok(())
    }

    /// Records every tenant of `tenants` without a residency row as `active` (migration 1105
    /// did this once). Returns how many were added.
    pub async fn backfill_residency(&self) -> Result<u64, AppError> {
        let done = sqlx::query(
            "INSERT INTO tenant_residency (tenant_id, state, epoch)
             SELECT id, 'active', 1 FROM tenants
             ON CONFLICT (tenant_id) DO NOTHING",
        )
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }

    /// Every tenant the shard records, in any residency state.
    pub async fn holdings(&self) -> Result<Vec<TenantHolding>, AppError> {
        type Row = (Uuid, String, i64, Option<String>, Option<String>);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT r.tenant_id, r.state, r.epoch, t.org_id, t.short_id
             FROM tenant_residency r LEFT JOIN tenants t ON t.id = r.tenant_id
             ORDER BY r.tenant_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter()
            .map(|(tenant, state, epoch, org, short_id)| {
                Ok(TenantHolding {
                    tenant: TenantId::from_uuid(tenant),
                    residency: residency(&state)?,
                    epoch: PlacementEpoch(epoch),
                    org: org.map(OrgId::new),
                    short_id,
                })
            })
            .collect()
    }

    /// The live tenant-less keys of the tenants the shard serves: share links not revoked,
    /// file requests not closed, access keys and app passwords, and slugs of sites that are not
    /// unpublished (T7).
    pub async fn routing_keys(&self) -> Result<Vec<RouteKey>, AppError> {
        let sql = format!(
            "SELECT 'share_link', encode(token_hash, 'hex'), tenant_id FROM share_links
             WHERE revoked_at IS NULL AND tenant_id IN ({HELD})
             UNION ALL
             SELECT 'file_request', encode(token_hash, 'hex'), tenant_id FROM file_requests
             WHERE closed_at IS NULL AND tenant_id IN ({HELD})
             UNION ALL
             SELECT 'access_key', key_id, tenant_id FROM access_keys
             WHERE tenant_id IN ({HELD})
             UNION ALL
             SELECT 'site_slug', slug, tenant_id FROM sites
             WHERE state <> 'unpublished' AND tenant_id IN ({HELD})"
        );
        let rows: Vec<(String, String, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(db_err)?;
        rows.into_iter()
            .map(|(kind, key, tenant)| {
                let kind = RoutingKeyKind::parse(&kind)
                    .ok_or_else(|| AppError::internal("unknown routing key kind"))?;
                Ok(RouteKey {
                    kind,
                    key,
                    tenant: TenantId::from_uuid(tenant),
                })
            })
            .collect()
    }

    /// `report usage`: each served tenant's live blobs and bytes.
    pub async fn usage(&self) -> Result<Vec<TenantUsage>, AppError> {
        self.usage_among(None).await
    }

    /// [`Self::usage`] of the served tenants, or of those among `tenants`: the physical
    /// blobs and bytes, and the quota figures (logical bytes, effective limit, plan, level) of
    /// `tenant_usage` and `tenant_quotas`; a tenant without those rows has none.
    async fn usage_among(&self, tenants: Option<Vec<Uuid>>) -> Result<Vec<TenantUsage>, AppError> {
        let rows: Vec<UsageRow> = sqlx::query_as(
            "SELECT t.id, t.org_id, r.state,
                    count(b.id) FILTER (WHERE b.state = 'active'),
                    coalesce(sum(b.size) FILTER (WHERE b.state = 'active'), 0)::bigint,
                    coalesce(q.override_bytes, q.plan_limit_bytes),
                    coalesce(u.logical_bytes, 0), q.plan, q.plan_status,
                    coalesce(u.level, 0::smallint)
             FROM tenant_residency r
             JOIN tenants t ON t.id = r.tenant_id
             LEFT JOIN blobs b ON b.tenant_id = t.id
             LEFT JOIN tenant_usage u ON u.tenant_id = t.id
             LEFT JOIN tenant_quotas q ON q.tenant_id = t.id
             WHERE r.state IN ('active', 'fenced')
               AND ($1::uuid[] IS NULL OR t.id = ANY($1))
             GROUP BY t.id, t.org_id, r.state, q.override_bytes, q.plan_limit_bytes,
                      u.logical_bytes, q.plan, q.plan_status, u.level
             ORDER BY t.org_id",
        )
        .bind(tenants)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter().map(usage_of_row).collect()
    }

    /// `admin usage snapshots`: the daily usage snapshots of the served tenants (of `org`'s
    /// only, with one) from `from` to `to`, by organization then day (quotas Q17).
    pub async fn usage_snapshots(
        &self,
        org: Option<&OrgId>,
        from: Date,
        to: Date,
    ) -> Result<Vec<UsageSnapshotRow>, AppError> {
        let filter = SnapshotFilter {
            tenants: None,
            org: org.map(|o| o.as_str().to_owned()),
        };
        self.snapshots_among(filter, from, to).await
    }

    /// The daily usage snapshots of the served tenants `filter` keeps from `from` to `to`, by
    /// organization then day (quotas Q17).
    async fn snapshots_among(
        &self,
        filter: SnapshotFilter,
        from: Date,
        to: Date,
    ) -> Result<Vec<UsageSnapshotRow>, AppError> {
        let rows: Vec<SnapshotRow> = sqlx::query_as(
            "SELECT s.tenant_id, t.org_id, s.day, s.logical_bytes, s.peak_bytes,
                    s.reserved_bytes, s.physical_bytes, s.versions, s.plan, s.limit_bytes,
                    s.taken_at
             FROM usage_snapshots s
             JOIN tenants t ON t.id = s.tenant_id
             JOIN tenant_residency r ON r.tenant_id = s.tenant_id
             WHERE r.state IN ('active', 'fenced')
               AND ($1::uuid[] IS NULL OR s.tenant_id = ANY($1))
               AND ($4::text IS NULL OR t.org_id = $4)
               AND s.day BETWEEN $2 AND $3
             ORDER BY t.org_id, s.day",
        )
        .bind(filter.tenants)
        .bind(from)
        .bind(to)
        .bind(filter.org)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(snapshot_of_row).collect())
    }

    /// `report jobs`: queued, running and dead jobs of the served tenants, by kind.
    pub async fn job_backlog(&self) -> Result<Vec<JobBacklog>, AppError> {
        let sql = format!(
            "SELECT kind,
                    count(*) FILTER (WHERE state = 'queued'),
                    count(*) FILTER (WHERE state = 'running'),
                    count(*) FILTER (WHERE state = 'dead'),
                    extract(epoch FROM now() - min(run_at)
                        FILTER (WHERE state = 'queued' AND run_at <= now()))::bigint
             FROM jobs
             WHERE state IN ('queued', 'running', 'dead') AND tenant_id IN ({HELD})
             GROUP BY kind
             ORDER BY kind"
        );
        let rows: Vec<(String, i64, i64, i64, Option<i64>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .fetch_all(&self.pool)
                .await
                .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|(kind, queued, running, dead, oldest)| JobBacklog {
                kind,
                queued: unsigned(queued),
                running: unsigned(running),
                dead: unsigned(dead),
                oldest_due_seconds: oldest.map(unsigned),
            })
            .collect())
    }

    /// `report audit`: each served tenant's chain head and its last periodic verification.
    pub async fn audit_states(&self) -> Result<Vec<AuditState>, AppError> {
        self.audit_states_among(None).await
    }

    /// [`Self::audit_states`] of the served tenants, or of those among `tenants`.
    async fn audit_states_among(
        &self,
        tenants: Option<Vec<Uuid>>,
    ) -> Result<Vec<AuditState>, AppError> {
        type Row = (
            Uuid,
            String,
            Option<i64>,
            Option<i64>,
            Option<OffsetDateTime>,
            Option<String>,
            Option<i64>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT t.id, t.org_id,
                    (SELECT max(a.seq) FROM audit_log a WHERE a.tenant_id = t.id),
                    p.verified_seq, p.verified_at, p.status, p.failed_seq, p.failure_reason
             FROM tenant_residency r
             JOIN tenants t ON t.id = r.tenant_id
             LEFT JOIN audit_verify_progress p ON p.tenant_id = t.id
             WHERE r.state IN ('active', 'fenced')
               AND ($1::uuid[] IS NULL OR t.id = ANY($1))
             ORDER BY t.org_id",
        )
        .bind(tenants)
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(
                |(tenant, org, head, verified, at, status, failed, reason)| AuditState {
                    tenant: TenantId::from_uuid(tenant),
                    org: OrgId::new(org),
                    head_seq: head.map(unsigned),
                    verified_seq: verified.map_or(0, unsigned),
                    verified_at: at,
                    status,
                    failed_seq: failed.map(unsigned),
                    failure_reason: reason,
                },
            )
            .collect())
    }
}

/// The operator API's view of the shard (tui-console K13): the same reports, read through the
/// application port.
#[async_trait]
impl ShardReports for ShardAdmin {
    async fn usage(&self) -> Result<Vec<TenantUsage>, AppError> {
        self.usage_among(None).await
    }

    async fn usage_of(&self, tenants: &[TenantId]) -> Result<Vec<TenantUsage>, AppError> {
        self.usage_among(Some(uuids(tenants))).await
    }

    async fn job_backlog(&self) -> Result<Vec<JobBacklog>, AppError> {
        ShardAdmin::job_backlog(self).await
    }

    async fn audit_states(&self) -> Result<Vec<AuditState>, AppError> {
        self.audit_states_among(None).await
    }

    async fn audit_states_of(&self, tenants: &[TenantId]) -> Result<Vec<AuditState>, AppError> {
        self.audit_states_among(Some(uuids(tenants))).await
    }

    async fn usage_snapshots_of(
        &self,
        tenants: &[TenantId],
        from: Date,
        to: Date,
    ) -> Result<Vec<UsageSnapshotRow>, AppError> {
        let filter = SnapshotFilter {
            tenants: Some(uuids(tenants)),
            org: None,
        };
        self.snapshots_among(filter, from, to).await
    }
}

/// A `report usage` row: tenant, organization, residency, live blobs and their bytes, the
/// effective limit, logical bytes, plan, plan status and level.
type UsageRow = (
    Uuid,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    i64,
    Option<String>,
    Option<String>,
    i16,
);

fn usage_of_row(row: UsageRow) -> Result<TenantUsage, AppError> {
    let (tenant, org, state, blobs, bytes, limit, logical, plan, status, level) = row;
    Ok(TenantUsage {
        tenant: TenantId::from_uuid(tenant),
        org: OrgId::new(org),
        residency: residency(&state)?,
        blobs: unsigned(blobs),
        bytes: unsigned(bytes),
        quota_bytes: limit.map(unsigned),
        quota: QuotaFigures {
            logical_bytes: unsigned(logical),
            plan: plan.and_then(|p| PlanName::parse(&p).ok()),
            plan_status: status.as_deref().and_then(PlanStatus::parse),
            level: Level::from_percent(u8::try_from(level).unwrap_or(0)),
        },
    })
}

/// A `usage_snapshots` row with the tenant's organization.
type SnapshotRow = (
    Uuid,
    String,
    Date,
    i64,
    i64,
    i64,
    i64,
    i64,
    Option<String>,
    Option<i64>,
    OffsetDateTime,
);

fn snapshot_of_row(row: SnapshotRow) -> UsageSnapshotRow {
    let (tenant, org, day, logical, peak, reserved, physical, versions, plan, limit, at) = row;
    UsageSnapshotRow {
        tenant: TenantId::from_uuid(tenant),
        org: OrgId::new(org),
        day,
        logical_bytes: unsigned(logical),
        peak_bytes: unsigned(peak),
        reserved_bytes: unsigned(reserved),
        physical_bytes: unsigned(physical),
        versions: unsigned(versions),
        plan: plan.and_then(|p| PlanName::parse(&p).ok()),
        limit_bytes: limit.map(unsigned),
        taken_at: at,
    }
}

fn uuids(tenants: &[TenantId]) -> Vec<Uuid> {
    tenants.iter().map(TenantId::as_uuid).collect()
}

fn residency(state: &str) -> Result<Residency, AppError> {
    Residency::parse(state).ok_or_else(|| AppError::internal("unknown residency state"))
}

/// Counts and sizes the schema keeps non-negative.
fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}
