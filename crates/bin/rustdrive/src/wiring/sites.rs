//! The site build jobs (phase 6, decisions C15, C18 and C19): `site.build`, `site.unpublish`
//! and the `sites.ipns_republish` singleton. They reach IPFS and Arweave through this worker's
//! publishing ports ([`super::publishing::publishing_worker`]), which sign with the installation
//! wallet and so need `arweave.wallet_file` when Arweave is on; with a mode `off`, the jobs that
//! need it are retried and the republish does nothing.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::sites::build::{BuildJob, SiteBuildSettings, SiteJobPorts};
use rustdrive_application::usecases::sites::ipns::{IpnsRepublish, UnpublishJob};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Builds at once across the cluster: each decrypts and uploads a whole snapshot.
pub const MAX_RUNNING_BUILDS: u32 = 2;

/// Registers `site.build`, `site.unpublish` and `sites.ipns_republish`.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let ports = Arc::new(ports(config, db)?);
    registry.register(Arc::new(BuildJob::new(ports.clone())), MAX_RUNNING_BUILDS)?;
    let unpublish = UnpublishJob::new(ports.clone());
    registry.register(Arc::new(unpublish), MAX_RUNNING_BUILDS)?;
    registry.register_singleton(Arc::new(IpnsRepublish::new(ports)))?;
    Ok(())
}

fn ports(config: &Config, db: &Database) -> anyhow::Result<SiteJobPorts> {
    let kms = super::kms::kms(config);
    Ok(SiteJobPorts {
        uow: super::postgres::unit_of_work(db),
        blobs: Arc::new(super::blob::blob_store(config)?),
        keys: ContentKeys::new(kms.clone()),
        kms,
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        publishing: super::publishing::publishing_worker(config)?,
        settings: settings(config),
    })
}

/// `ipfs.ipns_lifetime_hours` and the `arweave.*` confirmation settings.
fn settings(config: &Config) -> SiteBuildSettings {
    let arweave = &config.arweave;
    SiteBuildSettings {
        ipns_lifetime: Duration::from_hours(config.ipfs.ipns_lifetime_hours),
        confirmations: arweave.confirmations,
        confirm_window: Duration::from_hours(arweave.confirm_window_hours),
        poll_interval: Duration::from_secs(arweave.poll_interval_seconds),
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::usecases::sites::{build, ipns};
    use rustdrive_postgres::DbSettings;

    use super::*;

    fn worker_config() -> Config {
        let mut config = Config::default();
        config.blob.endpoint = Some("http://127.0.0.1:9".into());
        config.blob.allow_http = true;
        config.blob.access_key_id = Some("test".into());
        config.blob.secret_access_key = Some("test".to_owned().into());
        config
    }

    fn lazy_db() -> Database {
        Database::connect_lazy(&DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn the_site_jobs_and_the_republish_singleton_are_registered() {
        let mut registry = JobRegistry::new();
        register(&mut registry, &worker_config(), &lazy_db()).unwrap();
        for kind in [build::KIND, ipns::UNPUBLISH_KIND] {
            assert!(registry.handler(kind).is_some(), "{kind}");
            let limit = registry.limits().into_iter().find(|l| l.kind == kind);
            assert_eq!(limit.unwrap().max_running, MAX_RUNNING_BUILDS);
        }
        let singletons: Vec<_> = registry
            .singletons()
            .iter()
            .map(|t| (t.name().to_owned(), t.interval()))
            .collect();
        assert_eq!(
            singletons,
            [(ipns::REPUBLISH_NAME.to_owned(), ipns::REPUBLISH_INTERVAL)]
        );
    }

    #[test]
    fn the_settings_come_from_ipfs_and_arweave() {
        let mut config = Config::default();
        config.ipfs.ipns_lifetime_hours = 24;
        config.arweave.confirmations = 3;
        config.arweave.confirm_window_hours = 6;
        config.arweave.poll_interval_seconds = 15;
        assert_eq!(
            settings(&config),
            SiteBuildSettings {
                ipns_lifetime: Duration::from_hours(24),
                confirmations: 3,
                confirm_window: Duration::from_hours(6),
                poll_interval: Duration::from_secs(15),
            }
        );
    }

    #[tokio::test]
    async fn registration_needs_the_blob_settings() {
        let err = register(&mut JobRegistry::new(), &Config::default(), &lazy_db()).unwrap_err();
        assert!(err.to_string().contains("blob.endpoint"), "{err}");
    }

    /// Regression: Arweave site builds were submitted through the API node's wallet-less port
    /// and every Arweave publish failed. The site jobs load the installation wallet.
    #[tokio::test]
    async fn arweave_site_builds_sign_with_the_installation_wallet() {
        let config = crate::wiring::publishing::direct_worker_config(None);
        let err = ports(&config, &lazy_db()).unwrap_err();
        assert!(err.to_string().contains("arweave.wallet_file"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        let config = crate::wiring::publishing::direct_worker_config(Some(dir.path()));
        let ports = ports(&config, &lazy_db()).unwrap();
        let arweave = ports.publishing.arweave.expect("arweave is on");
        assert!(arweave.wallet_address().is_some());
    }
}
