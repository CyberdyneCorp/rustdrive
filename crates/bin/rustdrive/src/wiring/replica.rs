//! Read replicas and consistency tokens (phase 7, decision S7; docs/ops/scaling.md).
//!
//! With `database.replica_url` set, the database gets a replica pool, so listings and metadata
//! reads may run on the replica, and the api role mounts the `X-Rustdrive-Consistency` layer.
//! Unset, neither happens: every read runs on the primary and no token is sent.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::WalPositions;
use rustdrive_postgres::{Database, DbSettings, PgWalPositions, ReplicaPool};
use secrecy::ExposeSecret;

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

/// The source of `X-Rustdrive-Consistency` tokens for the api role's layer, when `db` has a
/// replica.
pub fn wal_positions(db: &Database) -> Option<Arc<dyn WalPositions>> {
    db.replica()?;
    Some(Arc::new(PgWalPositions::new(db)))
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
        assert!(wal_positions(&db).is_none());
    }

    #[tokio::test]
    async fn a_replica_url_attaches_a_pool_and_the_token_source() {
        let mut config = single();
        config.database.replica_url = Some(SecretString::from("postgres://r:pw@127.0.0.1:1/rd"));
        let db = attach(primary(), &served(&config)).unwrap();
        assert!(db.replica().is_some());
        assert!(wal_positions(&db).is_some());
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
        assert!(wal_positions(&db).is_some());
    }
}
