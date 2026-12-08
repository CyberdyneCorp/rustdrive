//! Phase 6 publishing plumbing shared by the IPFS, Arweave and site use cases.
//!
//! - [`content`]: the stream types the IPFS and Arweave ports accept, which keep plaintext out
//!   of pins and archives by construction (decision C27).
//! - [`Publishing`]: the publishing ports, built in `wiring/publishing.rs` and handed to the
//!   phase-6 use cases, so `Services` gains no field (decision C22).

pub mod content;

use std::sync::Arc;
use std::time::Duration;

pub use content::{CiphertextSource, CiphertextStream, PlaintextSource};

use crate::confirmations::Confirmations;
use crate::error::AppError;
use crate::ports::{ArweavePort, IpfsPort, RemotePinningPort};

/// The publishing ports of this node. A `None` port is a mode set to `off` (`ipfs.mode`,
/// `arweave.mode`): routes that need it answer 503 `unavailable` (decision C25).
#[derive(Debug, Clone, Default)]
pub struct Publishing {
    pub ipfs: Option<Arc<dyn IpfsPort>>,
    pub remote_pinning: Option<Arc<dyn RemotePinningPort>>,
    pub arweave: Option<Arc<dyn ArweavePort>>,
    /// Confirmation tokens with `publishing.confirmation_ttl_seconds` (decision C8).
    pub confirmations: Confirmations,
    /// Pricing and confirmation tracking of Arweave uploads (`arweave.*`).
    pub arweave_settings: ArweaveSettings,
}

/// What Arweave uploads cost and how they are confirmed (`arweave.*`, decisions C10, C12
/// and C20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArweaveSettings {
    /// Added to the gateway's price for the estimate charged to credits.
    pub price_margin_percent: u32,
    /// Largest item; a larger archive is 413 at the estimate.
    pub max_item_bytes: u64,
    /// Confirmations after which an upload counts as confirmed.
    pub confirmations: u32,
    /// An upload not confirmed this long after submission fails and is refunded.
    pub confirm_window: Duration,
    /// Time between two confirmation polls of one submission.
    pub poll_interval: Duration,
}

impl Default for ArweaveSettings {
    fn default() -> Self {
        Self {
            price_margin_percent: 10,
            max_item_bytes: 1024 * 1024 * 1024,
            confirmations: 10,
            confirm_window: Duration::from_hours(48),
            poll_interval: Duration::from_secs(60),
        }
    }
}

impl Publishing {
    /// Every mode `off`.
    pub fn off() -> Self {
        Self::default()
    }

    /// The IPFS port, or 503 `unavailable` when `ipfs.mode` is `off`.
    pub fn ipfs(&self) -> Result<&Arc<dyn IpfsPort>, AppError> {
        self.ipfs
            .as_ref()
            .ok_or_else(|| AppError::unavailable("IPFS is not enabled on this installation"))
    }

    /// The Arweave port, or 503 `unavailable` when `arweave.mode` is `off`.
    pub fn arweave(&self) -> Result<&Arc<dyn ArweavePort>, AppError> {
        self.arweave
            .as_ref()
            .ok_or_else(|| AppError::unavailable("Arweave is not enabled on this installation"))
    }

    /// The remote Pinning Service API client, or 503 `unavailable` without one.
    pub fn remote_pinning(&self) -> Result<&Arc<dyn RemotePinningPort>, AppError> {
        self.remote_pinning
            .as_ref()
            .ok_or_else(|| AppError::unavailable("remote pinning is not enabled"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::{FakeArweave, FakeIpfs};

    #[test]
    fn a_mode_set_to_off_answers_unavailable() {
        let off = Publishing::off();
        assert_eq!(off.ipfs().unwrap_err().code(), ErrorCode::Unavailable);
        assert_eq!(off.arweave().unwrap_err().code(), ErrorCode::Unavailable);
        assert_eq!(
            off.remote_pinning().unwrap_err().code(),
            ErrorCode::Unavailable
        );
        let on = Publishing {
            ipfs: Some(Arc::new(FakeIpfs::default())),
            remote_pinning: None,
            arweave: Some(Arc::new(FakeArweave::default())),
            confirmations: Confirmations::default(),
            arweave_settings: ArweaveSettings::default(),
        };
        assert!(on.ipfs().is_ok() && on.arweave().is_ok());
    }
}
