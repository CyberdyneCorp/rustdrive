//! Placements: where each tenant lives, and provisioning (decision T8).
//!
//! `provision` relies on the catalog's two unique keys: `org_id` decides "first request wins"
//! across every node (`ON CONFLICT (org_id) DO NOTHING`, then read the winner), and `short_id`
//! makes a colliding object-key prefix fail the insert, which is retried with a fresh tenant ID.

use rustdrive_application::AppError;
use rustdrive_application::ports::IdGen;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementPolicy, PlacementState, ShardId, short_id_for,
};
use rustdrive_domain::{OrgId, TenantId};
use sqlx::PgPool;
use uuid::Uuid;

use super::shards;
use crate::error::db_err;

/// How many fresh tenant IDs `provision` tries before giving up on `short_id` collisions.
const PROVISION_ATTEMPTS: usize = 8;

/// Constraints a retry with a fresh tenant ID gets past.
const RETRIED_CONSTRAINTS: [&str; 2] = ["tenant_placements_short_id_key", "tenant_placements_pkey"];

#[derive(sqlx::FromRow)]
struct PlacementRow {
    tenant_id: Uuid,
    org_id: String,
    short_id: String,
    shard_id: String,
    epoch: i64,
    state: String,
}

impl TryFrom<PlacementRow> for Placement {
    type Error = AppError;

    fn try_from(row: PlacementRow) -> Result<Self, AppError> {
        let corrupt = || {
            AppError::internal(format!(
                "the catalog holds an invalid placement for tenant {}",
                row.tenant_id
            ))
        };
        Ok(Self {
            tenant: TenantId::from_uuid(row.tenant_id),
            org: OrgId::new(row.org_id.clone()),
            short_id: row.short_id.clone(),
            shard: ShardId::parse(&row.shard_id).map_err(|_| corrupt())?,
            epoch: PlacementEpoch(row.epoch),
            state: PlacementState::parse(&row.state).ok_or_else(corrupt)?,
        })
    }
}

fn placement(row: Option<PlacementRow>) -> Result<Option<Placement>, AppError> {
    row.map(Placement::try_from).transpose()
}

pub(super) async fn by_tenant(
    pool: &PgPool,
    tenant: TenantId,
) -> Result<Option<Placement>, AppError> {
    let row = sqlx::query_as(
        "SELECT tenant_id, org_id, short_id, shard_id, epoch, state
         FROM tenant_placements WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .fetch_optional(pool)
    .await
    .map_err(db_err)?;
    placement(row)
}

pub(super) async fn by_org(pool: &PgPool, org: &OrgId) -> Result<Option<Placement>, AppError> {
    let row = sqlx::query_as(
        "SELECT tenant_id, org_id, short_id, shard_id, epoch, state
         FROM tenant_placements WHERE org_id = $1",
    )
    .bind(org.as_str())
    .fetch_optional(pool)
    .await
    .map_err(db_err)?;
    placement(row)
}

pub(super) async fn provision(
    pool: &PgPool,
    ids: &dyn IdGen,
    org: &OrgId,
    policy: &PlacementPolicy,
) -> Result<Placement, AppError> {
    if let Some(existing) = by_org(pool, org).await? {
        return Ok(existing);
    }
    let shard = shards::pick(pool, policy).await?;
    for _ in 0..PROVISION_ATTEMPTS {
        let tenant = TenantId::from_uuid(ids.next());
        match insert(pool, tenant, org, &shard).await {
            Ok(Some(created)) => return Placement::try_from(created),
            // Another request placed the organization first: its placement wins.
            Ok(None) => {
                return by_org(pool, org).await?.ok_or_else(|| {
                    AppError::internal("the concurrently created placement vanished")
                });
            }
            Err(err) if is_retried_collision(&err) => {}
            Err(err) => return Err(db_err(err)),
        }
    }
    Err(AppError::internal(
        "no free short_id after several attempts",
    ))
}

/// Marks a `provisioning` placement `active`; any other state is left as it is.
pub(super) async fn activate(pool: &PgPool, tenant: TenantId) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE tenant_placements SET state = 'active', updated_at = now()
         WHERE tenant_id = $1 AND state = 'provisioning'",
    )
    .bind(tenant.as_uuid())
    .execute(pool)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// Inserts a `provisioning` placement, or nothing if the organization already has one.
async fn insert(
    pool: &PgPool,
    tenant: TenantId,
    org: &OrgId,
    shard: &ShardId,
) -> Result<Option<PlacementRow>, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (org_id) DO NOTHING
         RETURNING tenant_id, org_id, short_id, shard_id, epoch, state",
    )
    .bind(tenant.as_uuid())
    .bind(org.as_str())
    .bind(short_id_for(tenant))
    .bind(shard.as_str())
    .fetch_optional(pool)
    .await
}

fn is_retried_collision(err: &sqlx::Error) -> bool {
    let sqlx::Error::Database(db) = err else {
        return false;
    };
    db.code().as_deref() == Some("23505")
        && db
            .constraint()
            .is_some_and(|name| RETRIED_CONSTRAINTS.contains(&name))
}
