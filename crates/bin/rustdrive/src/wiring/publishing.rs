//! The publishing ports of this node (phase 6, decision C22): IPFS, the remote pinning client
//! and Arweave, with the confirmation-token lifetime. Phase-6 use cases take them as one
//! [`Publishing`] value, so `Services` gains no field.
//!
//! A port that is off makes the routes that need it answer 503 `unavailable`. Each adapter
//! stream fills its own function: [`ipfs`] and [`remote_pinning`] W2-IPFS-NODE (built in
//! `wiring::ipfs_node`), [`arweave`] W2-ARWEAVE-NODE.

use std::sync::Arc;

use rustdrive_application::ports::{ArweavePort, IpfsPort, RemotePinningPort};
use rustdrive_application::publishing::Publishing;

use crate::config::Config;

/// Every publishing port this node's configuration enables.
pub fn publishing(config: &Config) -> anyhow::Result<Publishing> {
    Ok(Publishing {
        ipfs: ipfs(config)?,
        remote_pinning: remote_pinning(config)?,
        arweave: arweave(config)?,
        confirmations: config.publishing.confirmations(),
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

/// The `ArweavePort` of `arweave.mode`; `None` when it is `off`.
#[allow(
    clippy::unnecessary_wraps,
    reason = "the wave-1 placeholder; the adapter stream's builder fails on unusable settings"
)]
pub fn arweave(_config: &Config) -> anyhow::Result<Option<Arc<dyn ArweavePort>>> {
    Ok(None)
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
}
