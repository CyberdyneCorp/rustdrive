//! Phase 8 (tenant sharding, decision T15): `database.catalog`, `database.shards.<id>`,
//! `worker.shards`, `tenancy.placement` and `move.*`; phase 9 (L12, L22) adds each shard's
//! `replication_url` and `move_admin_url` and `move.online.*` ([`OnlineMoveConfig`]).
//!
//! Two forms configure the databases, never both:
//!
//! - **Single database**: `database.url` (and `audit_url`, `replica_url`). The node serves one
//!   shard, `s0`, and the catalog schema lives in the same database.
//! - **Shards**: `database.shards.<id>.url` per shard, and `database.catalog.url` for the
//!   catalog (without it, the catalog lives in shard `s0`'s database).
//!
//! Shard IDs follow [`ShardId`]'s grammar, so `RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE`
//! names shard `s1`. Every connection string is a secret: from the environment or a `*_file`
//! setting only, redacted in debug and serialized output, and never quoted in an error.
//!
//! The resolved views ([`ShardConnection`], [`CatalogConnection`], the placement policy) are
//! the contract of the phase-8 wave-2 streams that open the catalog and every shard
//! (W2-RUNTIME, W2-PLACEMENT); until they land, a node serves one shard.
#![allow(
    dead_code,
    reason = "the resolved views are read by the phase-8 wave-2 streams"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use figment::Figment;
use rustdrive_domain::shard::{PlacementPolicy, ShardId};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use super::online_moves::OnlineMoveConfig;
use super::replica::MAX_REPLICA_WAIT_MS;
use super::{ConfigError, DatabaseConfig, fill_secret, redacted};

/// The connection-string settings of a shard, which may not appear in the config file.
const SHARD_SECRETS: [&str; 5] = [
    "url",
    "audit_url",
    "replica_url",
    "replication_url",
    "move_admin_url",
];

/// `database.catalog`: the catalog database (T2).
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CatalogConfig {
    #[serde(serialize_with = "redacted")]
    pub url: Option<SecretString>,
    pub url_file: Option<PathBuf>,
    pub max_connections: u32,
}

impl Default for CatalogConfig {
    fn default() -> Self {
        Self {
            url: None,
            url_file: None,
            // Placement reads miss the cache rarely (T6); the listener holds one more.
            max_connections: 8,
        }
    }
}

/// `database.shards.<id>`: one shard's connections and pools, as the single-database form's
/// `database.*` settings are for `s0`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShardConfig {
    #[serde(serialize_with = "redacted")]
    pub url: Option<SecretString>,
    pub url_file: Option<PathBuf>,
    #[serde(serialize_with = "redacted")]
    pub audit_url: Option<SecretString>,
    pub audit_url_file: Option<PathBuf>,
    #[serde(serialize_with = "redacted")]
    pub replica_url: Option<SecretString>,
    pub replica_url_file: Option<PathBuf>,
    /// How other shards' subscriptions reach this shard as the source of an online move
    /// (phase 9, L12): the `rustdrive_replication` role, `sslmode=verify-full`.
    #[serde(serialize_with = "redacted")]
    pub replication_url: Option<SecretString>,
    pub replication_url_file: Option<PathBuf>,
    /// The schema-owner connection that creates and drops this shard's publications and
    /// subscriptions (phase 9, L12); `url` when unset.
    #[serde(serialize_with = "redacted")]
    pub move_admin_url: Option<SecretString>,
    pub move_admin_url_file: Option<PathBuf>,
    pub max_connections: u32,
    pub lock_connections: u32,
    pub replica_max_wait_ms: u64,
}

impl Default for ShardConfig {
    /// The single-database form's defaults.
    fn default() -> Self {
        let single = DatabaseConfig::default();
        Self {
            url: None,
            url_file: None,
            audit_url: None,
            audit_url_file: None,
            replica_url: None,
            replica_url_file: None,
            replication_url: None,
            replication_url_file: None,
            move_admin_url: None,
            move_admin_url_file: None,
            max_connections: single.max_connections,
            lock_connections: single.lock_connections,
            replica_max_wait_ms: single.replica_max_wait_ms,
        }
    }
}

/// One shard's settings, resolved from either form.
#[derive(Debug, Clone)]
pub struct ShardConnection {
    pub id: ShardId,
    pub url: SecretString,
    /// The audit writer's connection; `None` uses `url`.
    pub audit_url: Option<SecretString>,
    pub replica_url: Option<SecretString>,
    /// How other shards replicate from this one (online moves); `None` in the single form.
    pub replication_url: Option<SecretString>,
    /// The mover's schema-owner connection; `None` uses `url`.
    pub move_admin_url: Option<SecretString>,
    pub max_connections: u32,
    pub lock_connections: u32,
    pub replica_max_wait_ms: u64,
}

impl ShardConnection {
    /// The audit writer's connection: `audit_url`, else `url`.
    pub fn audit_url(&self) -> &str {
        self.audit_url.as_ref().unwrap_or(&self.url).expose_secret()
    }

    /// The connection that creates publications and subscriptions: `move_admin_url`, else
    /// `url` (the connection `rustdrive migrate` uses).
    pub fn move_admin_url(&self) -> &str {
        self.move_admin_url
            .as_ref()
            .unwrap_or(&self.url)
            .expose_secret()
    }
}

/// The catalog's settings, resolved from either form.
#[derive(Debug, Clone)]
pub struct CatalogConnection {
    /// `None`: the catalog schema lives in shard `s0`'s database.
    pub url: Option<SecretString>,
    pub max_connections: u32,
}

/// `worker.*` (phase 8, T11).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    /// The shards whose jobs and singletons this worker runs; empty runs every shard.
    pub shards: Vec<String>,
}

/// `tenancy.placement`: how new organizations are placed (T8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementSetting {
    /// Among active shards accepting tenants, the lowest `tenants / weight`.
    #[default]
    LeastTenants,
}

/// `tenancy.*` (phase 8).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TenancyConfig {
    pub placement: PlacementSetting,
}

impl TenancyConfig {
    /// The catalog's policy for an organization nobody pre-placed.
    pub fn placement_policy(&self) -> PlacementPolicy {
        match self.placement {
            PlacementSetting::LeastTenants => PlacementPolicy::LeastTenants,
        }
    }
}

/// `move.*`: the fenced tenant move (T16, T18).
#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MoveConfig {
    /// The longest a move may keep a tenant's writes fenced; a larger estimate needs `--force`.
    pub max_fenced_seconds: u64,
    /// How long the drain waits for running jobs and queues before the move aborts.
    pub drain_timeout_seconds: u64,
    /// How long a moved tenant's rows stay on the source shard before they are purged.
    pub source_retention_hours: u64,
    /// Rows per transaction when copying and purging.
    pub copy_batch_rows: u32,
    /// The online move (phase 9).
    pub online: OnlineMoveConfig,
}

impl Default for MoveConfig {
    fn default() -> Self {
        Self {
            max_fenced_seconds: 300,
            drain_timeout_seconds: 120,
            source_retention_hours: 24,
            copy_batch_rows: 10_000,
            online: OnlineMoveConfig::default(),
        }
    }
}

impl MoveConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 4] {
        [
            (
                "move.max_fenced_seconds",
                self.max_fenced_seconds,
                1,
                86_400,
            ),
            (
                "move.drain_timeout_seconds",
                self.drain_timeout_seconds,
                1,
                3_600,
            ),
            (
                "move.source_retention_hours",
                self.source_retention_hours,
                0,
                24 * 90,
            ),
            (
                "move.copy_batch_rows",
                self.copy_batch_rows.into(),
                1,
                1_000_000,
            ),
        ]
    }
}

impl DatabaseConfig {
    /// Whether the shard form (`database.shards`) is used.
    pub fn uses_shards(&self) -> bool {
        !self.shards.is_empty()
    }

    /// Whether a database is configured, in either form.
    pub fn is_configured(&self) -> bool {
        self.url.is_some() || self.uses_shards()
    }

    /// The single-database settings that are set, by key: any of them makes the single form.
    fn single_form_keys(&self) -> Vec<&'static str> {
        [
            ("database.url", self.url.is_some()),
            ("database.url_file", self.url_file.is_some()),
            ("database.audit_url", self.audit_url.is_some()),
            ("database.audit_url_file", self.audit_url_file.is_some()),
            ("database.replica_url", self.replica_url.is_some()),
            ("database.replica_url_file", self.replica_url_file.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }

    /// The first shard setting a configuration names, for the "both forms" error.
    fn first_shard_key(&self) -> Option<String> {
        let (id, shard) = self.shards.iter().next()?;
        let field = [
            ("url_file", shard.url_file.is_some()),
            ("url", shard.url.is_some()),
            ("audit_url_file", shard.audit_url_file.is_some()),
            ("audit_url", shard.audit_url.is_some()),
        ]
        .into_iter()
        .find_map(|(field, set)| set.then_some(field));
        Some(match field {
            Some(field) => format!("database.shards.{id}.{field}"),
            None => format!("database.shards.{id}"),
        })
    }

    /// Fills each shard's and the catalog's connection strings from their `*_file` settings.
    pub(super) fn resolve_shard_secret_files(&mut self) -> Result<(), ConfigError> {
        let catalog = &mut self.catalog;
        let file = catalog.url_file.as_deref();
        fill_secret("database.catalog.url", &mut catalog.url, file)?;
        for (id, shard) in &mut self.shards {
            let key = |field: &str| format!("database.shards.{id}.{field}");
            fill_secret(&key("url"), &mut shard.url, shard.url_file.as_deref())?;
            let file = shard.audit_url_file.as_deref();
            fill_secret(&key("audit_url"), &mut shard.audit_url, file)?;
            let file = shard.replica_url_file.as_deref();
            fill_secret(&key("replica_url"), &mut shard.replica_url, file)?;
            let file = shard.replication_url_file.as_deref();
            fill_secret(&key("replication_url"), &mut shard.replication_url, file)?;
            let file = shard.move_admin_url_file.as_deref();
            fill_secret(&key("move_admin_url"), &mut shard.move_admin_url, file)?;
        }
        Ok(())
    }

    /// One form only, valid shard IDs, a URL per shard, and each shard's bounds and replica.
    pub(super) fn ensure_valid_shards(&self) -> Result<(), ConfigError> {
        if let (Some(single), Some(shard)) =
            (self.single_form_keys().first(), self.first_shard_key())
        {
            return Err(ConfigError::Invalid(format!(
                "{single} and {shard} are both set: configure either the single database \
                 (database.url) or shards (database.shards.<id>), not both"
            )));
        }
        for (id, shard) in &self.shards {
            ShardId::parse(id)
                .map_err(|e| ConfigError::Invalid(format!("database.shards.{id}: {e}")))?;
            shard.ensure_valid(id)?;
        }
        Ok(())
    }

    /// Every shard this configuration names, with its settings: shard `s0` in the
    /// single-database form. Empty when no database is configured.
    pub fn shard_connections(&self) -> Result<BTreeMap<ShardId, ShardConnection>, ConfigError> {
        self.ensure_valid_shards()?;
        if !self.uses_shards() {
            let single = self.url.clone().map(|url| self.single_connection(url));
            return Ok(single.map(|s| (s.id.clone(), s)).into_iter().collect());
        }
        self.shards
            .iter()
            .map(|(id, shard)| shard.connection(id).map(|c| (c.id.clone(), c)))
            .collect()
    }

    fn single_connection(&self, url: SecretString) -> ShardConnection {
        ShardConnection {
            id: ShardId::single(),
            url,
            audit_url: self.audit_url.clone(),
            replica_url: self.replica_url.clone(),
            replication_url: None,
            move_admin_url: None,
            max_connections: self.max_connections,
            lock_connections: self.lock_connections,
            replica_max_wait_ms: self.replica_max_wait_ms,
        }
    }

    /// The catalog's connection: `database.catalog.url`, else shard `s0`'s database.
    pub fn catalog_connection(&self) -> CatalogConnection {
        CatalogConnection {
            url: self.catalog.url.clone(),
            max_connections: self.catalog.max_connections,
        }
    }

    /// The connection, pools and replica of the shard a node serves until per-shard runtimes
    /// arrive (phase 8 W2-RUNTIME): `s0` from `database.*` in the single-database form, else
    /// the first shard by ID with its own `database.shards.<id>.*` settings. `None` without a
    /// database URL.
    pub fn served_shard(&self) -> Option<ShardConnection> {
        if let Some(url) = self.url.clone() {
            return Some(self.single_connection(url));
        }
        let (id, shard) = self.shards.iter().next()?;
        shard.connection(id).ok()
    }

    /// The configured shards this node does not serve yet (every shard after the first, until
    /// W2-RUNTIME): their tenants are routed to the served shard.
    pub fn unserved_shards(&self) -> Vec<&str> {
        if self.url.is_some() {
            return Vec::new();
        }
        self.shards.keys().skip(1).map(String::as_str).collect()
    }

    /// The key of `field` of the served shard's settings, for messages: `database.<field>` in
    /// the single-database form, else `database.shards.<id>.<field>`.
    pub fn served_key(&self, field: &str) -> String {
        match self.first_shard() {
            Some((id, _)) if self.url.is_none() => format!("database.shards.{id}.{field}"),
            _ => format!("database.{field}"),
        }
    }

    /// The shard a node serves until per-shard runtimes arrive (phase 8 W2-RUNTIME): `s0` in
    /// the single-database form, else the first shard by ID.
    pub fn first_shard(&self) -> Option<(ShardId, &ShardConfig)> {
        self.shards
            .iter()
            .next()
            .and_then(|(id, shard)| Some((ShardId::parse(id).ok()?, shard)))
    }
}

impl ShardConfig {
    /// The shard's URL is set, its bounds hold, and its replica is a PostgreSQL URL. Messages
    /// name settings, never their values.
    fn ensure_valid(&self, id: &str) -> Result<(), ConfigError> {
        let key = |field: &str| format!("database.shards.{id}.{field}");
        if self.url.is_none() {
            return Err(ConfigError::Invalid(format!(
                "{} (or {}) is required",
                key("url"),
                key("url_file")
            )));
        }
        let limits = [
            (
                "max_connections",
                u64::from(self.max_connections),
                2,
                10_000,
            ),
            (
                "lock_connections",
                u64::from(self.lock_connections),
                2,
                1000,
            ),
            (
                "replica_max_wait_ms",
                self.replica_max_wait_ms,
                0,
                MAX_REPLICA_WAIT_MS,
            ),
        ];
        for (field, value, min, max) in limits {
            if !(min..=max).contains(&value) {
                return Err(ConfigError::Invalid(format!(
                    "{} must be between {min} and {max}, not {value}",
                    key(field)
                )));
            }
        }
        let urls = [
            ("replica_url", &self.replica_url),
            ("replication_url", &self.replication_url),
            ("move_admin_url", &self.move_admin_url),
        ];
        for (field, url) in urls {
            let url = url.as_ref().map(ExposeSecret::expose_secret);
            if url.is_some_and(|u| !u.starts_with("postgres://") && !u.starts_with("postgresql://"))
            {
                return Err(ConfigError::Invalid(format!(
                    "{} must be a postgres:// or postgresql:// URL",
                    key(field)
                )));
            }
        }
        Ok(())
    }

    /// Phase 9 (L12): the replication connection verifies the server's certificate and host
    /// name, unless `move.online.allow_insecure_transport`. `true` when it does not and that
    /// is allowed (the caller warns).
    pub(super) fn ensure_secure_replication(
        &self,
        id: &str,
        allow_insecure: bool,
    ) -> Result<bool, ConfigError> {
        let Some(url) = self.replication_url.as_ref() else {
            return Ok(false);
        };
        if super::online_moves::verifies_server(url.expose_secret()) {
            return Ok(false);
        }
        if allow_insecure {
            return Ok(true);
        }
        Err(ConfigError::Invalid(format!(
            "database.shards.{id}.replication_url must set sslmode=verify-full; \
             move.online.allow_insecure_transport allows another mode in test environments only"
        )))
    }

    fn connection(&self, id: &str) -> Result<ShardConnection, ConfigError> {
        let id = ShardId::parse(id)
            .map_err(|e| ConfigError::Invalid(format!("database.shards.{id}: {e}")))?;
        let url = self
            .url
            .clone()
            .ok_or_else(|| ConfigError::Invalid(format!("database.shards.{id}.url is required")))?;
        Ok(ShardConnection {
            id,
            url,
            audit_url: self.audit_url.clone(),
            replica_url: self.replica_url.clone(),
            replication_url: self.replication_url.clone(),
            move_admin_url: self.move_admin_url.clone(),
            max_connections: self.max_connections,
            lock_connections: self.lock_connections,
            replica_max_wait_ms: self.replica_max_wait_ms,
        })
    }
}

/// The first shard connection string set in the config file itself, by key: secrets come
/// only from the environment or `*_file` settings.
pub(super) fn shard_secret_in_file(file: &Figment) -> Option<String> {
    let shards = file.find_value("database.shards").ok()?;
    let shards = shards.as_dict()?;
    shards.keys().find_map(|id| {
        SHARD_SECRETS
            .iter()
            .map(|field| format!("database.shards.{id}.{field}"))
            .find(|key| file.contains(key))
    })
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use figment::Jail;

    use super::*;
    use crate::config::Config;

    fn jailed(f: impl FnOnce(&mut Jail) -> figment::error::Result<()>) {
        Jail::expect_with(f);
    }

    fn invalid(err: ConfigError) -> String {
        match err {
            ConfigError::Invalid(message) => message,
            other => panic!("expected an invalid setting, got {other}"),
        }
    }

    #[test]
    fn phase_8_sections_have_defaults() {
        let c = Config::default();
        assert!(!c.database.uses_shards() && !c.database.is_configured());
        assert_eq!(c.database.catalog.max_connections, 8);
        assert!(c.worker.shards.is_empty(), "every shard");
        assert_eq!(c.tenancy.placement_policy(), PlacementPolicy::LeastTenants);
        let m = &c.moves;
        assert_eq!(
            (
                m.max_fenced_seconds,
                m.drain_timeout_seconds,
                m.source_retention_hours,
                m.copy_batch_rows
            ),
            (300, 120, 24, 10_000)
        );
        let shard = ShardConfig::default();
        assert_eq!(
            (
                shard.max_connections,
                shard.lock_connections,
                shard.replica_max_wait_ms
            ),
            (24, 32, 200)
        );
    }

    #[test]
    fn the_single_database_form_is_shard_s0_with_the_catalog_inside() {
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://u:pw@h/db".to_owned()));
        c.database.audit_url = Some(SecretString::from("postgres://a:pw@h/db".to_owned()));
        c.database.max_connections = 40;
        let shards = c.database.shard_connections().unwrap();
        let s0 = &shards[&ShardId::single()];
        assert_eq!(shards.len(), 1);
        assert_eq!(s0.url.expose_secret(), "postgres://u:pw@h/db");
        assert_eq!(s0.audit_url(), "postgres://a:pw@h/db");
        assert_eq!(s0.max_connections, 40);
        assert!(
            c.database.catalog_connection().url.is_none(),
            "in s0's database"
        );
        assert!(
            Config::default()
                .database
                .shard_connections()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn shards_and_their_secret_files_come_from_the_environment() {
        jailed(|jail| {
            jail.create_file("s0-url", "postgres://s0:hunter2@db0/rd\n")?;
            jail.create_file("s1-url", "postgres://s1:hunter2@db1/rd\n")?;
            jail.create_file("s1-audit", "postgres://s1a:hunter2@db1/rd\n")?;
            jail.create_file("catalog", "postgres://c:hunter2@cat/rd\n")?;
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE", "s0-url");
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE", "s1-url");
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S1__AUDIT_URL_FILE", "s1-audit");
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S1__MAX_CONNECTIONS", "12");
            jail.set_env("RUSTDRIVE_DATABASE__CATALOG__URL_FILE", "catalog");
            let c = Config::load(None).unwrap();
            let shards = c.database.shard_connections().unwrap();
            let ids: Vec<_> = shards.keys().map(ShardId::as_str).collect();
            assert_eq!(ids, ["s0", "s1"]);
            let s1 = &shards[&ShardId::parse("s1").unwrap()];
            assert_eq!(s1.url.expose_secret(), "postgres://s1:hunter2@db1/rd");
            assert_eq!(s1.audit_url(), "postgres://s1a:hunter2@db1/rd");
            assert_eq!(s1.max_connections, 12);
            let s0 = &shards[&ShardId::single()];
            assert_eq!(
                s0.audit_url(),
                "postgres://s0:hunter2@db0/rd",
                "defaults to url"
            );
            let catalog = c.database.catalog_connection().url.unwrap();
            assert_eq!(catalog.expose_secret(), "postgres://c:hunter2@cat/rd");
            // Debug and serialized output (the `config` dump) never show them.
            let debug = format!("{c:?}");
            let json = serde_json::to_string(&c).unwrap();
            for text in [debug, json] {
                assert!(!text.contains("hunter2"), "{text}");
            }
            Ok(())
        });
    }

    #[test]
    fn the_served_shard_brings_its_own_pools_and_replica() {
        jailed(|jail| {
            jail.create_file("s0-url", "postgres://s0:hunter2@db0/rd\n")?;
            jail.create_file("s0-replica", "postgres://r0:hunter2@replica0/rd\n")?;
            jail.create_file("s1-url", "postgres://s1:hunter2@db1/rd\n")?;
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE", "s0-url");
            jail.set_env(
                "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICA_URL_FILE",
                "s0-replica",
            );
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S0__MAX_CONNECTIONS", "48");
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S0__LOCK_CONNECTIONS", "40");
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S0__REPLICA_MAX_WAIT_MS", "500");
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE", "s1-url");
            let c = Config::load(None).unwrap();
            let served = c.database.served_shard().unwrap();
            assert_eq!(served.id, ShardId::single());
            assert_eq!(served.url.expose_secret(), "postgres://s0:hunter2@db0/rd");
            let replica = served.replica_url.as_ref().map(ExposeSecret::expose_secret);
            assert_eq!(replica, Some("postgres://r0:hunter2@replica0/rd"));
            assert_eq!(
                (
                    served.max_connections,
                    served.lock_connections,
                    served.replica_max_wait_ms
                ),
                (48, 40, 500)
            );
            assert_eq!(
                c.database.served_key("lock_connections"),
                "database.shards.s0.lock_connections"
            );
            Ok(())
        });
        let mut c = Config::default();
        let shard = ShardConfig {
            url: Some(SecretString::from("postgres://u@h/db".to_owned())),
            ..ShardConfig::default()
        };
        c.database.shards.insert("s1".into(), shard);
        assert!(c.database.unserved_shards().is_empty(), "one shard");
        let shard = ShardConfig {
            url: Some(SecretString::from("postgres://u@h/db".to_owned())),
            ..ShardConfig::default()
        };
        c.database.shards.insert("s2".into(), shard);
        assert_eq!(c.database.served_shard().unwrap().id.as_str(), "s1");
        assert_eq!(c.database.unserved_shards(), ["s2"]);

        let mut c = Config::default();
        assert!(c.database.served_shard().is_none());
        c.database.url = Some(SecretString::from("postgres://u@h/db".to_owned()));
        c.database.lock_connections = 7;
        let served = c.database.served_shard().unwrap();
        assert_eq!((served.id, served.lock_connections), (ShardId::single(), 7));
        assert_eq!(
            c.database.served_key("lock_connections"),
            "database.lock_connections"
        );
    }

    #[test]
    fn both_forms_are_refused_naming_both_settings() {
        let mut c = Config::default();
        c.database.url = Some(SecretString::from("postgres://u:hunter2@h/db".to_owned()));
        let shard = ShardConfig {
            url_file: Some("s0-url".into()),
            url: Some(SecretString::from("postgres://u:hunter2@h/db".to_owned())),
            ..ShardConfig::default()
        };
        c.database.shards.insert("s0".into(), shard);
        let err = invalid(c.database.shard_connections().unwrap_err());
        assert!(
            err.contains("database.url") && err.contains("database.shards.s0.url_file"),
            "{err}"
        );
        assert!(!err.contains("hunter2"), "{err}");
    }

    #[test]
    fn a_bad_shard_id_or_a_shard_without_url_is_refused() {
        for id in ["S1", "1s", "s_1", "s01234567890123456", ""] {
            let mut c = Config::default();
            let shard = ShardConfig {
                url: Some(SecretString::from("postgres://u@h/db".to_owned())),
                ..ShardConfig::default()
            };
            c.database.shards.insert(id.into(), shard);
            let err = invalid(c.database.ensure_valid_shards().unwrap_err());
            assert!(err.contains("invalid shard ID"), "{id}: {err}");
        }
        let mut c = Config::default();
        c.database
            .shards
            .insert("s1".into(), ShardConfig::default());
        let err = invalid(c.database.ensure_valid_shards().unwrap_err());
        assert!(err.contains("database.shards.s1.url"), "{err}");
    }

    #[test]
    fn shard_bounds_and_replicas_are_checked() {
        let mut c = Config::default();
        let shard = ShardConfig {
            url: Some(SecretString::from("postgres://u@h/db".to_owned())),
            lock_connections: 1,
            ..ShardConfig::default()
        };
        c.database.shards.insert("s1".into(), shard);
        let err = invalid(c.database.ensure_valid_shards().unwrap_err());
        assert!(err.contains("database.shards.s1.lock_connections"), "{err}");
        let shard = c.database.shards.get_mut("s1").unwrap();
        shard.lock_connections = 32;
        shard.replica_url = Some(SecretString::from("mysql://r:hunter2@h/db".to_owned()));
        let err = invalid(c.database.ensure_valid_shards().unwrap_err());
        assert!(err.contains("database.shards.s1.replica_url"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");
    }

    #[test]
    fn shard_secrets_are_refused_in_the_file() {
        jailed(|jail| {
            jail.create_file(
                "rd.toml",
                "[database.shards.s1]\nurl = \"postgres://u:hunter2@h/db\"\n",
            )?;
            let err = Config::load(Some(std::path::Path::new("rd.toml"))).unwrap_err();
            let text = err.to_string();
            assert!(
                text.contains("database.shards.s1.url holds a secret"),
                "{text}"
            );
            assert!(
                text.contains("RUSTDRIVE_DATABASE__SHARDS__S1__URL"),
                "{text}"
            );
            assert!(!text.contains("hunter2"), "{text}");
            jail.create_file(
                "cat.toml",
                "[database.catalog]\nurl = \"postgres://u:hunter2@h/db\"\n",
            )?;
            let err = Config::load(Some(std::path::Path::new("cat.toml"))).unwrap_err();
            assert!(err.to_string().contains("database.catalog.url"), "{err}");
            Ok(())
        });
    }

    #[test]
    fn move_bounds_are_checked() {
        let c = Config {
            moves: MoveConfig {
                copy_batch_rows: 0,
                ..MoveConfig::default()
            },
            ..Config::default()
        };
        let limits = c.moves.limits();
        let broken = limits
            .iter()
            .find(|(_, v, min, max)| !(min..=max).contains(&v));
        assert_eq!(broken.map(|l| l.0), Some("move.copy_batch_rows"));
    }

    #[test]
    fn replication_secrets_come_from_files_and_are_never_printed() {
        jailed(|jail| {
            jail.create_file("s0-url", "postgres://s0:hunter2@db0/rd\n")?;
            jail.create_file(
                "s0-replication",
                "postgres://rustdrive_replication:hunter2@db0/rd?sslmode=verify-full\n",
            )?;
            jail.create_file("s1-url", "postgres://s1:hunter2@db1/rd\n")?;
            jail.create_file("s1-admin", "postgres://owner:hunter2@db1/rd\n")?;
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE", "s0-url");
            jail.set_env(
                "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICATION_URL_FILE",
                "s0-replication",
            );
            jail.set_env("RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE", "s1-url");
            jail.set_env(
                "RUSTDRIVE_DATABASE__SHARDS__S1__MOVE_ADMIN_URL_FILE",
                "s1-admin",
            );
            let c = Config::load(None).unwrap();
            let shards = c.database.shard_connections().unwrap();
            let s0 = &shards[&ShardId::single()];
            let replication = s0.replication_url.as_ref().map(ExposeSecret::expose_secret);
            assert_eq!(
                replication,
                Some("postgres://rustdrive_replication:hunter2@db0/rd?sslmode=verify-full")
            );
            assert_eq!(s0.move_admin_url(), "postgres://s0:hunter2@db0/rd", "url");
            let s1 = &shards[&ShardId::parse("s1").unwrap()];
            assert_eq!(s1.move_admin_url(), "postgres://owner:hunter2@db1/rd");
            assert!(s1.replication_url.is_none());
            c.ensure_phase9_settings().unwrap();
            let debug = format!("{c:?}");
            let json = serde_json::to_string(&c).unwrap();
            for text in [debug, json] {
                assert!(!text.contains("hunter2"), "{text}");
            }
            Ok(())
        });
    }

    #[test]
    fn replication_secrets_are_refused_in_the_file() {
        jailed(|jail| {
            for field in ["replication_url", "move_admin_url"] {
                jail.create_file(
                    "rd.toml",
                    &format!("[database.shards.s1]\n{field} = \"postgres://u:hunter2@h/db\"\n"),
                )?;
                let err = Config::load(Some(std::path::Path::new("rd.toml"))).unwrap_err();
                let text = err.to_string();
                let key = format!("database.shards.s1.{field} holds a secret");
                assert!(text.contains(&key), "{text}");
                assert!(!text.contains("hunter2"), "{text}");
            }
            Ok(())
        });
    }

    fn with_replication(url: &str, allow_insecure: bool) -> Config {
        let mut c = Config::default();
        let shard = ShardConfig {
            url: Some(SecretString::from("postgres://u@h/db".to_owned())),
            replication_url: Some(SecretString::from(url.to_owned())),
            ..ShardConfig::default()
        };
        c.database.shards.insert("s0".into(), shard);
        c.moves.online.allow_insecure_transport = allow_insecure;
        c
    }

    #[test]
    fn an_unverified_replication_transport_needs_the_test_override() {
        let insecure = "postgres://r:hunter2@db0/rd?sslmode=require";
        let err = invalid(
            with_replication(insecure, false)
                .ensure_phase9_settings()
                .unwrap_err(),
        );
        assert!(
            err.contains("database.shards.s0.replication_url must set sslmode=verify-full"),
            "{err}"
        );
        assert!(
            !err.contains("hunter2") && !err.contains("require"),
            "{err}"
        );
        with_replication(insecure, true)
            .ensure_phase9_settings()
            .unwrap();
        let secure = "postgres://r:hunter2@db0/rd?sslmode=verify-full";
        with_replication(secure, false)
            .ensure_phase9_settings()
            .unwrap();
        let err = invalid(
            with_replication("host=db0 sslmode=verify-full", true)
                .database
                .ensure_valid_shards()
                .unwrap_err(),
        );
        assert!(err.contains("database.shards.s0.replication_url must be a postgres://"));
    }

    #[test]
    fn online_move_settings_are_validated_at_startup() {
        let mut c = Config::default();
        c.moves.online.max_retained_wal_fraction = 1.5;
        let err = invalid(c.ensure_phase9_settings().unwrap_err());
        assert!(
            err.contains("move.online.max_retained_wal_fraction"),
            "{err}"
        );
        jailed(|jail| {
            jail.set_env("RUSTDRIVE_MOVE__ONLINE__MAX_FENCE_SECONDS", "4");
            jail.set_env("RUSTDRIVE_MOVE__ONLINE__MAX_RETAINED_WAL_FRACTION", "0.25");
            let c = Config::load(None).unwrap();
            assert_eq!(c.moves.online.max_fence_seconds, 4);
            assert!((c.moves.online.max_retained_wal_fraction - 0.25).abs() < f64::EPSILON);
            jail.set_env("RUSTDRIVE_MOVE__ONLINE__FENCE_MAX_LAG", "1");
            let err = Config::load(None).unwrap_err().to_string();
            assert!(err.contains("fence_max_lag"), "an unknown key: {err}");
            Ok(())
        });
    }
}
