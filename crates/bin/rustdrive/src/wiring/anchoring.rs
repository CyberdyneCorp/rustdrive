//! Audit checkpoint anchoring (phase 6, decision C13) and the confirmation-token purge (C8).
//!
//! `audit.anchor_scan` and `audit.anchor` read the signed checkpoints over `database.url` (the
//! API role may read the audit tables, never write them) and upload through the `ArweavePort`
//! of `arweave.mode`; with the mode `off` the scan queues nothing. `confirmations.purge` is
//! W1-CORE's.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::confirmations::ConfirmationPurge;
use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::anchoring::{
    AnchorJob, AnchorPorts, AnchorScan, AnchorSettings,
};
use rustdrive_postgres::{Database, PgAuditLog};

use crate::config::Config;

/// Anchors uploading or polling at once across the cluster.
const MAX_RUNNING_ANCHORS: u32 = 2;

/// Registers `audit.anchor`, `audit.anchor_scan` and `confirmations.purge`.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let ports = ports(config, db)?;
    registry.register(Arc::new(AnchorJob::new(ports.clone())), MAX_RUNNING_ANCHORS)?;
    registry.register_singleton(Arc::new(AnchorScan::new(ports)))?;
    let purge = ConfirmationPurge::new(super::postgres::unit_of_work(db), Arc::new(SystemClock));
    registry.register_singleton(Arc::new(purge))?;
    Ok(())
}

fn ports(config: &Config, db: &Database) -> anyhow::Result<AnchorPorts> {
    Ok(AnchorPorts {
        uow: super::postgres::unit_of_work(db),
        audit: Arc::new(PgAuditLog::new(db)),
        arweave: super::publishing::arweave_worker(config)?,
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        settings: settings(config),
    })
}

/// The `arweave.*` settings anchors use.
fn settings(config: &Config) -> AnchorSettings {
    let arweave = &config.arweave;
    AnchorSettings {
        confirmations: arweave.confirmations,
        confirm_window: Duration::from_hours(arweave.confirm_window_hours),
        poll_interval: Duration::from_secs(arweave.poll_interval_seconds),
        price_margin_percent: arweave.price_margin_percent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: anchors were uploaded through the API node's wallet-less port and never
    /// left `pending`. The anchor jobs load the installation wallet.
    #[tokio::test]
    async fn anchors_sign_with_the_installation_wallet() {
        let db = Database::connect_lazy(&rustdrive_postgres::DbSettings {
            url: "postgres://127.0.0.1:1/unused".into(),
            max_connections: 1,
        })
        .unwrap();
        let config = crate::wiring::publishing::direct_worker_config(None);
        let err = ports(&config, &db).unwrap_err();
        assert!(err.to_string().contains("arweave.wallet_file"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        let config = crate::wiring::publishing::direct_worker_config(Some(dir.path()));
        let arweave = ports(&config, &db).unwrap().arweave.expect("arweave is on");
        assert_eq!(
            arweave.wallet_address().as_deref(),
            Some("qD5ZYn5uVZLrG3laONoq3S5kk7ONmrAe7CNOmbf8TNQ")
        );
    }

    #[test]
    fn anchors_follow_the_arweave_settings() {
        let mut config = Config::default();
        config.arweave.confirmations = 3;
        config.arweave.confirm_window_hours = 2;
        config.arweave.poll_interval_seconds = 30;
        config.arweave.price_margin_percent = 0;
        assert_eq!(
            settings(&config),
            AnchorSettings {
                confirmations: 3,
                confirm_window: Duration::from_hours(2),
                poll_interval: Duration::from_secs(30),
                price_margin_percent: 0,
            }
        );
        assert_eq!(settings(&Config::default()), AnchorSettings::default());
    }
}
