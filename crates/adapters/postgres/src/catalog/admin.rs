//! What the operator commands read and write in the catalog (phase 8, decisions T20, T21): the
//! installation ID, shard counts, every placement and routing key, move history, and applying
//! a rebuild derived from the shards.
//!
//! The request paths never call this: they go through [`super::PgTenantDirectory`].

use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, RoutingKeyKind, Shard, ShardId,
};
use rustdrive_domain::{OrgId, TenantId};
use sqlx::types::time::OffsetDateTime;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::CatalogDb;
use crate::error::db_err;

/// Rows per statement when a rebuild writes placements and routing keys.
const BATCH: usize = 1000;

/// A routing key and the tenant it resolves to (T7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteKey {
    pub kind: RoutingKeyKind,
    pub key: String,
    pub tenant: TenantId,
}

/// One recorded tenant move (T16), for `tenant show`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRecord {
    pub id: Uuid,
    pub from: String,
    pub to: String,
    pub step: String,
    pub started_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
    pub error: Option<String>,
}

/// What a rebuild writes: placements are upserted by tenant, routing keys by key; routing keys
/// no shard holds are deleted once older than `keep_reservations` (a younger one may be a
/// reservation whose shard commit is still in flight, T7).
#[derive(Debug, Clone, Default)]
pub struct CatalogRebuild {
    pub placements: Vec<Placement>,
    pub routes: Vec<RouteKey>,
    pub keep_reservations: Duration,
}

/// What a rebuild changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    pub placements: u64,
    pub routes: u64,
    pub routes_removed: u64,
}

/// The catalog, as the operator commands see it.
#[derive(Debug, Clone)]
pub struct CatalogAdmin {
    pool: PgPool,
}

impl CatalogAdmin {
    pub fn new(catalog: &CatalogDb) -> Self {
        Self {
            pool: catalog.pool().clone(),
        }
    }

    /// The installation's ID (`catalog_meta`); `None` until `catalog init`.
    pub async fn installation_id(&self) -> Result<Option<Uuid>, AppError> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM catalog_meta WHERE key = 'installation_id'")
                .fetch_optional(&self.pool)
                .await
                .map_err(db_err)?;
        value
            .map(|v| Uuid::parse_str(&v).map_err(|_| AppError::internal("invalid installation ID")))
            .transpose()
    }

    /// Stores `proposed` as the installation's ID unless one is stored; returns the stored one.
    pub async fn adopt_installation_id(&self, proposed: Uuid) -> Result<Uuid, AppError> {
        sqlx::query(
            "INSERT INTO catalog_meta (key, value) VALUES ('installation_id', $1)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(proposed.to_string())
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        self.installation_id()
            .await?
            .ok_or_else(|| AppError::internal("the installation ID vanished"))
    }

    /// Registers `shard` unless it is registered; returns whether it was added.
    pub async fn add_shard_if_missing(&self, shard: &Shard) -> Result<bool, AppError> {
        let weight = i32::try_from(shard.weight)
            .map_err(|_| AppError::invalid("a shard weight is at most 1000000"))?;
        let done = sqlx::query(
            "INSERT INTO shards (id, state, accepts_tenants, weight) VALUES ($1, $2, $3, $4)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(shard.id.as_str())
        .bind(shard.state.as_str())
        .bind(shard.accepts_tenants)
        .bind(weight)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// Placements per shard; shards without any are left out.
    pub async fn tenant_counts(&self) -> Result<Vec<(String, u64)>, AppError> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT shard_id, count(*) FROM tenant_placements GROUP BY shard_id ORDER BY shard_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|(shard, n)| (shard, u64::try_from(n).unwrap_or(0)))
            .collect())
    }

    /// Every placement, by organization.
    pub async fn placements(&self) -> Result<Vec<Placement>, AppError> {
        type Row = (Uuid, String, String, String, i64, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT tenant_id, org_id, short_id, shard_id, epoch, state
             FROM tenant_placements ORDER BY org_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter()
            .map(|(tenant, org, short_id, shard, epoch, state)| {
                let corrupt = || AppError::internal(format!("invalid placement of {tenant}"));
                Ok(Placement {
                    tenant: TenantId::from_uuid(tenant),
                    org: OrgId::new(org),
                    short_id,
                    shard: ShardId::parse(&shard).map_err(|_| corrupt())?,
                    epoch: PlacementEpoch(epoch),
                    state: PlacementState::parse(&state).ok_or_else(corrupt)?,
                })
            })
            .collect()
    }

    /// Every routing key, by kind and key.
    pub async fn routes(&self) -> Result<Vec<RouteKey>, AppError> {
        let rows: Vec<(String, String, Uuid)> =
            sqlx::query_as("SELECT kind, key, tenant_id FROM routing_keys ORDER BY kind, key")
                .fetch_all(&self.pool)
                .await
                .map_err(db_err)?;
        rows.into_iter()
            .map(|(kind, key, tenant)| {
                Ok(RouteKey {
                    kind: RoutingKeyKind::parse(&kind)
                        .ok_or_else(|| AppError::internal("unknown routing key kind"))?,
                    key,
                    tenant: TenantId::from_uuid(tenant),
                })
            })
            .collect()
    }

    /// The tenant's moves, newest first.
    pub async fn moves_of(&self, tenant: TenantId) -> Result<Vec<MoveRecord>, AppError> {
        type Row = (
            Uuid,
            String,
            String,
            String,
            OffsetDateTime,
            Option<OffsetDateTime>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, from_shard, to_shard, step, started_at, finished_at, error
             FROM tenant_moves WHERE tenant_id = $1 ORDER BY started_at DESC",
        )
        .bind(tenant.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, from, to, step, started_at, finished_at, error)| MoveRecord {
                    id,
                    from,
                    to,
                    step,
                    started_at,
                    finished_at,
                    error,
                },
            )
            .collect())
    }

    /// Writes `rebuild` in one transaction: every change commits together or not at all.
    pub async fn apply(&self, rebuild: &CatalogRebuild) -> Result<Applied, AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        let mut applied = Applied::default();
        for batch in rebuild.placements.chunks(BATCH) {
            applied.placements += upsert_placements(&mut tx, batch).await?;
        }
        for batch in rebuild.routes.chunks(BATCH) {
            applied.routes += upsert_routes(&mut tx, batch).await?;
        }
        applied.routes_removed =
            remove_stale_routes(&mut tx, &rebuild.routes, rebuild.keep_reservations).await?;
        tx.commit().await.map_err(db_err)?;
        Ok(applied)
    }

    /// Copies the shard registry of `source` (another catalog) into this one, overwriting state,
    /// intake and weight. Returns how many shards were copied.
    pub async fn copy_shards_from(&self, source: &CatalogDb) -> Result<u64, AppError> {
        let rows = rows_as_json(source, "shards").await?;
        let done = sqlx::query(
            "INSERT INTO shards SELECT * FROM json_populate_recordset(NULL::shards, $1)
             ON CONFLICT (id) DO UPDATE SET state = EXCLUDED.state,
                 accepts_tenants = EXCLUDED.accepts_tenants, weight = EXCLUDED.weight",
        )
        .bind(rows)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }

    /// Copies the move history of `source` (another catalog) for tenants this catalog places.
    /// Returns how many moves were added.
    pub async fn copy_moves_from(&self, source: &CatalogDb) -> Result<u64, AppError> {
        let rows = rows_as_json(source, "tenant_moves").await?;
        let done = sqlx::query(
            "INSERT INTO tenant_moves
             SELECT m.* FROM json_populate_recordset(NULL::tenant_moves, $1) m
             WHERE m.tenant_id IN (SELECT tenant_id FROM tenant_placements)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(rows)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }
}

/// Every row of `table` (a catalog table name, never input) of `source` as a JSON array.
async fn rows_as_json(
    source: &CatalogDb,
    table: &'static str,
) -> Result<serde_json::Value, AppError> {
    let sql = format!("SELECT coalesce(json_agg(t), '[]'::json) FROM {table} t");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(source.pool())
        .await
        .map_err(db_err)
}

/// Inserts new placements and updates the shard, epoch and state of known ones; a placement
/// that does not change is not touched, so it sends no notification.
async fn upsert_placements(
    tx: &mut Transaction<'_, Postgres>,
    batch: &[Placement],
) -> Result<u64, AppError> {
    let tenants: Vec<Uuid> = batch.iter().map(|p| p.tenant.as_uuid()).collect();
    let orgs: Vec<&str> = batch.iter().map(|p| p.org.as_str()).collect();
    let short_ids: Vec<&str> = batch.iter().map(|p| p.short_id.as_str()).collect();
    let shards: Vec<&str> = batch.iter().map(|p| p.shard.as_str()).collect();
    let epochs: Vec<i64> = batch.iter().map(|p| p.epoch.0).collect();
    let states: Vec<&str> = batch.iter().map(|p| p.state.as_str()).collect();
    let done = sqlx::query(
        "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, epoch, state)
         SELECT * FROM unnest($1::uuid[], $2::text[], $3::text[], $4::text[], $5::bigint[],
                              $6::text[])
         ON CONFLICT (tenant_id) DO UPDATE
         SET shard_id = EXCLUDED.shard_id, epoch = EXCLUDED.epoch, state = EXCLUDED.state,
             moved_at = CASE WHEN tenant_placements.shard_id <> EXCLUDED.shard_id
                             THEN now() ELSE tenant_placements.moved_at END,
             updated_at = now()
         WHERE (tenant_placements.shard_id, tenant_placements.epoch, tenant_placements.state)
               IS DISTINCT FROM (EXCLUDED.shard_id, EXCLUDED.epoch, EXCLUDED.state)",
    )
    .bind(tenants)
    .bind(orgs)
    .bind(short_ids)
    .bind(shards)
    .bind(epochs)
    .bind(states)
    .execute(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(done.rows_affected())
}

/// Inserts new routing keys and points known ones at their tenant.
async fn upsert_routes(
    tx: &mut Transaction<'_, Postgres>,
    batch: &[RouteKey],
) -> Result<u64, AppError> {
    let (kinds, keys, tenants) = route_columns(batch);
    let done = sqlx::query(
        "INSERT INTO routing_keys (kind, key, tenant_id)
         SELECT * FROM unnest($1::text[], $2::text[], $3::uuid[])
         ON CONFLICT (kind, key) DO UPDATE SET tenant_id = EXCLUDED.tenant_id
         WHERE routing_keys.tenant_id <> EXCLUDED.tenant_id",
    )
    .bind(kinds)
    .bind(keys)
    .bind(tenants)
    .execute(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(done.rows_affected())
}

/// Deletes routing keys not in `held` and older than `keep`.
async fn remove_stale_routes(
    tx: &mut Transaction<'_, Postgres>,
    held: &[RouteKey],
    keep: Duration,
) -> Result<u64, AppError> {
    let (kinds, keys, _) = route_columns(held);
    let done = sqlx::query(
        "DELETE FROM routing_keys r
         WHERE r.created_at < now() - make_interval(secs => $3)
           AND NOT EXISTS (SELECT 1 FROM unnest($1::text[], $2::text[]) AS h(kind, key)
                           WHERE h.kind = r.kind AND h.key = r.key)",
    )
    .bind(kinds)
    .bind(keys)
    .bind(keep.as_secs_f64())
    .execute(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(done.rows_affected())
}

fn route_columns(routes: &[RouteKey]) -> (Vec<&'static str>, Vec<&str>, Vec<Uuid>) {
    let kinds = routes.iter().map(|r| r.kind.as_str()).collect();
    let keys = routes.iter().map(|r| r.key.as_str()).collect();
    let tenants = routes.iter().map(|r| r.tenant.as_uuid()).collect();
    (kinds, keys, tenants)
}
