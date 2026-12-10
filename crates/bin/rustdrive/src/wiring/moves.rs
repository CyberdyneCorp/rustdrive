//! Tenant moves (phase 8, decision T16): the catalog, a pool per configured shard, and the
//! move use cases over them, for `rustdrive admin tenant move|move-status|move-abort` and the
//! `tenants.mover` catalog singleton.
//!
//! The rows move through [`PgTenantMover`]: each shard's API pool and a pool on its audit writer
//! credential (`database.shards.<id>.audit_url`, else its `url`). The singleton is built here ([`mover_task`]); the worker does
//! not register it yet, so a move runs in the `admin tenant move` process.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::tenancy::moves::{MoveDeps, MoveSettings, MoverTask, TenantMoves};
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::{MoverShard, PgTenantMover};
use rustdrive_postgres::{Database, DbSettings};
use secrecy::ExposeSecret;

use crate::config::{AuthzBackend, Config, MoveConfig};

/// Connections per shard a move uses: its own statements and the copy's (one at a time).
const SHARD_CONNECTIONS: u32 = 4;
/// How often the `tenants.mover` singleton looks for claimable moves.
#[allow(
    dead_code,
    reason = "registered by the per-shard worker runtime (W2-RUNTIME)"
)]
pub const MOVER_INTERVAL: Duration = Duration::from_secs(5);

/// The move settings of `move.*`. The drain waits for pending relationship outbox entries
/// only when a relay delivers them (`authz.backend = "pyloros"`, [`super::outbox::register`]);
/// otherwise the copy carries them over.
pub fn settings(config: &Config) -> MoveSettings {
    let moves: &MoveConfig = &config.moves;
    MoveSettings {
        max_fenced: Duration::from_secs(moves.max_fenced_seconds),
        drain_timeout: Duration::from_secs(moves.drain_timeout_seconds),
        source_retention: Duration::from_hours(moves.source_retention_hours),
        batch_rows: moves.copy_batch_rows,
        outbox_relay: config.authz.backend == AuthzBackend::Pyloros,
        ..MoveSettings::default()
    }
}

/// The catalog's pool: `database.catalog.url`, else shard `s0`'s database (single-database
/// installations and the shard form without a catalog of its own).
pub fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    let catalog = config.database.catalog_connection();
    let url = if let Some(url) = catalog.url {
        url.expose_secret().to_owned()
    } else {
        let shards = config.database.shard_connections()?;
        let s0 = shards
            .get(&ShardId::single())
            .ok_or_else(|| anyhow!("database.catalog.url is not set and there is no shard s0"))?;
        s0.url.expose_secret().to_owned()
    };
    Ok(CatalogDb::connect_lazy(&DbSettings {
        url,
        max_connections: catalog.max_connections,
    })?)
}

/// A small pool on every configured shard.
pub fn shard_pools(config: &Config) -> anyhow::Result<BTreeMap<ShardId, Database>> {
    let shards = config.database.shard_connections()?;
    anyhow::ensure!(!shards.is_empty(), "database.url is not set");
    shards
        .into_iter()
        .map(|(id, shard)| {
            let db = Database::connect_lazy(&DbSettings {
                url: shard.url.expose_secret().to_owned(),
                max_connections: SHARD_CONNECTIONS,
            })
            .with_context(|| format!("shard {id}"))?;
            Ok((id, db))
        })
        .collect()
}

/// The move use cases over the configured catalog and shards.
pub fn tenant_moves(config: &Config) -> anyhow::Result<TenantMoves> {
    let catalog = catalog(config)?;
    let shards = shard_pools(config)?;
    let mover = Arc::new(tenant_mover(config, &shards)?);
    let ids = Arc::new(UuidV7Ids);
    let deps = MoveDeps {
        directory: Arc::new(PgTenantDirectory::new(&catalog, ids.clone())),
        store: Arc::new(PgMoveStore::new(&catalog)),
        control: Arc::new(PgShardMoveControl::new(shards)),
        mover,
        clock: Arc::new(SystemClock),
        ids,
    };
    Ok(TenantMoves::new(deps, settings(config)))
}

/// The copy over `shards` (their API pools), with a pool on each shard's audit writer
/// credential, and `move.source_retention_hours`.
pub fn tenant_mover(
    config: &Config,
    shards: &BTreeMap<ShardId, Database>,
) -> anyhow::Result<PgTenantMover> {
    let connections = config.database.shard_connections()?;
    let mut movers = BTreeMap::new();
    for (id, db) in shards {
        let conn = connections
            .get(id)
            .ok_or_else(|| anyhow!("shard {id} is not configured"))?;
        let audit = Database::connect_lazy(&DbSettings {
            url: conn.audit_url().to_owned(),
            max_connections: SHARD_CONNECTIONS,
        })
        .with_context(|| format!("shard {id} audit writer"))?;
        let shard = MoverShard {
            api: db.pool().clone(),
            audit: audit.pool().clone(),
        };
        movers.insert(id.clone(), shard);
    }
    let retention = Duration::from_hours(config.moves.source_retention_hours);
    Ok(PgTenantMover::new(movers, retention))
}

/// The `tenants.mover` singleton, to run on the catalog's lock pool
/// (`PgSingletonLock::with_pool(catalog.pool())`), leasing moves as `owner`.
#[allow(
    dead_code,
    reason = "registered by the per-shard worker runtime (W2-RUNTIME)"
)]
pub fn mover_task(moves: &TenantMoves, owner: &str) -> MoverTask {
    MoverTask::new(moves.mover(owner), MOVER_INTERVAL)
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ports::tenant_mover::TenantMover;

    use super::*;

    #[test]
    fn the_settings_follow_move_config() {
        let config = Config {
            moves: MoveConfig {
                max_fenced_seconds: 30,
                drain_timeout_seconds: 7,
                source_retention_hours: 2,
                copy_batch_rows: 500,
                ..MoveConfig::default()
            },
            ..Config::default()
        };
        let settings = settings(&config);
        assert_eq!(settings.max_fenced, Duration::from_secs(30));
        assert_eq!(settings.drain_timeout, Duration::from_secs(7));
        assert_eq!(settings.source_retention, Duration::from_hours(2));
        assert_eq!(settings.batch_rows, 500);
        assert_eq!(settings.retry_after, MoveSettings::default().retry_after);
    }

    #[test]
    fn the_drain_waits_for_the_outbox_only_with_a_relay() {
        let mut config = Config::default();
        assert!(!settings(&config).outbox_relay, "authz.backend = postgres");
        config.authz.backend = AuthzBackend::Pyloros;
        assert!(settings(&config).outbox_relay);
    }

    /// The CLI's moves copy through `PgTenantMover`: a manifest, and a shard each (no
    /// connection until a move runs).
    #[tokio::test]
    async fn moves_copy_through_the_postgres_mover_of_every_shard() {
        let mut config = Config::default();
        for id in ["s0", "s1"] {
            let shard = crate::config::ShardConfig {
                url: Some(secrecy::SecretString::from(
                    "postgres://rd:pw@127.0.0.1:1/rd",
                )),
                ..crate::config::ShardConfig::default()
            };
            config.database.shards.insert(id.into(), shard);
        }
        let pools = shard_pools(&config).unwrap();
        let mover = tenant_mover(&config, &pools).unwrap();
        assert!(mover.tables().iter().any(|t| t == "tenants"));
        let mut unknown = pools.clone();
        let s9 = ShardId::parse("s9").unwrap();
        unknown.insert(s9, pools[&ShardId::single()].clone());
        assert!(
            tenant_mover(&config, &unknown).is_err(),
            "s9 is not configured"
        );
    }
}
