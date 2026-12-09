//! `database.replica_*` and `database.lock_connections` (phase 7): the optional read-replica pool
//! for listings and metadata reads (decision S7), and the pool that holds singleton locks apart
//! from the work pool (S3c). The fields live on [`DatabaseConfig`], next to `database.url`.

use secrecy::ExposeSecret;

use super::{ConfigError, DatabaseConfig};

/// The longest a read carrying a consistency token waits for the replica before it reads the
/// primary.
pub const MAX_REPLICA_WAIT_MS: u64 = 5000;

impl DatabaseConfig {
    /// The bounds checked at startup, as `(key, value, min, max)`. The lock pool needs a
    /// connection per singleton a node leads (`wiring::jobs` tests the default).
    pub fn scale_limits(&self) -> [(&'static str, u64, u64, u64); 2] {
        [
            (
                "database.replica_max_wait_ms",
                self.replica_max_wait_ms,
                0,
                MAX_REPLICA_WAIT_MS,
            ),
            (
                "database.lock_connections",
                self.lock_connections.into(),
                2,
                1000,
            ),
        ]
    }

    /// A replica URL must be a PostgreSQL connection URL. The message names the setting only:
    /// the URL holds a password.
    pub fn ensure_valid_replica(&self) -> Result<(), ConfigError> {
        let Some(url) = &self.replica_url else {
            return Ok(());
        };
        let url = url.expose_secret();
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            return Ok(());
        }
        Err(ConfigError::Invalid(
            "database.replica_url must be a postgres:// or postgresql:// URL".into(),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::result_large_err, reason = "figment::Jail's closure signature")]
mod tests {
    use std::path::Path;

    use secrecy::SecretString;

    use super::*;
    use crate::config::Config;

    #[test]
    fn replicas_are_off_and_locks_have_their_own_pool_by_default() {
        let db = DatabaseConfig::default();
        assert!(db.replica_url.is_none() && db.replica_url_file.is_none());
        assert_eq!(db.replica_max_wait_ms, 200);
        assert_eq!((db.max_connections, db.lock_connections), (24, 32));
    }

    #[test]
    fn the_replica_url_is_a_secret_read_from_its_file() {
        figment::Jail::expect_with(|jail| {
            jail.create_file(
                "rustdrive.toml",
                "[database]\nreplica_url = \"postgres://r:pw@replica/rd\"\n",
            )?;
            let err = Config::load(Some(Path::new("rustdrive.toml"))).unwrap_err();
            assert!(err.to_string().contains("database.replica_url"), "{err}");
            assert!(!err.to_string().contains("pw@"), "{err}");
            jail.create_file("replica", "postgres://r:pw@replica/rd\n")?;
            jail.set_env("RUSTDRIVE_DATABASE__REPLICA_URL_FILE", "replica");
            let c = Config::load(None).unwrap();
            let url = c.database.replica_url.as_ref().unwrap().expose_secret();
            assert_eq!(url, "postgres://r:pw@replica/rd");
            Ok(())
        });
    }

    #[test]
    fn a_replica_url_must_be_a_postgres_url_and_is_never_echoed() {
        let mut db = DatabaseConfig::default();
        db.ensure_valid_replica().unwrap();
        for url in ["postgres://r:pw@replica/rd", "postgresql://replica/rd"] {
            db.replica_url = Some(SecretString::from(url));
            db.ensure_valid_replica().unwrap();
        }
        db.replica_url = Some(SecretString::from("mysql://user:hunter2@replica/rd"));
        let err = db.ensure_valid_replica().unwrap_err().to_string();
        assert!(err.contains("database.replica_url"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");
    }
}
