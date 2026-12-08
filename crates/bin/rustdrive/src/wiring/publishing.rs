//! The publishing ports of this node (phase 6, decision C22): IPFS, the remote pinning client
//! and Arweave, with the confirmation-token lifetime. Phase-6 use cases take them as one
//! [`Publishing`] value, so `Services` gains no field.
//!
//! A port that is off makes the routes that need it answer 503 `unavailable`. Each adapter
//! stream fills its own function: [`ipfs`] and [`remote_pinning`] W2-IPFS-NODE (built in
//! `wiring::ipfs_node`), [`arweave`] and [`arweave_worker`] W2-ARWEAVE-NODE.

use std::sync::Arc;

use anyhow::{Context as _, bail};
use rustdrive_application::ports::{ArweavePort, IpfsPort, RemotePinningPort};
use rustdrive_application::publishing::Publishing;
use rustdrive_arweave::wallet::Wallet;
use rustdrive_arweave::{ArweaveAdapter, ArweaveSettings, Transport};

use crate::config::{ArweaveMode, Config};
use crate::wiring::egress::egress_client;

/// Every publishing port this node's configuration enables.
pub fn publishing(config: &Config) -> anyhow::Result<Publishing> {
    Ok(Publishing {
        ipfs: ipfs(config)?,
        remote_pinning: remote_pinning(config)?,
        arweave: arweave(config)?,
        confirmations: config.publishing.confirmations(),
        arweave_settings: config.arweave.settings(),
    })
}

/// The `IpfsPort` of `ipfs.mode` (Kubo or IPFS Cluster, see `wiring::ipfs_node`); `None`
/// when it is `off`.
pub fn ipfs(config: &Config) -> anyhow::Result<Option<Arc<dyn IpfsPort>>> {
    super::ipfs_node::ipfs_port(&config.ipfs)
}

/// The Pinning Service API client over the egress guard; `None` when `ipfs.mode` is `off`.
#[allow(
    clippy::unnecessary_wraps,
    reason = "every publishing builder returns a Result; this one has no setting to refuse"
)]
pub fn remote_pinning(config: &Config) -> anyhow::Result<Option<Arc<dyn RemotePinningPort>>> {
    Ok(super::ipfs_node::remote_pinning_port(config))
}

/// The `ArweavePort` of `arweave.mode` for API nodes; `None` when it is `off`. API nodes hold
/// no wallet (decision C11): they price, poll and query (anchor verification finds items by
/// `arweave.wallet_address`), and a submission answers 503 `unavailable`.
pub fn arweave(config: &Config) -> anyhow::Result<Option<Arc<dyn ArweavePort>>> {
    arweave_port(config, None)
}

/// The worker's `ArweavePort`: it also signs with the installation wallet
/// (`arweave.wallet_file`), whose address must equal `arweave.wallet_address` when both are
/// set (decision C11). `None` when `arweave.mode` is `off`.
#[allow(
    dead_code,
    reason = "W2-ARCHIVE's arweave.upload handler (wiring/arweave.rs) builds its port with it"
)]
pub fn arweave_worker(config: &Config) -> anyhow::Result<Option<Arc<dyn ArweavePort>>> {
    if config.arweave.mode == ArweaveMode::Off {
        return Ok(None);
    }
    let path = config
        .arweave
        .wallet_file
        .as_deref()
        .context("arweave.wallet_file is required by workers when arweave.mode is not off")?;
    let wallet = Wallet::load(path).context("arweave.wallet_file")?;
    if let Some(expected) = &config.arweave.wallet_address
        && expected != wallet.address()
    {
        bail!("arweave.wallet_address does not match the wallet in arweave.wallet_file");
    }
    arweave_port(config, Some(wallet))
}

/// The adapter over the egress guard; only the configured gateway and bundler are reachable.
fn arweave_port(
    config: &Config,
    wallet: Option<Wallet>,
) -> anyhow::Result<Option<Arc<dyn ArweavePort>>> {
    let settings = &config.arweave;
    let transport = match (settings.mode, &settings.bundler_url) {
        (ArweaveMode::Off, _) => return Ok(None),
        (ArweaveMode::Bundler, Some(url)) => Transport::Bundler { url: url.clone() },
        (ArweaveMode::Bundler, None) if wallet.is_some() => {
            bail!("arweave.bundler_url is required by workers when arweave.mode = \"bundler\"")
        }
        // An API node never submits, so without a bundler its transport is never used.
        (ArweaveMode::Direct | ArweaveMode::Bundler, _) => Transport::Direct,
    };
    let gateway_url = settings
        .gateway_url
        .clone()
        .context("arweave.gateway_url is required when arweave.mode is not off")?;
    let adapter = ArweaveAdapter::new(
        ArweaveSettings {
            gateway_url,
            transport,
            wallet,
            wallet_address: settings.wallet_address.clone(),
        },
        egress_client(config),
    )?;
    Ok(Some(Arc::new(adapter)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_wave_one_ports_are_off_and_the_ttl_is_configured() {
        let mut config = Config::default();
        config.publishing.confirmation_ttl_seconds = 300;
        let ports = publishing(&config).unwrap();
        assert!(ports.ipfs.is_none() && ports.arweave.is_none());
        assert!(ports.remote_pinning.is_none());
        assert_eq!(ports.confirmations.ttl(), Duration::from_secs(300));
    }

    const TEST_WALLET: &[u8] =
        include_bytes!("../../../../adapters/arweave/testdata/test-wallet.json");
    const TEST_ADDRESS: &str = "qD5ZYn5uVZLrG3laONoq3S5kk7ONmrAe7CNOmbf8TNQ";

    fn direct() -> Config {
        let mut config = Config::default();
        config.arweave.mode = ArweaveMode::Direct;
        config.arweave.gateway_url = Some("https://arweave.example.com".into());
        config
    }

    #[test]
    fn api_nodes_get_a_wallet_less_adapter_with_the_configured_address() {
        let mut config = direct();
        config.arweave.wallet_address = Some(TEST_ADDRESS.into());
        let port = arweave(&config).unwrap().expect("arweave is on");
        assert_eq!(port.wallet_address().as_deref(), Some(TEST_ADDRESS));
        assert!(arweave(&Config::default()).unwrap().is_none());
        assert!(arweave_worker(&Config::default()).unwrap().is_none());

        let mut bundler = direct();
        bundler.arweave.mode = ArweaveMode::Bundler;
        assert!(
            arweave(&bundler).unwrap().is_some(),
            "API nodes need no bundler"
        );
        bundler.arweave.gateway_url = None;
        assert!(arweave(&bundler).is_err());
    }

    #[test]
    fn workers_load_the_wallet_and_check_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.json");
        std::fs::write(&path, TEST_WALLET).unwrap();
        let mut config = direct();
        assert!(
            arweave_worker(&config).is_err(),
            "the wallet file is required"
        );
        config.arweave.wallet_file = Some(path);
        let port = arweave_worker(&config).unwrap().expect("arweave is on");
        assert_eq!(port.wallet_address().as_deref(), Some(TEST_ADDRESS));

        config.arweave.wallet_address = Some("a".repeat(43));
        let mismatch = arweave_worker(&config).unwrap_err();
        assert!(
            mismatch.to_string().contains("does not match"),
            "{mismatch}"
        );
        config.arweave.wallet_address = Some(TEST_ADDRESS.into());
        config.arweave.mode = ArweaveMode::Bundler;
        assert!(arweave_worker(&config).is_err(), "workers need the bundler");
        config.arweave.bundler_url = Some("https://upload.example.com".into());
        assert!(arweave_worker(&config).unwrap().is_some());
        config.arweave.wallet_file = Some(dir.path().join("missing.json"));
        assert!(arweave_worker(&config).is_err());
    }
}
