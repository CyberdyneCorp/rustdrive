//! The shard registry.

use rustdrive_application::AppError;
use rustdrive_domain::shard::{PlacementPolicy, Shard, ShardId, ShardState, least_tenants};
use sqlx::PgPool;

use crate::error::db_err;

#[derive(sqlx::FromRow)]
struct ShardRow {
    id: String,
    state: String,
    accepts_tenants: bool,
    weight: i32,
}

impl TryFrom<ShardRow> for Shard {
    type Error = AppError;

    fn try_from(row: ShardRow) -> Result<Self, AppError> {
        let corrupt =
            || AppError::internal(format!("the catalog holds an invalid shard {:?}", row.id));
        Ok(Self {
            id: ShardId::parse(&row.id).map_err(|_| corrupt())?,
            state: ShardState::parse(&row.state).ok_or_else(corrupt)?,
            accepts_tenants: row.accepts_tenants,
            weight: u32::try_from(row.weight).map_err(|_| corrupt())?,
        })
    }
}

pub(super) async fn list(pool: &PgPool) -> Result<Vec<Shard>, AppError> {
    let rows: Vec<ShardRow> =
        sqlx::query_as("SELECT id, state, accepts_tenants, weight FROM shards ORDER BY id")
            .fetch_all(pool)
            .await
            .map_err(db_err)?;
    rows.into_iter().map(Shard::try_from).collect()
}

pub(super) async fn register(pool: &PgPool, shard: &Shard) -> Result<(), AppError> {
    let weight = i32::try_from(shard.weight)
        .map_err(|_| AppError::invalid("a shard weight is at most 1000000"))?;
    sqlx::query(
        "INSERT INTO shards (id, state, accepts_tenants, weight) VALUES ($1, $2, $3, $4)
         ON CONFLICT (id) DO UPDATE
         SET state = EXCLUDED.state, accepts_tenants = EXCLUDED.accepts_tenants,
             weight = EXCLUDED.weight",
    )
    .bind(shard.id.as_str())
    .bind(shard.state.as_str())
    .bind(shard.accepts_tenants)
    .bind(weight)
    .execute(pool)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// The shard `policy` puts a new tenant on; 503 `unavailable` when there is none.
pub(super) async fn pick(pool: &PgPool, policy: &PlacementPolicy) -> Result<ShardId, AppError> {
    let shards = list(pool).await?;
    let picked = match policy {
        PlacementPolicy::Shard(id) => shards
            .iter()
            .find(|s| &s.id == id && s.state == ShardState::Active)
            .map(|s| s.id.clone()),
        PlacementPolicy::LeastTenants => {
            let counts = tenant_counts(pool).await?;
            let count_of = |id: &ShardId| counts.iter().find(|(s, _)| s == id).map_or(0, |c| c.1);
            least_tenants(shards.iter().map(|s| (s, count_of(&s.id)))).cloned()
        }
    };
    picked.ok_or_else(|| AppError::unavailable("no shard accepts new tenants"))
}

/// Placements per shard; shards without any are left out.
async fn tenant_counts(pool: &PgPool) -> Result<Vec<(ShardId, u64)>, AppError> {
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT shard_id, count(*) FROM tenant_placements GROUP BY shard_id")
            .fetch_all(pool)
            .await
            .map_err(db_err)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, n)| Some((ShardId::parse(&id).ok()?, u64::try_from(n).ok()?)))
        .collect())
}
