//! What the operator commands read and write in the catalog (phase 8, decisions T20, T21): the
//! installation ID, shard counts, every placement and routing key, move history, and applying
//! a rebuild derived from the shards.
//!
//! The request paths never call this: they go through [`super::PgTenantDirectory`].

use std::collections::BTreeSet;
use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, RouteKey, RoutingKeyKind, Shard, ShardId,
};
use rustdrive_domain::{OrgId, TenantId};
use sqlx::types::time::OffsetDateTime;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::CatalogDb;
use crate::error::db_err;

/// Rows per statement when a rebuild writes placements and routing keys.
const BATCH: usize = 1000;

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

/// A placement a rebuild writes, and the catalog's placement of the tenant when the rebuild
/// read it (`None`: it had none). The write happens only if the catalog still holds `seen`, so
/// a move's cut-over or a provisioning request between the read and the write is never undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementChange {
    pub want: Placement,
    pub seen: Option<Placement>,
}

/// What a rebuild writes: changed placements, the routing keys of the tenants it derived keys
/// for (`placed`), and the removal of those tenants' keys that no shard holds once they are
/// older than `keep_reservations` (a younger one may be a reservation whose shard commit is
/// still in flight, T7). Keys of any other tenant are never removed.
#[derive(Debug, Clone, Default)]
pub struct CatalogRebuild {
    pub placements: Vec<PlacementChange>,
    pub routes: Vec<RouteKey>,
    pub placed: Vec<TenantId>,
    pub keep_reservations: Duration,
}

/// What a rebuild changed, and the tenants whose placement changed under it (left as they are,
/// with their routing keys).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Applied {
    pub placements: u64,
    pub skipped: Vec<TenantId>,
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

    /// How many tenant moves are not finished.
    pub async fn unfinished_moves(&self) -> Result<u64, AppError> {
        let n: i64 =
            sqlx::query_scalar("SELECT count(*) FROM tenant_moves WHERE finished_at IS NULL")
                .fetch_one(&self.pool)
                .await
                .map_err(db_err)?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// The routing keys reserved less than `within` ago.
    pub async fn recent_routes(&self, within: Duration) -> Result<Vec<RouteKey>, AppError> {
        let rows: Vec<(String, String, Uuid)> = sqlx::query_as(
            "SELECT kind, key, tenant_id FROM routing_keys
             WHERE created_at >= now() - make_interval(secs => $1) ORDER BY kind, key",
        )
        .bind(within.as_secs_f64())
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter().map(route_key).collect()
    }

    /// Every routing key, by kind and key.
    pub async fn routes(&self) -> Result<Vec<RouteKey>, AppError> {
        let rows: Vec<(String, String, Uuid)> =
            sqlx::query_as("SELECT kind, key, tenant_id FROM routing_keys ORDER BY kind, key")
                .fetch_all(&self.pool)
                .await
                .map_err(db_err)?;
        rows.into_iter().map(route_key).collect()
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
    ///
    /// Refuses (`conflict`) while a tenant move is unfinished, and holds moves back until it
    /// commits. A placement that changed since the rebuild read it is skipped with its routing
    /// keys and reported in [`Applied::skipped`].
    pub async fn apply(&self, rebuild: &CatalogRebuild) -> Result<Applied, AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        hold_moves_back(&mut tx).await?;
        let mut written = BTreeSet::new();
        for batch in rebuild.placements.chunks(BATCH) {
            written.extend(update_seen_placements(&mut tx, batch).await?);
            written.extend(insert_new_placements(&mut tx, batch).await?);
        }
        let skipped: BTreeSet<TenantId> = rebuild
            .placements
            .iter()
            .map(|c| c.want.tenant)
            .filter(|t| !written.contains(t))
            .collect();
        let routes: Vec<RouteKey> = rebuild
            .routes
            .iter()
            .filter(|r| !skipped.contains(&r.tenant))
            .cloned()
            .collect();
        let placed: Vec<Uuid> = rebuild
            .placed
            .iter()
            .filter(|t| !skipped.contains(t))
            .map(TenantId::as_uuid)
            .collect();
        let mut applied = Applied {
            placements: u64::try_from(written.len()).unwrap_or(u64::MAX),
            skipped: skipped.into_iter().collect(),
            ..Applied::default()
        };
        for batch in routes.chunks(BATCH) {
            applied.routes += upsert_routes(&mut tx, batch).await?;
        }
        applied.routes_removed =
            remove_stale_routes(&mut tx, &routes, &placed, rebuild.keep_reservations).await?;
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

/// Refuses while a tenant move is unfinished; then, until the transaction ends, no move starts
/// or takes a step (`SHARE` conflicts with every write to `tenant_moves`).
async fn hold_moves_back(tx: &mut Transaction<'_, Postgres>) -> Result<(), AppError> {
    sqlx::query("LOCK TABLE tenant_moves IN SHARE MODE")
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
    let unfinished: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tenant_moves WHERE finished_at IS NULL")
            .fetch_one(&mut **tx)
            .await
            .map_err(db_err)?;
    if unfinished > 0 {
        return Err(AppError::conflict(format!(
            "{unfinished} tenant moves are unfinished: rebuild once they are done or aborted"
        )));
    }
    Ok(())
}

/// Updates the shard, epoch and state of placements the catalog still holds as `seen`.
/// Returns the tenants written.
async fn update_seen_placements(
    tx: &mut Transaction<'_, Postgres>,
    batch: &[PlacementChange],
) -> Result<Vec<TenantId>, AppError> {
    let known: Vec<(&Placement, &Placement)> = batch
        .iter()
        .filter_map(|c| Some((&c.want, c.seen.as_ref()?)))
        .collect();
    if known.is_empty() {
        return Ok(Vec::new());
    }
    let tenants: Vec<Uuid> = known.iter().map(|(w, _)| w.tenant.as_uuid()).collect();
    let shards: Vec<&str> = known.iter().map(|(w, _)| w.shard.as_str()).collect();
    let epochs: Vec<i64> = known.iter().map(|(w, _)| w.epoch.0).collect();
    let states: Vec<&str> = known.iter().map(|(w, _)| w.state.as_str()).collect();
    let seen_shards: Vec<&str> = known.iter().map(|(_, s)| s.shard.as_str()).collect();
    let seen_epochs: Vec<i64> = known.iter().map(|(_, s)| s.epoch.0).collect();
    let seen_states: Vec<&str> = known.iter().map(|(_, s)| s.state.as_str()).collect();
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE tenant_placements p
         SET shard_id = w.shard, epoch = w.epoch, state = w.state,
             moved_at = CASE WHEN p.shard_id <> w.shard THEN now() ELSE p.moved_at END,
             updated_at = now()
         FROM unnest($1::uuid[], $2::text[], $3::bigint[], $4::text[], $5::text[],
                     $6::bigint[], $7::text[])
              AS w(tenant, shard, epoch, state, seen_shard, seen_epoch, seen_state)
         WHERE p.tenant_id = w.tenant
           AND (p.shard_id, p.epoch, p.state) = (w.seen_shard, w.seen_epoch, w.seen_state)
         RETURNING p.tenant_id",
    )
    .bind(tenants)
    .bind(shards)
    .bind(epochs)
    .bind(states)
    .bind(seen_shards)
    .bind(seen_epochs)
    .bind(seen_states)
    .fetch_all(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(rows.into_iter().map(TenantId::from_uuid).collect())
}

/// Inserts the placements of tenants the catalog had none for, unless one appeared (or its
/// organization or prefix was taken) since. Returns the tenants written.
async fn insert_new_placements(
    tx: &mut Transaction<'_, Postgres>,
    batch: &[PlacementChange],
) -> Result<Vec<TenantId>, AppError> {
    let new: Vec<&Placement> = batch
        .iter()
        .filter(|c| c.seen.is_none())
        .map(|c| &c.want)
        .collect();
    if new.is_empty() {
        return Ok(Vec::new());
    }
    let tenants: Vec<Uuid> = new.iter().map(|p| p.tenant.as_uuid()).collect();
    let orgs: Vec<&str> = new.iter().map(|p| p.org.as_str()).collect();
    let short_ids: Vec<&str> = new.iter().map(|p| p.short_id.as_str()).collect();
    let shards: Vec<&str> = new.iter().map(|p| p.shard.as_str()).collect();
    let epochs: Vec<i64> = new.iter().map(|p| p.epoch.0).collect();
    let states: Vec<&str> = new.iter().map(|p| p.state.as_str()).collect();
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, epoch, state)
         SELECT * FROM unnest($1::uuid[], $2::text[], $3::text[], $4::text[], $5::bigint[],
                              $6::text[])
         ON CONFLICT DO NOTHING
         RETURNING tenant_id",
    )
    .bind(tenants)
    .bind(orgs)
    .bind(short_ids)
    .bind(shards)
    .bind(epochs)
    .bind(states)
    .fetch_all(&mut **tx)
    .await
    .map_err(db_err)?;
    Ok(rows.into_iter().map(TenantId::from_uuid).collect())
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

/// Deletes the routing keys of `tenants` that are not in `held` and older than `keep`.
async fn remove_stale_routes(
    tx: &mut Transaction<'_, Postgres>,
    held: &[RouteKey],
    tenants: &[Uuid],
    keep: Duration,
) -> Result<u64, AppError> {
    let (kinds, keys, _) = route_columns(held);
    let done = sqlx::query(
        "DELETE FROM routing_keys r
         WHERE r.tenant_id = ANY($4::uuid[])
           AND r.created_at < now() - make_interval(secs => $3)
           AND NOT EXISTS (SELECT 1 FROM unnest($1::text[], $2::text[]) AS h(kind, key)
                           WHERE h.kind = r.kind AND h.key = r.key)",
    )
    .bind(kinds)
    .bind(keys)
    .bind(keep.as_secs_f64())
    .bind(tenants)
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

fn route_key((kind, key, tenant): (String, String, Uuid)) -> Result<RouteKey, AppError> {
    Ok(RouteKey {
        kind: RoutingKeyKind::parse(&kind)
            .ok_or_else(|| AppError::internal("unknown routing key kind"))?,
        key,
        tenant: TenantId::from_uuid(tenant),
    })
}
