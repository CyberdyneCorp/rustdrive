//! The IPFS pin jobs (phase 6, decisions C2 and C6): `ipfs.pin`, `ipfs.unpin` and the
//! `ipfs.orphan_sweep` singleton.
//!
//! They run on every worker; on one with `ipfs.mode = off` (no `IpfsPort`) a pin or unpin job
//! is retried until a worker with IPFS runs it, and the sweep only ends rows that never reached
//! the node. The pin job reads the stored ciphertext from the blob store, never the decrypting
//! reader (C27); the remote pinning client opens the tenant's sealed token with the KMS.

use std::sync::Arc;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::ipfs::pin::{IpfsJobPorts, PinJob};
use rustdrive_application::usecases::ipfs::sweep::OrphanSweep;
use rustdrive_application::usecases::ipfs::unpin::UnpinJob;
use rustdrive_postgres::Database;

use crate::config::Config;

/// Pins added and checked at once across the cluster: each streams a whole blob twice.
pub const MAX_RUNNING_PINS: u32 = 4;

/// Registers `ipfs.pin`, `ipfs.unpin` and `ipfs.orphan_sweep`.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let ports = ports(config, db)?;
    registry.register(Arc::new(PinJob::new(ports.clone())), MAX_RUNNING_PINS)?;
    registry.register(Arc::new(UnpinJob::new(ports.clone())), MAX_RUNNING_PINS)?;
    registry.register_singleton(Arc::new(OrphanSweep::new(ports)))?;
    Ok(())
}

/// What the IPFS jobs need, built from the configuration.
fn ports(config: &Config, db: &Database) -> anyhow::Result<IpfsJobPorts> {
    Ok(IpfsJobPorts {
        uow: super::postgres::unit_of_work(db),
        blobs: Arc::new(super::blob::blob_store(config)?),
        keys: ContentKeys::new(super::kms::kms(config)),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        publishing: super::publishing::publishing(config)?,
    })
}

#[cfg(test)]
mod tests {
    use rustdrive_application::usecases::ipfs::{pin, sweep, unpin};
    use rustdrive_postgres::DbSettings;

    use super::*;

    #[tokio::test]
    async fn every_ipfs_job_and_the_sweep_are_registered() {
        let db = Database::connect_lazy(&DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        // The pin job reads the blob store, so a worker needs the `blob.*` settings.
        let mut config = Config::default();
        config.blob.endpoint = Some("http://127.0.0.1:9".into());
        config.blob.allow_http = true;
        config.blob.access_key_id = Some("test".into());
        config.blob.secret_access_key = Some("test".to_owned().into());
        let mut registry = JobRegistry::new();
        register(&mut registry, &config, &db).unwrap();
        for kind in [pin::KIND, unpin::KIND] {
            assert!(registry.handler(kind).is_some(), "{kind}");
            let limit = registry.limits().into_iter().find(|l| l.kind == kind);
            assert_eq!(limit.unwrap().max_running, MAX_RUNNING_PINS);
        }
        let sweep = registry
            .singletons()
            .iter()
            .find(|t| t.name() == sweep::NAME);
        assert_eq!(
            sweep.unwrap().interval(),
            std::time::Duration::from_hours(1)
        );
    }
}
