//! Read replicas and consistency tokens (phase 7, decision S7; docs/ops/scaling.md), one
//! optional replica per shard (phase 8, T14).
//!
//! With `database.replica_url` (or `database.shards.<id>.replica_url`) set, that shard's
//! database gets a replica pool, so listings and metadata reads of its tenants may run on the
//! replica, and the api role mounts the `X-Rustdrive-Consistency` layer. Unset, neither
//! happens: every read runs on the primary and no token is sent.
//!
//! Tokens name the tenant's placement (`e{epoch}:{lsn}`, T10), and each served shard's position
//! is read on that shard's primary ([`ShardPositions`]), so a token is only ever compared with
//! the WAL of the shard it came from. The layer is mounted once any served shard has a replica.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::WalPositions;
use rustdrive_http::consistency::ShardPositions;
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

/// Exposes `rustdrive_replica_reads_total` at zero for every shard with a replica, one series
/// per shard and target from the first scrape (phase 8, T22).
pub fn register_metrics(shards: &NodeShards) {
    let replicated = shards.shards().iter().filter(|s| s.db.replica().is_some());
    for shard in replicated {
        rustdrive_postgres::register_reads(shard.id());
    }
}

/// The sources of `X-Rustdrive-Consistency` tokens for the api role's layer: every served
/// shard's primary, by shard, once any of them has a replica (module docs). `None` without a
/// replica: every read runs on the primary and no token is sent.
pub fn wal_positions(shards: &NodeShards) -> Option<ShardPositions> {
    let served = shards.shards();
    if served.iter().all(|s| s.db.replica().is_none()) {
        return None;
    }
    let positions = served.iter().map(|s| {
        let source: Arc<dyn WalPositions> = Arc::new(PgWalPositions::new(&s.db));
        (s.id().clone(), source)
    });
    Some(ShardPositions::new(positions))
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;
    use crate::config::Config;
    use crate::config::ShardConfig;
    use crate::wiring::postgres::ExpectedIdentity;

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
        assert!(
            wal_positions(&NodeShards::open(&single(), ExpectedIdentity::Unchecked).unwrap())
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_replica_url_attaches_a_pool_and_the_token_source() {
        let mut config = single();
        config.database.replica_url = Some(SecretString::from("postgres://r:pw@127.0.0.1:1/rd"));
        let db = attach(primary(), &served(&config)).unwrap();
        assert!(db.replica().is_some());
        assert!(
            wal_positions(&NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap())
                .is_some()
        );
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
        assert!(
            wal_positions(&NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap())
                .is_some()
        );
    }

    fn shard(replica: bool) -> ShardConfig {
        ShardConfig {
            url: Some(SecretString::from("postgres://rd:pw@127.0.0.1:1/rd")),
            replica_url: replica.then(|| SecretString::from("postgres://r:pw@127.0.0.1:1/rd")),
            ..ShardConfig::default()
        }
    }

    /// Tokens once any shard has a replica, each shard's from its own primary (T10, T14).
    #[tokio::test]
    async fn every_shard_has_its_own_token_source_once_one_has_a_replica() {
        let mut config = Config::default();
        config.database.shards.insert("s0".into(), shard(false));
        config.database.shards.insert("s1".into(), shard(false));
        assert!(
            wal_positions(&NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap())
                .is_none()
        );
        config.database.shards.insert("s0".into(), shard(true));
        assert!(
            wal_positions(&NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap())
                .is_some()
        );
        config.database.shards.insert("s1".into(), shard(true));
        let shards = NodeShards::open(&config, ExpectedIdentity::Unchecked).unwrap();
        assert!(shards.shards().iter().all(|s| s.db.replica().is_some()));
        assert!(
            wal_positions(&shards).is_some(),
            "each shard's WAL is its own"
        );
    }
}
