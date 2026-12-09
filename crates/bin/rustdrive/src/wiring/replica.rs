//! Read replicas and consistency tokens (phase 7, decision S7; docs/ops/scaling.md), one
//! optional replica per shard (phase 8, T14).
//!
//! With `database.replica_url` (or `database.shards.<id>.replica_url`) set, that shard's
//! database gets a replica pool, so listings and metadata reads of its tenants may run on the
//! replica, and the api role mounts the `X-Rustdrive-Consistency` layer. Unset, neither
//! happens: every read runs on the primary and no token is sent.
//!
//! Tokens are WAL positions of one database. Until they name the tenant's placement (W2-TOKENS,
//! T10) the layer is mounted only while at most one served shard has a replica: a token of
//! another shard is harmless on a shard without one (its reads go to the primary), but would
//! be compared with the wrong WAL on a second replica. With several, every read runs on the
//! primary.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::WalPositions;
use rustdrive_postgres::{Database, DbSettings, PgWalPositions, ReplicaPool};
use secrecy::ExposeSecret;

use super::postgres::NodeShards;
use crate::config::ShardConnection;

/// The database with its replica pool, when the served shard has a replica
/// (`database.replica_url`, or `database.shards.<id>.replica_url`). The pool is lazy: a
/// replica that is down sends reads to the primary.
pub fn attach(db: Database, shard: &ShardConnection) -> anyhow::Result<Database> {
    let Some(url) = &shard.replica_url else {
        return Ok(db);
    };
    let settings = DbSettings {
        url: url.expose_secret().to_owned(),
        max_connections: shard.max_connections,
    };
    let max_wait = Duration::from_millis(shard.replica_max_wait_ms);
    Ok(db.with_replica(ReplicaPool::connect_lazy(&settings, max_wait)?))
}

/// The source of `X-Rustdrive-Consistency` tokens for the api role's layer: the positions of
/// the one served shard with a replica (module docs).
pub fn wal_positions(shards: &NodeShards) -> Option<Arc<dyn WalPositions>> {
    let mut replicated = shards.shards().iter().filter(|s| s.db.replica().is_some());
    let first = replicated.next()?;
    if replicated.next().is_some() {
        tracing::warn!(
            "more than one shard has a replica: reads run on the primaries until consistency \
             tokens name the shard"
        );
        return None;
    }
    Some(Arc::new(PgWalPositions::new(&first.db)))
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;
    use crate::config::Config;
    use crate::config::ShardConfig;

    fn primary() -> Database {
        Database::connect_lazy(&DbSettings {
            url: "postgres://rd:pw@127.0.0.1:1/rd".into(),
            max_connections: 1,
        })
        .unwrap()
    }

    fn served(config: &Config) -> ShardConnection {
        config.database.served_shard().unwrap()
    }

    fn single() -> Config {
        let mut config = Config::default();
        config.database.url = Some(SecretString::from("postgres://rd:pw@127.0.0.1:1/rd"));
        config
    }

    #[tokio::test]
    async fn without_a_replica_url_nothing_changes() {
        let db = attach(primary(), &served(&single())).unwrap();
        assert!(db.replica().is_none());
        assert!(wal_positions(&NodeShards::open(&single()).unwrap()).is_none());
    }

    #[tokio::test]
    async fn a_replica_url_attaches_a_pool_and_the_token_source() {
        let mut config = single();
        config.database.replica_url = Some(SecretString::from("postgres://r:pw@127.0.0.1:1/rd"));
        let db = attach(primary(), &served(&config)).unwrap();
        assert!(db.replica().is_some());
        assert!(wal_positions(&NodeShards::open(&config).unwrap()).is_some());
    }

    /// In the shard form the served shard's own replica is attached (it was ignored once).
    #[tokio::test]
    async fn the_served_shards_replica_is_attached() {
        let mut config = Config::default();
        let shard = ShardConfig {
            url: Some(SecretString::from("postgres://rd:pw@127.0.0.1:1/rd")),
            replica_url: Some(SecretString::from("postgres://r:pw@127.0.0.1:1/rd")),
            ..ShardConfig::default()
        };
        config.database.shards.insert("s0".into(), shard);
        let db = super::super::postgres::database(&config).unwrap();
        assert!(db.replica().is_some());
        assert!(wal_positions(&NodeShards::open(&config).unwrap()).is_some());
    }

    fn shard(replica: bool) -> ShardConfig {
        ShardConfig {
            url: Some(SecretString::from("postgres://rd:pw@127.0.0.1:1/rd")),
            replica_url: replica.then(|| SecretString::from("postgres://r:pw@127.0.0.1:1/rd")),
            ..ShardConfig::default()
        }
    }

    /// A delayed replica on `s0` and none on `s1`: tokens come from `s0` (T14).
    #[tokio::test]
    async fn tokens_come_from_the_one_shard_with_a_replica() {
        let mut config = Config::default();
        config.database.shards.insert("s0".into(), shard(true));
        config.database.shards.insert("s1".into(), shard(false));
        assert!(wal_positions(&NodeShards::open(&config).unwrap()).is_some());
        config.database.shards.insert("s1".into(), shard(true));
        let shards = NodeShards::open(&config).unwrap();
        assert!(shards.shards().iter().all(|s| s.db.replica().is_some()));
        assert!(
            wal_positions(&shards).is_none(),
            "another shard's WAL would be compared"
        );
    }
}
