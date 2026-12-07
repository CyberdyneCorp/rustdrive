//! The publishing ports of this node (phase 6, decision C22): IPFS, the remote pinning client
//! and Arweave, with the confirmation-token lifetime. Phase-6 use cases take them as one
//! [`Publishing`] value, so `Services` gains no field.
//!
//! Placeholder (W1-CORE): every port is off, so the routes that need one answer 503
//! `unavailable`. Each adapter stream fills its own function: [`ipfs`] and [`remote_pinning`]
//! W2-IPFS-NODE, [`arweave`] W2-ARWEAVE-NODE.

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
        arweave_settings: config.arweave.settings(),
    })
}

/// The `IpfsPort` of `ipfs.mode`; `None` when it is `off`.
#[allow(
    clippy::unnecessary_wraps,
    reason = "the wave-1 placeholder; the adapter stream's builder fails on unusable settings"
)]
pub fn ipfs(_config: &Config) -> anyhow::Result<Option<Arc<dyn IpfsPort>>> {
    Ok(None)
}

/// The Pinning Service API client over the egress guard.
#[allow(
    clippy::unnecessary_wraps,
    reason = "the wave-1 placeholder; the adapter stream's builder fails on unusable settings"
)]
pub fn remote_pinning(_config: &Config) -> anyhow::Result<Option<Arc<dyn RemotePinningPort>>> {
    Ok(None)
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
