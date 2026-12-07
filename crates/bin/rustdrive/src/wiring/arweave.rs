//! The Arweave archive jobs (phase 6, decisions C10, C12 and C20): `arweave.upload` signs and
//! submits a confirmed archive, `arweave.poll` tracks its confirmations, and the
//! `arweave.reconcile` singleton ends archives whose job died.
//!
//! With `arweave.mode = off` no archive can be confirmed (the route answers 503), so the kinds
//! stay registered with a handler that retries and the singleton does not run: an archive left
//! from a time the mode was on waits until it is on again.

use std::sync::Arc;

use rustdrive_application::content::ContentKeys;
use rustdrive_application::jobs::{JobRegistry, PendingJob};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::arweave::poll::{self, PollJob};
use rustdrive_application::usecases::arweave::reconcile::ArchiveReconcile;
use rustdrive_application::usecases::arweave::upload::{self, ArchiveJobPorts, UploadJob};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Uploads at once across the cluster: each streams a whole blob to the bundler or gateway.
pub const MAX_RUNNING_UPLOADS: u32 = 4;
/// Confirmation polls at once across the cluster.
pub const MAX_RUNNING_POLLS: u32 = 8;

/// Registers `arweave.upload`, `arweave.poll` and, with Arweave on, `arweave.reconcile`.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let Some(arweave) = super::publishing::arweave(config)? else {
        registry.register(Arc::new(PendingJob::new(upload::KIND)), MAX_RUNNING_UPLOADS)?;
        registry.register(Arc::new(PendingJob::new(poll::KIND)), MAX_RUNNING_POLLS)?;
        return Ok(());
    };
    let ports = ArchiveJobPorts {
        uow: super::postgres::unit_of_work(db),
        blobs: Arc::new(super::blob::blob_store(config)?),
        keys: ContentKeys::new(super::kms::kms(config)),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        arweave,
        settings: config.arweave.settings(),
    };
    let upload = UploadJob::new(ports.clone());
    registry.register(Arc::new(upload), MAX_RUNNING_UPLOADS)?;
    registry.register(Arc::new(PollJob::new(ports.clone())), MAX_RUNNING_POLLS)?;
    registry.register_singleton(Arc::new(ArchiveReconcile::new(ports)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_follow_the_configuration() {
        let mut config = Config::default();
        config.arweave.confirmations = 1;
        config.arweave.poll_interval_seconds = 5;
        let settings = config.arweave.settings();
        assert_eq!(settings.confirmations, 1);
        assert_eq!(settings.poll_interval, std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn arweave_off_registers_both_kinds_pending_and_no_reconcile() {
        let config = Config::default();
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let mut registry = JobRegistry::new();
        register(&mut registry, &config, &db).unwrap();
        for kind in [upload::KIND, poll::KIND] {
            let handler = registry.handler(kind).expect("registered");
            assert!(
                format!("{handler:?}").starts_with("PendingJob"),
                "{handler:?}"
            );
        }
        let limits = registry.limits();
        let cap = |kind: &str| {
            limits
                .iter()
                .find(|l| l.kind == kind)
                .map(|l| l.max_running)
        };
        assert_eq!(cap(upload::KIND), Some(MAX_RUNNING_UPLOADS));
        assert_eq!(cap(poll::KIND), Some(MAX_RUNNING_POLLS));
        assert!(registry.singletons().is_empty(), "no reconcile while off");
    }
}
